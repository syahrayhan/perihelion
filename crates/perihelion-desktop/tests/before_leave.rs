//! What is put to a page before a load for another site, and what it tells of a refused camera,
//! run by real WebKit in a web view of no window, against a local server. No real camera or
//! microphone is asked for. Like `cookie_store`, a program of its
//! own: WebKit answers over the main thread's run loop.

#[cfg(target_os = "macos")]
#[path = "../src/browser_view/before_leave.rs"]
mod before_leave;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../src/browser_view/native_js.rs"]
mod native_js;

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    use objc2::rc::autoreleasepool;
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly as _};
    use objc2_foundation::{NSDate, NSError, NSRect, NSRunLoop, NSString, NSURL, NSURLRequest};
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};

    fn run_loop_for(time: Duration) {
        autoreleasepool(|_| {
            NSRunLoop::currentRunLoop()
                .runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(time.as_secs_f64()));
        });
    }

    let server = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut request = [0; 2048];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let script = match request.split_whitespace().nth(1).unwrap_or("/") {
                    "/returns" => r#"window.onbeforeunload = () => "unsaved";"#,
                    "/cancels" => r#"addEventListener("beforeunload", e => e.preventDefault());"#,
                    "/sets" => r#"addEventListener("beforeunload", e => e.returnValue = "x");"#,
                    "/form" => r#"document.write("<input type=password value=x>");"#,
                    "/never" => r#"addEventListener("beforeunload", () => { for (;;) {} });"#,
                    _ => "",
                };
                let body = format!("<!doctype html><body><script>{script}</script>");
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });

    let mtm = MainThreadMarker::new().expect("main thread");
    // SAFETY: on the main thread; nothing this view does is kept.
    let view = || unsafe {
        let configuration = WKWebViewConfiguration::new(mtm);
        configuration.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
        WKWebView::initWithFrame_configuration(
            WKWebView::alloc(mtm),
            NSRect::default(),
            &configuration,
        )
    };
    let load = |page: &WKWebView, path: &str| {
        let address = format!("http://127.0.0.1:{port}{path}");
        let url = NSURL::URLWithString(&NSString::from_str(&address)).unwrap();
        // SAFETY: on the main thread.
        unsafe { page.loadRequest(&NSURLRequest::requestWithURL(&url)) };
        let end = Instant::now() + Duration::from_secs(30);
        run_loop_for(Duration::from_millis(100));
        // SAFETY: on the main thread.
        while unsafe { page.isLoading() } {
            assert!(Instant::now() < end, "{path} did not load");
            run_loop_for(Duration::from_millis(20));
        }
        run_loop_for(Duration::from_millis(200));
    };
    // What a click in the page does: a script of the app's own counts as one.
    let touch = |page: &WKWebView| {
        // SAFETY: on the main thread.
        unsafe { page.evaluateJavaScript_completionHandler(&NSString::from_str("1"), None) };
        run_loop_for(Duration::from_millis(200));
    };
    let ask = |page: &WKWebView| -> Receiver<bool> {
        let (done, answer) = channel();
        before_leave::ask(page, move |objects| {
            let _ = done.send(objects);
        });
        answer
    };
    let wait = |answer: Receiver<bool>, limit: Duration| {
        let end = Instant::now() + limit;
        loop {
            if let Ok(answer) = answer.try_recv() {
                return Some(answer);
            }
            if Instant::now() > end {
                return None;
            }
            run_loop_for(Duration::from_millis(10));
        }
    };

    for (path, touched, objects) in [
        ("/returns", false, false),
        ("/returns", true, true),
        ("/cancels", true, true),
        ("/sets", true, true),
        ("/clean", true, false),
    ] {
        let page = view();
        load(&page, path);
        if touched {
            touch(&page);
        }
        let answer = wait(ask(&page), Duration::from_secs(30));
        assert_eq!(answer, Some(objects), "{path}, touched: {touched}");
        // Asking is no touch: the same page answers the same again.
        let answer = wait(ask(&page), Duration::from_secs(30));
        assert_eq!(answer, Some(objects), "{path}, asked twice");
        println!("before_leave: {path}, touched {touched}: objects {objects}");
    }
    let page = view();
    load(&page, "/never");
    touch(&page);
    assert_eq!(wait(ask(&page), Duration::from_secs(1)), None);
    println!("before_leave: /never does not answer within a second");

    // What the app runs in a page by itself, as when a load finishes with the find bar open,
    // a recording or a separate window: the page stays untouched.
    let page = view();
    load(&page, "/returns");
    let run = |page: &WKWebView, script: &str, args: &[(&str, &str)]| {
        let (done, ran) = channel();
        assert!(native_js::quietly(page, script, args, move |text| {
            let _ = done.send(text.is_some());
        }));
        assert_eq!(wait(ran, Duration::from_secs(30)), Some(true), "{args:?}");
    };
    let dress = |page: &WKWebView, op: &str| {
        let args = [("op", op), ("keys", "1"), ("mouse", "1"), ("cursor", "1")];
        let args = [&args[..], &[("color", "#336699")]].concat();
        run(page, include_str!("../src/browser_view/record.js"), &args);
    };
    dress(&page, "start");
    dress(&page, "stop");
    let find = include_str!("../src/browser_view/find.js");
    run(&page, find, &[("query", "a"), ("operation", "start")]);
    assert_eq!(wait(ask(&page), Duration::from_secs(30)), Some(false));
    println!("before_leave: the app's own scripts leave a page untouched");

    let text = |page: &WKWebView, code: &str| -> String {
        let (done, answer) = channel();
        let done = block2::RcBlock::new(move |value: *mut AnyObject, _: *mut NSError| {
            // SAFETY: WebKit passes nil or a valid object.
            let value = unsafe { value.as_ref() };
            let value = value.and_then(|value| value.downcast_ref::<NSString>());
            let _ = done.send(value.map(ToString::to_string).unwrap_or_default());
        });
        // SAFETY: on the main thread; WebKit copies the block.
        unsafe {
            page.evaluateJavaScript_completionHandler(&NSString::from_str(code), Some(&done));
        }
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(value) = answer.try_recv() {
                return value;
            }
            assert!(Instant::now() < end, "WebKit did not answer");
            run_loop_for(Duration::from_millis(10));
        }
    };

    let until = |page: &WKWebView, condition: &str| {
        let end = Instant::now() + Duration::from_secs(30);
        while text(page, &format!("String({condition})")) != "true" {
            assert!(Instant::now() < end, "never came: {condition}");
            run_loop_for(Duration::from_millis(10));
        }
    };

    // A page left while it was dressed comes back so; undressing it then, though nothing is
    // recorded any more, shows its fields again.
    let page = view();
    load(&page, "/form");
    let dressed = |page: &WKWebView| {
        let fill = "document.querySelector('input').style.webkitTextFillColor";
        text(page, fill) == "transparent"
    };
    dress(&page, "start");
    assert!(dressed(&page));
    load(&page, "/clean");
    dress(&page, "stop");
    // SAFETY: on the main thread.
    unsafe { page.goBack() };
    until(&page, "document.querySelector('input') !== null");
    println!("before_leave: back, still dressed: {}", dressed(&page));
    dress(&page, "stop");
    assert!(!dressed(&page));

    // The camera and microphone here are made up: the page's own are replaced first.
    let page = view();
    load(&page, "/clean");
    text(
        &page,
        r#"window.said = []; window.ipc = { postMessage: (m) => said.push(m) };
           window.failed = "";
           Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: {
             getUserMedia: (w) => Promise.reject({ name: w.video ? "NotAllowedError" : "NotFoundError" })
           } }); ''"#,
    );
    text(&page, include_str!("../src/browser_view/media.js"));
    text(
        &page,
        "for (const w of [{ video: true, audio: true }, { audio: true }])
           navigator.mediaDevices.getUserMedia(w).catch((e) => { failed += e.name + ' '; }); ''",
    );
    until(&page, "failed.split(' ').length > 2");
    assert_eq!(
        text(&page, "said.join('|')"),
        r#"{"kind":"media-refused","text":"camera,microphone"}"#
    );
    assert_eq!(text(&page, "failed"), "NotAllowedError NotFoundError ");
    println!("before_leave: a refused camera is told, and the page still sees the refusal");

    let here = format!("http://127.0.0.1:{port}/a");
    assert!(before_leave::same_host(&here, "http://127.0.0.1:1/b"));
    assert!(!before_leave::same_host(
        &here,
        &format!("http://localhost:{port}/a")
    ));
    assert!(!before_leave::same_host(&here, "about:blank"));
    println!("before_leave: all passed");
}
