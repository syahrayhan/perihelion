//! The question put to a page before a load for another site, run by real WebKit in a web view
//! of no window, against a server on two local names. Like `cookie_store`, a program of its
//! own: WebKit answers over the main thread's run loop.

#[cfg(target_os = "macos")]
#[path = "../src/browser_view/before_leave.rs"]
mod before_leave;

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    use objc2::rc::autoreleasepool;
    use objc2::{MainThreadMarker, MainThreadOnly as _};
    use objc2_foundation::{NSDate, NSRect, NSRunLoop, NSString, NSURL, NSURLRequest};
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

    let here = format!("http://127.0.0.1:{port}/a");
    assert!(before_leave::same_host(&here, "http://127.0.0.1:1/b"));
    assert!(!before_leave::same_host(
        &here,
        &format!("http://localhost:{port}/a")
    ));
    assert!(!before_leave::same_host(&here, "about:blank"));
    println!("before_leave: all passed");
}
