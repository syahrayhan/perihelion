//! Runs Perihelion's own scripts in the page's isolated client world, so page
//! scripts can neither see their state nor replace what they call.

use block2::RcBlock;
use objc2::{MainThreadMarker, msg_send, runtime::AnyObject, sel};
use objc2_foundation::{NSDictionary, NSError, NSString};
use objc2_web_kit::{WKContentWorld, WKWebView};
use wry::WebViewExtMacOS as _;

/// Longest string a script may hand back.
const MAX_RESULT: usize = 4_096;

/// Runs `script`, a function body, in the main document. `args` become its
/// named arguments and `result` receives the string it returns, or `None` when
/// it failed. Returns false when the script could not be started.
///
/// The script is no click of the user's, where WebKit can be told: a public call counts as
/// one, after which a page nobody touched may ask to be kept.
pub(super) fn call(
    page: &wry::WebView,
    script: &str,
    args: &[(&str, &str)],
    result: impl Fn(Option<String>) + 'static,
) -> bool {
    quietly(&page.webview(), script, args, result)
}

/// [`call`] on the WebKit view itself.
pub(super) fn quietly(
    webview: &WKWebView,
    script: &str,
    args: &[(&str, &str)],
    result: impl Fn(Option<String>) + 'static,
) -> bool {
    send(webview, (false, true), MAX_RESULT, script, args, result)
}

/// Whether this WebKit runs a script without taking it for the user's gesture.
pub(super) fn can_be_quiet(webview: &WKWebView) -> bool {
    let quiet = sel!(_callAsyncJavaScript:arguments:inFrame:inContentWorld:withUserGesture:completionHandler:);
    // SAFETY: a question about a selector.
    unsafe { msg_send![webview, respondsToSelector: quiet] }
}

/// [`call`] for a script whose answer may be longer than the others'.
pub(super) fn call_long(
    page: &wry::WebView,
    max: usize,
    script: &str,
    args: &[(&str, &str)],
    result: impl Fn(Option<String>) + 'static,
) -> bool {
    send(&page.webview(), (false, true), max, script, args, result)
}

/// A script of the agent's tools, in the agent's own tab: it counts as a gesture, as the
/// click it may stand for would. With a longest result, and in the page's own world when
/// `page_world`, where its scripts' variables are.
pub(super) fn call_in(
    page: &wry::WebView,
    page_world: bool,
    max: usize,
    script: &str,
    args: &[(&str, &str)],
    result: impl Fn(Option<String>) + 'static,
) -> bool {
    let world = (page_world, false);
    send(&page.webview(), world, max, script, args, result)
}

fn send(
    webview: &WKWebView,
    (page_world, quiet): (bool, bool),
    max: usize,
    script: &str,
    args: &[(&str, &str)],
    result: impl Fn(Option<String>) + 'static,
) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let completion = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
        // WebKit owns these callback arguments until the block returns.
        let text = (!value.is_null() && error.is_null())
            .then(|| unsafe { &*value })
            .and_then(AnyObject::downcast_ref::<NSString>)
            .filter(|text| text.length() <= max)
            .map(NSString::to_string);
        result(text);
    });
    let keys: Vec<_> = args
        .iter()
        .map(|(key, _)| NSString::from_str(key))
        .collect();
    let values: Vec<_> = args
        .iter()
        .map(|(_, value)| NSString::from_str(value))
        .collect();
    let arguments = NSDictionary::<NSString, AnyObject>::from_slices(
        &keys
            .iter()
            .map(|key| -> &NSString { key })
            .collect::<Vec<_>>(),
        &values
            .iter()
            .map(|value| -> &AnyObject { value })
            .collect::<Vec<_>>(),
    );
    // The arguments are NSString values, never source text, and a nil frame
    // runs in the main document only.
    unsafe {
        let world = if page_world {
            WKContentWorld::pageWorld(mtm)
        } else {
            WKContentWorld::defaultClientWorld(mtm)
        };
        let script = NSString::from_str(script);
        if quiet && can_be_quiet(webview) {
            // A private method asked for above, with the types of its public sibling and
            // one flag. WebKit copies the block.
            let _: () = msg_send![
                webview,
                _callAsyncJavaScript: &*script,
                arguments: &*arguments,
                inFrame: None::<&AnyObject>,
                inContentWorld: &*world,
                withUserGesture: false,
                completionHandler: &*completion
            ];
        } else {
            webview.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                &script,
                Some(&arguments),
                None,
                &world,
                Some(&completion),
            );
        }
    }
    true
}
