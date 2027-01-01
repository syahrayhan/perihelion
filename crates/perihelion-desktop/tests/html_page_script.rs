//! An HTML file as the file viewer serves it, in a real web view of a window that is never
//! shown: what WebKit makes of the page's policy, of the content rules and of the viewer's
//! own guard, run from the viewer's code. A program of its own, like `record_script`: WebKit
//! answers over the main thread's run loop.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
#[path = "../src/browser_view/file_page.rs"]
mod file_page;

#[cfg(target_os = "macos")]
fn main() {
    use std::cell::RefCell;
    use std::ptr::NonNull;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly as _};
    use objc2_app_kit::{
        NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSView, NSWindow,
        NSWindowStyleMask,
    };
    use objc2_foundation::{NSDate, NSError, NSPoint, NSRect, NSRunLoop, NSSize, NSString};
    use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore};
    use perihelion_engine::{PageFolder, content_rules};
    use raw_window_handle::{AppKitWindowHandle, HasWindowHandle, RawWindowHandle, WindowHandle};
    use wry::WebViewExtMacOS as _;

    const PAGE: &str = r##"<!doctype html><head><link rel="stylesheet" href="style.css"></head>
        <body><p id="p">x</p>
        <a id="big" href="https://example.invalid/clicked?a=1#b"
           style="position:fixed;inset:0;display:block">a link over the whole page</a>
        <a id="jump" href="#anchor">jump</a><div id="anchor">here</div>
        <form id="form" action="#posted" method="post"></form>
        <script src="app.js"></script></body>"##;
    const APP: &str = r##"addEventListener("load", async () => {
        // Kept over a load of this web view's page again.
        window.name = String((Number(window.name) || 0) + 1);
        const seen = { origin: window.origin, color: getComputedStyle(document.getElementById("p")).color };
        try { localStorage.setItem("k", "v"); seen.storage = "kept"; } catch (_) { seen.storage = "refused"; }
        for (const [name, path] of [["hidden", ".env"], ["above", "../secret.js"], ["host", "file:///etc/hosts"]]) {
          try { const answer = await fetch(path); seen[name] = answer.status + ":" + (await answer.text()); }
          catch (_) { seen[name] = "refused"; }
        }
        alert("a dialog must not open");
        seen.bridge = typeof window.ipc + " " + typeof window.webkit?.messageHandlers?.perihelionLink;
        seen.popup = window.open("https://example.invalid/popup") === null ? "refused" : "opened";
        // Nothing of these is the user's click.
        document.getElementById("big").click();
        document.getElementById("big").dispatchEvent(new MouseEvent("click", { bubbles: true }));
        // A frame keeps what the viewer gives it.
        seen.frame = await new Promise((done) => {
          addEventListener("message", (event) => done(event.data), { once: true });
          setTimeout(() => done("nothing"), 5000);
          const frame = document.createElement("iframe");
          frame.src = "data:text/html,<script>parent.postMessage('framed', '*')</scr" + "ipt>";
          document.body.appendChild(frame);
        });
        document.getElementById("jump").click();
        await new Promise((done) => setTimeout(done, 200));
        seen.jump = location.hash;
        // None of these may take the page anywhere, or load it again.
        const own = location.href.split("#")[0];
        const again = document.createElement("meta");
        again.httpEquiv = "refresh";
        again.content = "0";
        for (const go of [
          () => (location.href = "data:text/html,<p>elsewhere</p>"),
          () => (location.href = URL.createObjectURL(new Blob(["<p>x</p>"], { type: "text/html" }))),
          () => (location.href = "about:blank"),
          () => (location.href = own),
          () => location.reload(),
          () => document.getElementById("form").submit(),
          () => document.head.appendChild(again),
          () => (location.href = "https://example.invalid/away"),
        ]) {
          try { go(); } catch (_) {}
          await new Promise((done) => setTimeout(done, 300));
        }
        location.hash = "last";
        await new Promise((done) => setTimeout(done, 300));
        seen.stayed = location.href === own + "#last" && !!document.getElementById("anchor");
        seen.loads = window.name;
        window.seen = JSON.stringify(seen);
      });"##;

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
            NSRect::new(Default::default(), NSSize::new(400., 300.)),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    let host = Host(window.contentView().expect("a view"));
    let page = crate::file_page::builder(folder, || {})
        .with_bounds(wry::Rect {
            position: wry::dpi::LogicalPosition::new(0., 0.).into(),
            size: wry::dpi::LogicalSize::new(400., 300.).into(),
        })
        .build_as_child(&host)
        .expect("a web view");
    let (told, heard) = channel();
    let _top = crate::file_page::guard(&page, move |link| {
        let _ = told.send(link);
    })
    .expect("a guard");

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

    // Asked of WebKit itself: wry keeps a script asked before the first load, and
    // drops who asked.
    let view = page.webview();
    let read = |script: &str| {
        let (done, answer) = channel();
        let done = block2::RcBlock::new(move |value: *mut AnyObject, _: *mut NSError| {
            // SAFETY: WebKit passes nil or a valid object.
            let value = unsafe { value.as_ref() };
            let text = value.and_then(|value| value.downcast_ref::<NSString>());
            let _ = done.send(text.map(ToString::to_string));
        });
        // SAFETY: on the main thread; WebKit copies the block.
        unsafe {
            view.evaluateJavaScript_completionHandler(&NSString::from_str(script), Some(&done));
        }
        wait("the page did not answer", || answer.try_recv().ok())
    };
    let said = wait("the page said nothing", || read("window.seen"));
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
    // No way to the app from the page's world, no window, and no question unclicked.
    assert_eq!(said["bridge"], "undefined undefined");
    assert_eq!(said["popup"], "refused");
    assert_eq!(
        heard.try_iter().collect::<Vec<String>>(),
        Vec::<String>::new()
    );
    // Only Perihelion loads the top page; jumps in it and its frames work.
    assert_eq!(said["frame"], "framed");
    assert_eq!(said["jump"], "#anchor");
    assert_eq!(said["stayed"], true);
    assert_eq!(said["loads"], "1");

    // The user's own click asks, with the whole address.
    for (kind, pressure) in [
        (NSEventType::LeftMouseDown, 1.),
        (NSEventType::LeftMouseUp, 0.),
    ] {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            NSPoint::new(200., 150.),
            NSEventModifierFlags::empty(),
            0.,
            window.windowNumber(),
            None,
            0,
            1,
            pressure,
        )
        .expect("an event");
        match kind {
            NSEventType::LeftMouseDown => view.mouseDown(&event),
            _ => view.mouseUp(&event),
        }
    }
    let link = wait("a click asked nothing", || heard.try_recv().ok());
    assert_eq!(link, "https://example.invalid/clicked?a=1#b");
    println!(
        "html_page_script: a page reads its own folder, with no origin, no dialogs and no way \
         to the app, stays where Perihelion loaded it, and asks for a link only on a click"
    );
}
