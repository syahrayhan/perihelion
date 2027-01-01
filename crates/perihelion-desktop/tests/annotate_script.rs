//! The annotation's page script, run by WebKit in a web view of no window on a page of its
//! own, and what it hands over read as Perihelion reads it. A program of its own, like
//! `record_script`: WebKit answers over the main thread's run loop.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly as _};
    use objc2_foundation::{NSDate, NSError, NSRect, NSRunLoop, NSString, NSURL};
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration};
    use perihelion_engine::AnnotationSession;

    const SCRIPT: &str = include_str!("../src/browser_view/annotate.js");
    const DRESS: &str = include_str!("../src/browser_view/record.js");
    const PAGE: &str = r#"<head><title>Sign in</title></head><body>
        <form id="form" style="padding: 1px; margin-top: 2px">
          <label>Name shown</label>
          <input id="name" value="typed-name-secret">
          <input id="pass" type="password" value="hunter2-secret">
          <input type="hidden" name="csrf" value="csrf-secret">
          <input id="card" autocomplete="cc-number" value="4111-secret">
          <textarea id="note">textarea-secret</textarea>
          <div contenteditable="true">editable-secret</div>
          <a href="/next?token=link-secret#frag-secret">Onward</a>
          <button id="go">Go</button>
        </form>
        <input id="new" autocomplete="new-password" title="new-password-title-secret">
        <div role="textbox"><p><span id="typed">typed-span-secret</span></p></div>
        <script>
          document.getElementById("name").value = "live-secret";
          document.getElementById("pass").value = "live-password-secret";
        </script>"#;

    fn run_loop_for(time: Duration) {
        autoreleasepool(|_| {
            NSRunLoop::currentRunLoop()
                .runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(time.as_secs_f64()));
        });
    }

    fn js(page: &WKWebView, code: &str) -> String {
        let (done, answer) = channel();
        let done = block2::RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            // SAFETY: WebKit passes nil or valid objects.
            let (value, error) = unsafe { (value.as_ref(), error.as_ref()) };
            let text = value
                .and_then(|value| value.downcast_ref::<NSString>())
                .map(ToString::to_string);
            let failed = error.map(|error| format!("{error:?}"));
            let _ = done.send((text, failed));
        });
        // SAFETY: on the main thread; WebKit copies the block.
        unsafe {
            page.evaluateJavaScript_completionHandler(&NSString::from_str(code), Some(&done));
        }
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok((value, failed)) = answer.try_recv() {
                assert_eq!(failed, None, "{code}");
                return value.unwrap_or_default();
            }
            assert!(Instant::now() < end, "WebKit did not answer");
            run_loop_for(Duration::from_millis(10));
        }
    }

    /// Lets WebKit work until `condition` holds in the page, however busy the machine is.
    fn until(page: &WKWebView, condition: &str) {
        let end = Instant::now() + Duration::from_secs(30);
        while js(page, &format!("String({condition})")) != "true" {
            assert!(Instant::now() < end, "never came: {condition}");
            run_loop_for(Duration::from_millis(10));
        }
    }

    const LOADED: &str = r#"location.href === "https://example.invalid/"
        && document.readyState === "complete""#;

    /// The script's body run as Perihelion runs it, with these arguments.
    fn script(page: &WKWebView, op: &str, token: &str) -> String {
        js(
            page,
            &format!(
                r##"(() => {{ const op = "{op}", token = "{token}", seen = "0", tool = "",
                    property = "", value = "", color = "#3366cc";
{SCRIPT}
                }})()"##
            ),
        )
    }

    /// `record.js` as a picture and a recording run it.
    fn dress(page: &WKWebView, op: &str) {
        let answer = js(
            page,
            &format!(
                r##"(() => {{ const op = "{op}", keys = "0", mouse = "0", cursor = "0",
                    color = "#3366cc";
{DRESS}
                }})()"##
            ),
        );
        assert_eq!(answer, "ok");
    }

    /// What `run` of the running session answers, also when that is a promise.
    fn answer(page: &WKWebView, run: &str) -> String {
        js(
            page,
            &format!(
                r#"window.got = null; Promise.resolve(perihelionAnnotation.run({run}))
                    .then((reply) => (window.got = reply ?? "")); """#
            ),
        );
        until(page, "window.got !== null");
        js(page, "window.got")
    }

    let mtm = MainThreadMarker::new().expect("main thread");
    // SAFETY: WebKit objects made and used on the main thread.
    let page: Retained<WKWebView> = unsafe {
        let mut frame = NSRect::default();
        frame.size.width = 600.;
        frame.size.height = 400.;
        let page = WKWebView::initWithFrame_configuration(
            WKWebView::alloc(mtm),
            frame,
            &WKWebViewConfiguration::new(mtm),
        );
        page.loadHTMLString_baseURL(
            &NSString::from_str(PAGE),
            NSURL::URLWithString(&NSString::from_str("https://example.invalid/")).as_deref(),
        );
        page
    };
    until(&page, LOADED);
    let url = url::Url::parse("https://example.invalid/sign-in?from=a").unwrap();
    let mut session = AnnotationSession::default();
    let token = session.token().to_owned();
    assert_eq!(script(&page, "start", &token), "ok");
    // Another token reaches nothing, and keys the page makes are not the user's.
    assert_eq!(script(&page, "end", "another"), "");
    js(
        &page,
        r#"window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); """#,
    );
    assert_eq!(js(&page, "typeof perihelionAnnotation"), "object");

    let form = r#"document.getElementById("form")"#;
    js(&page, &format!(r#"perihelionAnnotation.pick({form}); """#));
    assert!(session.accept(Some(&answer(&page, r#""wait", { seen: "0" }"#))));
    assert_eq!(session.status().elements, 1);
    assert!(session.status().styles.is_some());

    // A style is tried on the page, taken back by undo, and gone when the session ends.
    let tried = r#"["border-width", "border-style", "color"]
        .map((name) => document.getElementById("form").style.getPropertyValue(name)).join("|")"#;
    answer(
        &page,
        r#""style", { property: "color", value: "rgb(255, 0, 0)" }"#,
    );
    answer(
        &page,
        r#""style", { property: "border-width", value: "3px" }"#,
    );
    assert_eq!(js(&page, tried), "3px|solid|rgb(255, 0, 0)");
    answer(&page, r#""undo", {}"#);
    assert_eq!(js(&page, tried), "||rgb(255, 0, 0)");

    let reply = answer(&page, r#""collect", {}"#);
    for secret in [
        "typed-name-secret",
        "live-secret",
        "hunter2-secret",
        "live-password-secret",
        "csrf-secret",
        "4111-secret",
        "textarea-secret",
        "editable-secret",
        "link-secret",
        "frag-secret",
        "value=",
    ] {
        assert!(!reply.contains(secret), "{secret}: {reply}");
    }
    let (annotation, shot) = session
        .collected(Some(&reply), &url)
        .expect("an annotation");
    assert_eq!(annotation.page, "https://example.invalid/sign-in");
    assert_eq!(annotation.title, "Sign in");
    let [element] = &annotation.elements[..] else {
        panic!("one element");
    };
    assert_eq!(
        (element.tag.as_str(), element.selector.as_str()),
        ("form", "#form")
    );
    assert!(element.html.contains("Name shown"), "{}", element.html);
    assert!(element.html.contains(r#"href="/next""#), "{}", element.html);
    assert_eq!(annotation.style_changes.len(), 1);
    assert_eq!(annotation.style_changes[0].property, "color");
    assert!(shot.is_some());

    // A second element replaces the first, whose styles are then as they were; undo returns it.
    js(
        &page,
        r#"perihelionAnnotation.pick(document.getElementById("go"), false); """#,
    );
    assert_eq!(js(&page, tried), "||");
    answer(&page, r#""undo", {}"#);
    assert_eq!(js(&page, tried), "||rgb(255, 0, 0)");

    // A box around nothing is a region of its own.
    js(
        &page,
        r#"perihelionAnnotation.region({ x: 500, y: 300, width: 40, height: 40 }); """#,
    );
    assert!(session.accept(Some(&answer(&page, r#""wait", { seen: "0" }"#))));
    assert_eq!(
        (session.status().elements, session.status().regions),
        (1, 1)
    );

    // Leaving the address ends it, with the page as it was.
    js(&page, r#"location.hash = "elsewhere"; """#);
    until(&page, r#"typeof perihelionAnnotation === "undefined""#);
    assert_eq!(js(&page, tried), "||");
    assert_eq!(
        js(&page, &format!(r#"{form}.style.cssText"#)),
        "padding: 1px; margin-top: 2px;"
    );
    let session = AnnotationSession::default();
    let token = session.token().to_owned();
    assert_eq!(script(&page, "start", &token), "ok");
    // A new password, and what lies anywhere inside a text box, is typed.
    for (picked, secret) in [
        ("new", "new-password-title-secret"),
        ("typed", "typed-span-secret"),
    ] {
        js(
            &page,
            &format!(
                r#"perihelionAnnotation.pick(document.getElementById("{picked}"), false); """#
            ),
        );
        let reply = answer(&page, r#""collect", {}"#);
        assert!(!reply.contains(secret), "{secret}: {reply}");
    }

    // A style tried on a secret field is gone, in whatever order the field was hidden for a
    // picture or a recording.
    let field = r#"document.getElementById("pass")"#;
    let left = format!("{field}.style.cssText");
    let red = r#""style", { property: "color", value: "rgb(255, 0, 0)" }"#;
    let pick = format!(r#"perihelionAnnotation.pick({field}, false); """#);
    // Attach: hidden for the picture after the style, and the session ends before it shows.
    js(&page, &pick);
    answer(&page, red);
    dress(&page, "start");
    script(&page, "end", &token);
    assert_eq!(
        js(&page, &format!(r#"{field}.style.webkitTextFillColor"#)),
        "transparent"
    );
    dress(&page, "stop");
    assert_eq!(js(&page, &left), "");
    // A recording that ran before the style was tried, and ends before the session.
    assert_eq!(script(&page, "start", &token), "ok");
    dress(&page, "start");
    js(&page, &pick);
    answer(&page, red);
    dress(&page, "stop");
    script(&page, "end", &token);
    assert_eq!(js(&page, &left), "");
    println!("annotate_script: nothing typed is handed over, and the page is left as it was");
}
