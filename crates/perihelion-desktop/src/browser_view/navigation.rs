//! What the pane needs from WebKit's navigation delegate that wry does not offer: why a page
//! did not load, and the say over certificates the system refuses.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::NonNull;
use std::rc::Rc;

use async_channel::Sender;
use block2::Block;
use objc2::Message as _;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, class, define_class,
    msg_send, sel,
};
use objc2_foundation::{
    NSError, NSString, NSURL, NSURLAuthenticationChallenge, NSURLAuthenticationMethodServerTrust,
    NSURLCredential, NSURLProtectionSpace, NSURLSessionAuthChallengeDisposition, ns_string,
};
use objc2_web_kit::{WKNavigation, WKNavigationDelegate, WKWebView};
use perihelion_engine::certificate_origin;
use wry::WebViewExtMacOS as _;

use super::asks::{Answer, Asks, mouse};
use super::before_leave::same_host;
use super::trust::{self, CertificateAsk, SecTrust};
use super::{PageMessage, is_web};

/// The address of the page that is on show. WebKit's `URL`, which wry hands on, names a load
/// that is only on its way as well, and a page can start one towards any site; the list for
/// Back and Forward moves before the page does.
pub(super) fn address_on_show(page: &wry::WebView) -> Option<String> {
    committed_url(&page.webview())
}

pub(super) fn committed_url(webview: &WKWebView) -> Option<String> {
    let committed = sel!(_committedURL);
    // SAFETY: on the main thread. The method is not in WebKit's public headers, so it is asked
    // for first; it takes nothing and gives a URL or nil.
    let url: Option<Retained<NSURL>> = unsafe {
        if !msg_send![webview, respondsToSelector: committed] {
            return None;
        }
        msg_send![webview, _committedURL]
    };
    url?.absoluteString().map(|url| url.to_string())
}

/// Sites whose certificates are remembered for the question; a page reaches few.
const SEEN: usize = 64;

pub(super) struct Ivars {
    /// wry's delegate, which still answers everything else.
    wry: Retained<ProtocolObject<dyn WKNavigationDelegate>>,
    messages: Sender<PageMessage>,
    /// The browser profile, or none for an agent's tab, which never asks. WebKit still reuses
    /// there what the user trusted in the profile whose store the tab shares.
    profile: Option<String>,
    asks: Rc<Asks>,
    /// The last trust object of each site, which a failed load is asked about with.
    seen: RefCell<HashMap<String, Retained<AnyObject>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(super) struct NavigationGuard;

    unsafe impl NSObjectProtocol for NavigationGuard {}

    impl NavigationGuard {
        #[unsafe(method(respondsToSelector:))]
        fn responds(&self, selector: Sel) -> bool {
            Self::class().responds_to(selector) || self.ivars().wry.respondsToSelector(selector)
        }

        #[unsafe(method(forwardingTargetForSelector:))]
        fn forward_to(&self, _selector: Sel) -> *const AnyObject {
            let wry: &AnyObject = self.ivars().wry.as_ref();
            wry
        }
    }

    unsafe impl WKNavigationDelegate for NavigationGuard {
        // Cmd or middle click on a link of the user's own tab: a new tab, not this page.
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn policy(&self, webview: &WKWebView, action: &AnyObject, answer: &Block<dyn Fn(isize)>) {
            if self.ivars().profile.is_some()
                && let Some(wish) = super::windows::wish(action)
                && wish.link
                && wish.modified
                && wish.by_user
                && super::is_web(&wish.url)
            {
                let _ = self.ivars().messages.try_send(PageMessage::Window {
                    url: wish.url,
                    by_user: true,
                    aside: wish.aside,
                    sized: false,
                });
                // `WKNavigationActionPolicyCancel`.
                answer.call((0,));
                return;
            }
            if self.ivars().profile.is_some() && self.leaves_the_site(webview, action) {
                return self.hold(webview, action, answer);
            }
            forward(&self.ivars().wry, webview, action, answer);
        }

