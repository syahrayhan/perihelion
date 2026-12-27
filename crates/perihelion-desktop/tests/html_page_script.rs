//! An HTML file as the file viewer serves it, in a real web view of no window: what WebKit
//! makes of the page's policy and of the content rules. A program of its own, like
//! `record_script`: WebKit answers over the main thread's run loop.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::cell::RefCell;
    use std::ptr::NonNull;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::{MainThreadMarker, MainThreadOnly as _};
    use objc2_app_kit::{NSBackingStoreType, NSView, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSDate, NSError, NSRect, NSRunLoop, NSString};
    use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore};
    use perihelion_engine::{PAGE_SCHEME, PageFolder, content_rules};
    use raw_window_handle::{AppKitWindowHandle, HasWindowHandle, RawWindowHandle, WindowHandle};
    use wry::WebViewExtMacOS as _;

    const PAGE: &str = r#"<!doctype html><head><link rel="stylesheet" href="style.css"></head>
        <body><p id="p">x</p><script src="app.js"></script></body>"#;
    const APP: &str = r#"addEventListener("load", async () => {
        const seen = { origin: window.origin, color: getComputedStyle(document.getElementById("p")).color };
        try { localStorage.setItem("k", "v"); seen.storage = "kept"; } catch (_) { seen.storage = "refused"; }
        for (const [name, path] of [["hidden", ".env"], ["above", "../secret.js"], ["host", "file:///etc/hosts"]]) {
          try { const answer = await fetch(path); seen[name] = answer.status + ":" + (await answer.text()); }
          catch (_) { seen[name] = "refused"; }
        }
        alert("a dialog must not open");
        seen.popup = window.open("about:blank") === null ? "refused" : "opened";
        window.ipc.postMessage(JSON.stringify(seen));
      });"#;

    struct Host(Retained<NSView>);
    impl HasWindowHandle for Host {
        fn window_handle(&self) -> Result<WindowHandle<'_>, raw_window_handle::HandleError> {
            let view = NonNull::from(&*self.0).cast();
            let handle = RawWindowHandle::AppKit(AppKitWindowHandle::new(view));
            // SAFETY: the view lives as long as `self`.
            Ok(unsafe { WindowHandle::borrow_raw(handle) })
        }
    }

    fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(value) = ready() {
                return value;
            }
            assert!(Instant::now() < end, "{what}");
            autoreleasepool(|_| {
                NSRunLoop::currentRunLoop()
                    .runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.01));
            });
        }
    }

    let dir = tempfile::tempdir().expect("a folder");
    let site = dir.path().join("site");
    std::fs::create_dir(&site).unwrap();
    std::fs::write(site.join("index.html"), PAGE).unwrap();
    std::fs::write(site.join("app.js"), APP).unwrap();
    std::fs::write(site.join("style.css"), "p { color: rgb(1, 2, 3) }").unwrap();
    std::fs::write(site.join(".env"), "env-secret").unwrap();
    std::fs::write(dir.path().join("secret.js"), "above-secret").unwrap();
    let folder = PageFolder::open(dir.path(), &site.join("index.html")).unwrap();
    let address = folder.url();

    let mtm = MainThreadMarker::new().expect("the main thread");
    // Never ordered in, so nothing shows on screen; wry asks its view for a window.
    // SAFETY: a plain window that this program keeps and never closes.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(
                Default::default(),
                objc2_foundation::NSSize::new(400., 300.),
            ),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    let host = Host(window.contentView().expect("a view"));
    let (told, heard) = channel();
    let page = wry::WebViewBuilder::new()
        .with_incognito(true)
        .with_ipc_handler(move |request| {
            let _ = told.send(request.body().clone());
        })
        .with_custom_protocol(PAGE_SCHEME.to_owned(), move |_, request| {
            // The headers `visual_page` answers with.
            let answer = wry::http::Response::builder().header("Access-Control-Allow-Origin", "*");
            match folder.file(request.uri().path()) {
                Some(file) => {
                    let answer = answer.header("Content-Type", file.mime);
                    match file.policy {
                        Some(policy) => answer.header("Content-Security-Policy", policy),
                        None => answer,
                    }
                    .body(file.body.into())
                }
                None => answer.status(404).body(Vec::new().into()),
            }
            .unwrap()
        })
        .build_as_child(&host)
        .expect("a web view");

    // The strictest rules: every address of the network is blocked.
    let rules = RefCell::new(None);
    let compiled = std::rc::Rc::new(rules);
    let into = compiled.clone();
    let done = block2::RcBlock::new(move |list: *mut WKContentRuleList, _: *mut NSError| {
        // SAFETY: WebKit owns the list until the block returns.
        *into.borrow_mut() = unsafe { Retained::retain(list) };
    });
    // SAFETY: on the main thread; the store copies the strings and keeps the block.
    unsafe {
        WKContentRuleListStore::defaultStore(mtm)
            .expect("a rule store")
            .compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                Some(&NSString::from_str("perihelion-visual-offline")),
                Some(&NSString::from_str(&content_rules(false))),
                Some(&done),
            );
    }
    let list = wait("the rules did not compile", || compiled.borrow_mut().take());
    // SAFETY: on the main thread.
    unsafe { page.manager().addContentRuleList(&list) };
    page.load_url(&address).expect("the page loads");

    let said = wait("the page said nothing", || heard.try_recv().ok());
    let said: serde_json::Value = serde_json::from_str(&said).expect("JSON");
    println!("{said}");
    // No origin of its own, so nothing is kept for it.
    assert_eq!(said["origin"], "null");
    assert_eq!(said["storage"], "refused");
    // Its own folder's files load.
    assert_eq!(said["color"], "rgb(1, 2, 3)");
    for name in ["hidden", "above", "host"] {
        let got = said[name].as_str().unwrap();
        assert!(
            !got.contains("secret") && !got.contains("localhost"),
            "{name}: {got}"
        );
    }
    assert_eq!(said["popup"], "refused");
    println!("html_page_script: a page reads its own folder, with no origin and no dialogs");
}
