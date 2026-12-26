//! What the pane needs from WebKit's navigation delegate that wry does not offer: why a page
//! did not load.

use async_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
};
use objc2_foundation::{NSError, NSString, ns_string};
use objc2_web_kit::{WKNavigation, WKNavigationDelegate, WKWebView};
use wry::WebViewExtMacOS as _;

use super::PageMessage;

pub(super) struct Ivars {
    /// wry's delegate, which still answers everything else.
    wry: Retained<ProtocolObject<dyn WKNavigationDelegate>>,
    messages: Sender<PageMessage>,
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
    }
);

impl NavigationGuard {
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
            });
        let failure = perihelion_engine::page_failure(
            &url.unwrap_or_default(),
            &error.domain().to_string(),
            error.code() as i64,
            &error.localizedDescription().to_string(),
        );
        if let Some(failure) = failure {
            let _ = self.ivars().messages.try_send(PageMessage::Failed(failure));
        }
    }
}

/// Puts the guard on `page`, before it loads anything. The returned guard has to live as long
/// as the page, which holds it weakly.
pub(super) fn guard(
    page: &wry::WebView,
    messages: Sender<PageMessage>,
) -> Option<Retained<NavigationGuard>> {
    let mtm = MainThreadMarker::new()?;
    let webview = page.webview();
    // SAFETY: on the main thread, as `mtm` shows.
    unsafe {
        let wry = webview.navigationDelegate()?;
        let guard = mtm
            .alloc::<NavigationGuard>()
            .set_ivars(Ivars { wry, messages });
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
        assert!(NavigationGuard::class().responds_to(objc2::sel!(
            webView:didFailProvisionalNavigation:withError:
        )));
    }
}