        // Both are the main frame's only.
        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed_before(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.failed(error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed_after(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.failed(error);
        }

        // Every connection, subresources too: it trusts what was approved and asks nothing.
        #[unsafe(method(webView:didReceiveAuthenticationChallenge:completionHandler:))]
        fn challenged(
            &self,
            _: &WKWebView,
            challenge: &NSURLAuthenticationChallenge,
            answer: &Block<
                dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential),
            >,
        ) {
            match self.approved_credential(&challenge.protectionSpace()) {
                Some(credential) => answer.call((
                    NSURLSessionAuthChallengeDisposition::UseCredential,
                    Retained::as_ptr(&credential).cast_mut(),
                )),
                None => answer.call((
                    NSURLSessionAuthChallengeDisposition::PerformDefaultHandling,
                    std::ptr::null_mut(),
                )),
            }
        }
    }
);

/// wry's own answer to a navigation.
fn forward(
    wry: &ProtocolObject<dyn WKNavigationDelegate>,
    webview: &WKWebView,
    action: &AnyObject,
    answer: &Block<dyn Fn(isize)>,
) {
    // SAFETY: the same selector and arguments WebKit gave this delegate.
    unsafe {
        let _: () = msg_send![
            wry,
            webView: webview,
            decidePolicyForNavigationAction: action,
            decisionHandler: answer
        ];
    }
}

impl NavigationGuard {
    /// Whether this would take the user's page to another site without WebKit asking it: not
    /// the app's own move, which has asked, nor a redirect of one, a frame's or a download.
    fn leaves_the_site(&self, webview: &WKWebView, action: &AnyObject) -> bool {
        if self.ivars().asks.agreed() {
            return false;
        }
        // SAFETY: on the main thread, with the action WebKit just handed over; the private
        // and the newer property are asked for first.
        let skip = unsafe {
            let frame: Option<Retained<AnyObject>> = msg_send![action, targetFrame];
            let main = frame.is_some_and(|frame| msg_send![&*frame, isMainFrame]);
            let redirect: bool = msg_send![action, respondsToSelector: sel!(_isRedirect)];
            let redirect: bool = redirect && msg_send![action, _isRedirect];
            let download: bool = msg_send![action, respondsToSelector: sel!(shouldPerformDownload)];
            let download: bool = download && msg_send![action, shouldPerformDownload];
            !main || redirect || download
        };
        !skip
            && super::windows::wish(action).is_some_and(|wish| {
                is_web(&wish.url)
                    && committed_url(webview)
                        .is_some_and(|from| is_web(&from) && !same_host(&from, &wish.url))
            })
    }

    /// Keeps WebKit waiting while the pane asks the page. Unanswered, the load is cancelled.
    fn hold(&self, webview: &WKWebView, action: &AnyObject, answer: &Block<dyn Fn(isize)>) {
        let ivars = self.ivars();
        let by_user = mouse::just_pressed() || mouse::menu_chosen();
        // The page does not replace a move of the user's that is pending.
        if !by_user && ivars.asks.user_moving() {
            // `WKNavigationActionPolicyCancel`.
            return answer.call((0,));
        }
        let (wry, webview, answer) = (ivars.wry.clone(), webview.retain(), answer.copy());
        // SAFETY: a live object; retained until the answer.
        let Some(action) = (unsafe { Retained::retain(std::ptr::from_ref(action).cast_mut()) })
        else {
            return answer.call((0,));
        };
        let held = Answer::new(move |leave| match leave {
            true => forward(&wry, &webview, &action, &answer),
            false => answer.call((0,)),
        });
        ivars.asks.hold_page(held, by_user);
        let _ = ivars.messages.try_send(PageMessage::Departing);
    }

    /// The credential for a certificate the user trusted at this address, with this fault.
    fn approved_credential(
        &self,
        space: &NSURLProtectionSpace,
    ) -> Option<Retained<NSURLCredential>> {
        // SAFETY: Foundation's constant string.
        let server_trust = unsafe { NSURLAuthenticationMethodServerTrust };
        if *space.authenticationMethod() != *server_trust {
            return None;
        }
        let profile = self.ivars().profile.as_deref()?;
        // SAFETY: a property of the protection space, nil for other methods.
        let trust: *const SecTrust = unsafe { msg_send![space, serverTrust] };
        let trust = NonNull::new(trust.cast_mut())?;
        let origin = certificate_origin(&space.host().to_string(), space.port() as u16);
        {
            let mut seen = self.ivars().seen.borrow_mut();
            if seen.len() >= SEEN {
                seen.clear();
            }
            seen.insert(origin.clone(), trust::retain(trust)?);
        }
        let fingerprint = trust::details(trust)?.fingerprint;
        let approved = trust::approved(profile, &origin, &fingerprint);
        if approved.is_empty() {
            return None;
        }
        // A changed fault asks again.
        let fault = trust::fault(trust)?;
        if !approved.iter().any(|code| code == fault.code()) {
            return None;
        }
        // SAFETY: a class method taking a live trust object.
        unsafe {
            msg_send![class!(NSURLCredential), credentialForTrust: trust.as_ptr().cast_const()]
        }
    }

