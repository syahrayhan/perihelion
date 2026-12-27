//! Whether a page objects to being left. WebKit sends a page `beforeunload` only for a load
//! that stays in its process; a load for another site goes to another process without it, so
//! the page is asked here first. `tests/before_leave.rs` runs this file against real WebKit.

use objc2_web_kit::WKWebView;

use super::native_js;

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
/// that does not answer.
pub(super) fn ask(webview: &WKWebView, done: impl Fn(bool) + 'static) {
    // A question that counted as a touch would answer for itself: better none.
    if !native_js::can_be_quiet(webview) {
        return done(false);
    }
    native_js::quietly(webview, ASK, &[], move |text| {
        done(text.is_some_and(|text| !text.is_empty()));
    });
}
