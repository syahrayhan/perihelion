//! What the pane needs from WebKit's navigation delegate that wry does not offer: why a page
//! did not load, and the say over certificates the system refuses.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::NonNull;

use async_channel::Sender;
use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, class, define_class,
    msg_send,
};
use objc2_foundation::{
    NSError, NSString, NSURLAuthenticationChallenge, NSURLAuthenticationMethodServerTrust,
    NSURLCredential, NSURLProtectionSpace, NSURLSessionAuthChallengeDisposition, ns_string,
};
use objc2_web_kit::{WKNavigation, WKNavigationDelegate, WKWebView};
use perihelion_engine::certificate_origin;
use wry::WebViewExtMacOS as _;

use super::PageMessage;
use super::trust::{self, CertificateAsk, SecTrust};

/// Sites whose certificates are remembered for the question; a page reaches few.
const SEEN: usize = 64;

pub(super) struct Ivars {
    /// wry's delegate, which still answers everything else.
    wry: Retained<ProtocolObject<dyn WKNavigationDelegate>>,
    messages: Sender<PageMessage>,
    /// The browser profile, or none for an agent's tab: it neither asks nor trusts.
    profile: Option<String>,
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
        // Both are the main frame's only.
        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed_before(&self, webview: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.failed(webview, error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed_after(&self, webview: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.failed(webview, error);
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

impl NavigationGuard {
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

    fn failed(&self, webview: &WKWebView, error: &NSError) {
        let url = error
            .userInfo()
            .objectForKey(ns_string!("NSErrorFailingURLStringKey"))
            .and_then(|url| url.downcast::<NSString>().ok())
            .map(|url| url.to_string())
            // SAFETY: on the main thread, where WebKit calls.
            .or_else(|| {
                unsafe { webview.URL() }?
                    .absoluteString()
                    .map(|u| u.to_string())
            })
            .unwrap_or_default();
        let code = error.code() as i64;
        let failure = perihelion_engine::page_failure(
            &url,
            &error.domain().to_string(),
            code,
            &error.localizedDescription().to_string(),
        );
        let Some(failure) = failure else { return };
        let messages = &self.ivars().messages;
        let _ = messages.try_send(PageMessage::Failed(failure));
        // The URL system's codes for a certificate it refuses.
        if (-1204..=-1201).contains(&code)
            && let Some(ask) = self.certificate_question(&url)
        {
            let _ = messages.try_send(PageMessage::Certificate(Box::new(ask)));
        }
    }
}

/// Puts the guard on `page`, before it loads anything. The returned guard has to live as long
/// as the page, which holds it weakly. `profile` is none for an agent's tab.
pub(super) fn guard(
    page: &wry::WebView,
    messages: Sender<PageMessage>,
    profile: Option<String>,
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
            seen: RefCell::default(),
        });
        let guard: Retained<NavigationGuard> = msg_send![super(guard), init];
        webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*guard)));
        Some(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_delegate_class_matches_its_protocol() {
        // Registering the class checks each method against the protocol, without a web view.
        for selector in [
            objc2::sel!(webView:didFailProvisionalNavigation:withError:),
            objc2::sel!(webView:didReceiveAuthenticationChallenge:completionHandler:),
        ] {
            assert!(NavigationGuard::class().responds_to(selector));
        }
    }
}
