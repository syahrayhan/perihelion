//! What a page wants in a new window or tab, and whether the user asked, and the
//! questions WebKit puts to its UI delegate. wry hands on the address alone of a
//! new window and answers none of the questions, so both are read here.

use std::rc::Rc;

use async_channel::Sender;
use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_foundation::{NSString, NSURL};
use objc2_web_kit::{WKUIDelegate, WKWebView};
use wry::WebViewExtMacOS as _;

use super::PageMessage;
use super::asks::{Answer, Asks, Device, mouse};

/// `WKPermissionDecisionGrant` and `Deny`.
const GRANT: isize = 1;
const DENY: isize = 2;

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
    asks: Rc<Asks>,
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

        // Private in WebKit; without it a page with unsaved changes is left unasked.
        #[unsafe(method(_webView:runBeforeUnloadConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn before_unload(
            &self,
            _: &WKWebView,
            _: &NSString,
            _: &AnyObject,
            done: &Block<dyn Fn(Bool)>,
        ) {
            let done = done.copy();
            // Already asked, before the load.
            if self.ivars().asks.agreed() {
                return done.call((Bool::new(true),));
            }
            if mouse::just_pressed() || mouse::menu_chosen() {
                self.ivars().asks.leaving();
            }
            let answer = Answer::new(move |leave| done.call((Bool::new(leave),)));
            let message = match self.ivars().asks.ask_to_leave(answer) {
                true => PageMessage::LeaveAsked,
                false => PageMessage::Stayed,
            };
            let _ = self.ivars().messages.try_send(message);
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn capture(
            &self,
            _: &WKWebView,
            _: &AnyObject,
            frame: &AnyObject,
            kind: isize,
            done: &Block<dyn Fn(isize)>,
        ) {
            // `WKMediaCaptureType`.
            let devices = match kind {
                0 => vec![Device::Camera],
                1 => vec![Device::Microphone],
                _ => vec![Device::Camera, Device::Microphone],
            };
            self.want(frame, devices, done);
        }

        // macOS 27 and later.
        #[unsafe(method(webView:requestGeolocationPermissionForOrigin:initiatedByFrame:decisionHandler:))]
        fn location(
            &self,
            _: &WKWebView,
            _: &AnyObject,
            frame: &AnyObject,
            done: &Block<dyn Fn(isize)>,
        ) {
            self.want(frame, vec![Device::Location], done);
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

impl WindowGuard {
    /// Puts the question of `frame`, named by its own origin, to the pane.
    fn want(&self, frame: &AnyObject, devices: Vec<Device>, done: &Block<dyn Fn(isize)>) {
        let done = done.copy();
        let answer = Answer::new(move |yes| done.call((if yes { GRANT } else { DENY },)));
        if self.ivars().asks.want(origin_of(frame), devices, answer) {
            let _ = self.ivars().messages.try_send(PageMessage::SiteWanted);
        }
    }
}

/// `scheme://host[:port]` of a `WKFrameInfo`, or nothing for an origin without a host.
fn origin_of(frame: &AnyObject) -> String {
    // SAFETY: on the main thread; three properties of the frame's `WKSecurityOrigin`.
    let (scheme, host, port) = unsafe {
        let origin: Retained<AnyObject> = msg_send![frame, securityOrigin];
        let scheme: Retained<NSString> = msg_send![&*origin, protocol];
        let host: Retained<NSString> = msg_send![&*origin, host];
        let port: isize = msg_send![&*origin, port];
        (scheme.to_string(), host.to_string(), port)
    };
    origin(&scheme, &host, port)
}

fn origin(scheme: &str, host: &str, port: isize) -> String {
    match (host, port) {
        ("", _) => String::new(),
        // WebKit says 0 for the scheme's own port.
        (_, 0) => format!("{scheme}://{host}"),
        _ => format!("{scheme}://{host}:{port}"),
    }
}

/// Takes over `page`'s new windows and questions. The returned guard has to live as
/// long as the page, which holds it weakly.
pub(super) fn guard(
    page: &wry::WebView,
    messages: Sender<PageMessage>,
    asks: Rc<Asks>,
) -> Option<Retained<WindowGuard>> {
    let mtm = MainThreadMarker::new()?;
    mouse::watch();
    let webview = page.webview();
    // SAFETY: on the main thread, as `mtm` shows.
    unsafe {
        let wry = webview.UIDelegate()?;
        let guard = mtm.alloc::<WindowGuard>().set_ivars(Ivars {
            wry,
            messages,
            asks,
        });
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
        // Registering the class checks each method against the protocol, without a web view.
        for selector in [
            sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:),
            sel!(_webView:runBeforeUnloadConfirmPanelWithMessage:initiatedByFrame:completionHandler:),
            sel!(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:),
            sel!(webView:requestGeolocationPermissionForOrigin:initiatedByFrame:decisionHandler:),
        ] {
            assert!(WindowGuard::class().responds_to(selector));
        }
    }

    #[test]
    fn an_origin_names_its_port_only_when_it_is_not_the_schemes_own() {
        assert_eq!(origin("https", "a.invalid", 0), "https://a.invalid");
        assert_eq!(origin("http", "localhost", 3000), "http://localhost:3000");
        assert_eq!(origin("file", "", 0), "");
    }
}