    /// The question for a failed load of `url`, when its certificate is one to ask about.
    fn certificate_question(&self, url: &str) -> Option<CertificateAsk> {
        let profile = self.ivars().profile.clone()?;
        let url = url::Url::parse(url).ok()?;
        let origin = certificate_origin(url.host_str()?, url.port_or_known_default()?);
        let seen = self.ivars().seen.borrow();
        let held = seen.get(&origin)?;
        let trust = NonNull::new(Retained::as_ptr(held).cast::<SecTrust>().cast_mut())?;
        Some(CertificateAsk {
            fault: trust::fault(trust)?,
            details: trust::details(trust)?,
            profile,
            origin,
        })
    }

    fn failed(&self, error: &NSError) {
        let url = failing_url(error);
        let code = error.code() as i64;
        let domain = error.domain().to_string();
        let failure = perihelion_engine::page_failure(
            &url,
            &domain,
            code,
            &error.localizedDescription().to_string(),
        );
        let messages = &self.ivars().messages;
        let Some(failure) = failure else {
            // The load left for a download or another app: nothing more is coming. A load
            // cancelled for a newer one (-999) goes on.
            if (domain.as_str(), code) == ("WebKitErrorDomain", 102) {
                let _ = messages.try_send(PageMessage::Stopped);
            }
            return;
        };
        let _ = messages.try_send(PageMessage::Failed(failure));
        // The URL system's codes for a certificate it refuses.
        if (-1204..=-1201).contains(&code)
            && let Some(ask) = self.certificate_question(&url)
        {
            let _ = messages.try_send(PageMessage::Certificate(Box::new(ask)));
        }
    }
}

/// The address the load of `error` was for, or nothing: the page on show is the one before.
fn failing_url(error: &NSError) -> String {
    let info = error.userInfo();
    info.objectForKey(ns_string!("NSErrorFailingURLKey"))
        .and_then(|url| url.downcast::<NSURL>().ok())
        .and_then(|url| url.absoluteString())
        .or_else(|| {
            info.objectForKey(ns_string!("NSErrorFailingURLStringKey"))?
                .downcast::<NSString>()
                .ok()
        })
        .map(|url| url.to_string())
        .unwrap_or_default()
}

/// Puts the guard on `page`, before it loads anything. The returned guard has to live as long
/// as the page, which holds it weakly. `profile` is none for an agent's tab, which never asks.
pub(super) fn guard(
    page: &wry::WebView,
    messages: Sender<PageMessage>,
    profile: Option<String>,
    asks: Rc<Asks>,
) -> Option<Retained<NavigationGuard>> {
    let mtm = MainThreadMarker::new()?;
    let webview = page.webview();
    // SAFETY: on the main thread, as `mtm` shows.
    unsafe {
        let wry = webview.navigationDelegate()?;
        let guard = mtm.alloc::<NavigationGuard>().set_ivars(Ivars {
            wry,
            messages,
            profile,
            asks,
            seen: RefCell::default(),
        });
        let guard: Retained<NavigationGuard> = msg_send![super(guard), init];
        webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*guard)));
        Some(guard)
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation::NSDictionary;

    use super::*;

    #[test]
    fn a_failed_load_is_named_by_its_own_address() {
        let address = "https://localhost:8443/a";
        let url = NSURL::URLWithString(&NSString::from_str(address)).unwrap();
        let error = |info: &NSDictionary<NSString, AnyObject>| {
            // SAFETY: the dictionary holds what an error's holds.
            unsafe {
                NSError::errorWithDomain_code_userInfo(
                    ns_string!("NSURLErrorDomain"),
                    -1202,
                    Some(info),
                )
            }
        };
        // What WebKit sends: the address as an URL, and no string.
        let url: &AnyObject = url.as_ref();
        let info = NSDictionary::from_slices(&[ns_string!("NSErrorFailingURLKey")], &[url]);
        assert_eq!(failing_url(&error(&info)), address);
        assert_eq!(failing_url(&error(&NSDictionary::new())), "");
    }

    #[test]
    fn the_delegate_class_matches_its_protocol() {
        // Registering the class checks each method against the protocol, without a web view.
        for selector in [
            objc2::sel!(webView:didFailProvisionalNavigation:withError:),
            objc2::sel!(webView:didReceiveAuthenticationChallenge:completionHandler:),
            objc2::sel!(webView:decidePolicyForNavigationAction:decisionHandler:),
        ] {
            assert!(NavigationGuard::class().responds_to(selector));
        }
    }
}
