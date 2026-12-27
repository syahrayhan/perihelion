//! Whether a page objects to being left. WebKit sends a page `beforeunload` only for a load
//! that stays in its process; a load for another site goes to another process without it, so
//! the page is asked here first. `tests/before_leave.rs` runs this file against real WebKit.

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, sel};
use objc2_foundation::{NSDictionary, NSError, NSString};
use objc2_web_kit::{WKContentWorld, WKWebView};

/// WebKit's own rule, on an event of the kind WebKit sends: a page nobody has touched is not
/// asked, and one objects by cancelling or by leaving a text.
// shortcut: the main frame only; a frame with unsaved changes is left unasked for another site.
const ASK: &str = r#"
    if (navigator.userActivation && !navigator.userActivation.hasBeenActive) return "";
    const event = document.createEvent("BeforeUnloadEvent");
    event.initEvent("beforeunload", false, true);
    window.dispatchEvent(event);
    return event.defaultPrevented || event.returnValue ? "stay" : "";
"#;

/// Whether `from` and `to` name one host, so that WebKit itself asks the page.
pub(super) fn same_host(from: &str, to: &str) -> bool {
    let host = |address: &str| {
        let url = url::Url::parse(address).ok()?;
        url.host_str().map(str::to_owned)
    };
    host(from).is_some_and(|from| Some(from) == host(to))
}

/// Asks the page on show. `done` gets true when it objects, and is never called for a page
/// that does not answer. The script is no gesture of the user's: a normal one would count as
/// touching the page.
pub(super) fn ask(webview: &WKWebView, done: impl Fn(bool) + 'static) {
    let quiet = sel!(_callAsyncJavaScript:arguments:inFrame:inContentWorld:withUserGesture:completionHandler:);
    // SAFETY: a question about a selector.
    let can: bool = unsafe { msg_send![webview, respondsToSelector: quiet] };
    let Some(mtm) = MainThreadMarker::new().filter(|_| can) else {
        return done(false);
    };
    let answer = RcBlock::new(move |value: *mut AnyObject, _: *mut NSError| {
        // SAFETY: WebKit passes nil or a valid object.
        let value = unsafe { value.as_ref() };
        let text = value.and_then(|value| value.downcast_ref::<NSString>());
        done(text.is_some_and(|text| text.length() > 0));
    });
    let arguments = NSDictionary::<NSString, AnyObject>::new();
    // SAFETY: on the main thread; a private method asked for above, with the types of its
    // public sibling and one flag. WebKit copies the block.
    unsafe {
        let world: Retained<WKContentWorld> = WKContentWorld::defaultClientWorld(mtm);
        let _: () = msg_send![
            webview,
            _callAsyncJavaScript: &*NSString::from_str(ASK),
            arguments: &*arguments,
            inFrame: None::<&AnyObject>,
            inContentWorld: &*world,
            withUserGesture: false,
            completionHandler: &*answer
        ];
    }
}
