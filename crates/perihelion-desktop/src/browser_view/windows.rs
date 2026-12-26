//! What a page wants in a new window or tab, and whether the user asked. wry
//! hands on the address alone, so WebKit's own navigation action is read here.

use async_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_foundation::NSURL;
use objc2_web_kit::{WKUIDelegate, WKWebView};
use wry::WebViewExtMacOS as _;

use super::PageMessage;

/// `NSEventModifierFlagShift` and `NSEventModifierFlagCommand`.
const SHIFT: usize = 1 << 17;
const COMMAND: usize = 1 << 20;
/// `WKNavigationAction.buttonNumber` of the middle button.
const MIDDLE: isize = 4;
/// `WKNavigationTypeLinkActivated`.
const LINK: isize = 0;

/// A navigation a page or a click asks for.
pub(super) struct Wish {
    pub(super) url: String,
    /// WebKit saw the user's own click or key behind it.
    pub(super) by_user: bool,
    /// Cmd or the middle button asked for it in the background.
    pub(super) aside: bool,
    /// A click or key with Cmd or the middle button, wherever it goes.
    pub(super) modified: bool,
    pub(super) link: bool,
}

/// Reads a `WKNavigationAction`.
pub(super) fn wish(action: &AnyObject) -> Option<Wish> {
    // SAFETY: on the main thread, with the action WebKit just handed over. The
    // one private method is asked for first; without it nothing is the user's.
    unsafe {
        let request: Retained<AnyObject> = msg_send![action, request];
        let url: Option<Retained<NSURL>> = msg_send![&*request, URL];
        let flags: usize = msg_send![action, modifierFlags];
        let button: isize = msg_send![action, buttonNumber];
        let kind: isize = msg_send![action, navigationType];
        let tells: bool = msg_send![action, respondsToSelector: sel!(_isUserInitiated)];
        let by_user: bool = tells && msg_send![action, _isUserInitiated];
        let modified = flags & COMMAND != 0 || button == MIDDLE;
        Some(Wish {
            url: url?.absoluteString()?.to_string(),
            by_user,
            aside: modified && flags & SHIFT == 0,
            modified,
            link: kind == LINK,
        })
    }
}

pub(super) struct Ivars {
    /// wry's delegate, which still answers everything else.
    wry: Retained<ProtocolObject<dyn WKUIDelegate>>,
    messages: Sender<PageMessage>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub(super) struct WindowGuard;

    unsafe impl NSObjectProtocol for WindowGuard {}

    impl WindowGuard {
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

    unsafe impl WKUIDelegate for WindowGuard {
        // No window is ever made here: the pane decides what becomes of the address.
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create(
            &self,
            _: &WKWebView,
            _: &AnyObject,
            action: &AnyObject,
            features: &AnyObject,
        ) -> *const AnyObject {
            if let Some(wish) = wish(action) {
                // SAFETY: two nullable properties of `WKWindowFeatures`.
                let sized = unsafe {
                    let width: Option<Retained<AnyObject>> = msg_send![features, width];
                    let height: Option<Retained<AnyObject>> = msg_send![features, height];
                    width.is_some() || height.is_some()
                };
                let _ = self.ivars().messages.try_send(PageMessage::Window {
                    url: wish.url,
                    by_user: wish.by_user,
                    aside: wish.aside,
                    sized,
                });
            }
            std::ptr::null()
        }
    }
);

/// Takes over `page`'s new windows. The returned guard has to live as long as
/// the page, which holds it weakly.
pub(super) fn guard(
    page: &wry::WebView,
    messages: Sender<PageMessage>,
) -> Option<Retained<WindowGuard>> {
    let mtm = MainThreadMarker::new()?;
    let webview = page.webview();
    // SAFETY: on the main thread, as `mtm` shows.
    unsafe {
        let wry = webview.UIDelegate()?;
        let guard = mtm
            .alloc::<WindowGuard>()
            .set_ivars(Ivars { wry, messages });
        let guard: Retained<WindowGuard> = msg_send![super(guard), init];
        webview.setUIDelegate(Some(ProtocolObject::from_ref(&*guard)));
        Some(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_delegate_class_matches_its_protocol() {
        // Registering the class checks the method against the protocol, without a web view.
        assert!(WindowGuard::class().responds_to(sel!(
            webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:
        )));
    }
}
