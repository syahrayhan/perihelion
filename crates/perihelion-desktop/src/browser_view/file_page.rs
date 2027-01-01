//! The web view of an HTML file: the file's own folder and nothing else, a top page only
//! Perihelion loads, no message handler in the page's world, and word of a link the user
//! clicked that the page cannot send. Apart from the rest of the app, so that
//! `tests/html_page_script.rs` runs this code in a real web view.

use std::cell::OnceCell;

use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    ClassType as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
};
use objc2_foundation::NSString;
use objc2_web_kit::{
    WKContentWorld, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationType, WKScriptMessage, WKScriptMessageHandler, WKUserContentController,
    WKUserScript, WKUserScriptInjectionTime, WKWebView,
};
use perihelion_engine::{PAGE_SCHEME, PageEvent, PageFolder, page_event};
use wry::{WebViewBuilderExtDarwin as _, WebViewExtMacOS as _};

/// Runs before the page, in every frame: WebRTC reaches the network without
/// the proxy or the content rules.
const NO_RAW_SOCKETS: &str = "delete window.RTCPeerConnection; \
    delete window.webkitRTCPeerConnection; delete window.RTCDataChannel; \
    delete window.WebTransport;";

const HANDLER: &str = "perihelionLink";
/// Tells the app a web link the user clicked; it asks first. Runs in the client world, so
/// the page can neither call the handler nor replace what this reads, and its own clicks
/// are not trusted.
const LINKS: &str = r#"window.addEventListener("click", (event) => {
  if (!event.isTrusted) return;
  const link = event.composedPath().find((node) => node.localName === "a" && node.hasAttribute("href"));
  if (!link) return;
  let url;
  try { url = new URL(link.getAttribute("href"), document.baseURI); } catch (_) { return; }
  if (url.protocol !== "http:" && url.protocol !== "https:") return;
  event.preventDefault();
  window.webkit.messageHandlers.perihelionLink.postMessage(JSON.stringify({ kind: "link", url: url.href }));
}, true);"#;

/// What every closed page starts from: nothing kept, no focus taken, no WebRTC, no
/// permission, no download, and no message handler. `gone` hears that WebKit ended its
/// process.
pub(crate) fn closed(gone: impl Fn() + 'static) -> wry::WebViewBuilder<'static> {
    wry::WebViewBuilder::new()
        .with_incognito(true)
        .with_focused(false)
        .with_initialization_script_for_main_only(NO_RAW_SOCKETS, false)
        .with_permission_handler(|_| wry::PermissionResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_on_web_content_process_terminate_handler(gone)
}

/// [`closed`] for the page `folder` serves; [`guard`] it before loading anything.
pub(crate) fn builder(
    folder: PageFolder,
    gone: impl Fn() + 'static,
) -> wry::WebViewBuilder<'static> {
    // One reader, so a page that asks for thousands of files starts no more.
    let (asked, asks) = std::sync::mpsc::channel::<(String, wry::RequestAsyncResponder)>();
    std::thread::spawn(move || {
        for (path, answer) in asks {
            answer.respond(file_response(&folder, &path));
        }
    });
    closed(gone)
        .with_asynchronous_custom_protocol(PAGE_SCHEME.to_owned(), move |_, request, answer| {
            let _ = asked.send((request.uri().path().to_owned(), answer));
        })
        // What frames inside the page may go to; `guard` says what the top one may.
        .with_navigation_handler(|url| is_own_address(&url) || is_file_address(&url))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
}

/// Only what the page itself holds.
pub(crate) fn is_own_address(url: &str) -> bool {
    ["about:", "data:", "blob:"]
        .iter()
        .any(|own| url.starts_with(own))
}

pub(crate) fn is_file_address(url: &str) -> bool {
    url.strip_prefix(PAGE_SCHEME)
        .is_some_and(|rest| rest.starts_with("://folder.page/"))
}

pub(crate) fn file_response(folder: &PageFolder, path: &str) -> wry::http::Response<Vec<u8>> {
    let respond = wry::http::Response::builder()
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        // The page has no origin, so its own fonts and modules need this.
        .header("Access-Control-Allow-Origin", "*");
    let response = match folder.file(path) {
        Some(file) => {
            let respond = respond.header("Content-Type", file.mime);
            match file.policy {
                Some(policy) => respond.header("Content-Security-Policy", policy),
                None => respond,
            }
            .body(file.body)
        }
        None => respond.status(404).body(Vec::new()),
    };
    response.unwrap_or_default()
}

pub(crate) struct TopIvars {
    /// wry's delegate, which still answers everything else.
    wry: Retained<ProtocolObject<dyn WKNavigationDelegate>>,
    /// The page's address, once Perihelion's load of it went through.
    page: OnceCell<String>,
    clicked: Box<dyn Fn(String)>,
}

/// Whether the top frame may go to `url`. The first load is Perihelion's: nothing of the
/// page runs before it. After it, only a jump within the page; a file that changed on
/// disk gets a web view of its own.
fn top_may_load(page: &OnceCell<String>, url: &str, kind: WKNavigationType) -> bool {
    match page.get() {
        None => is_file_address(url) && page.set(url.to_owned()).is_ok(),
        Some(page) => {
            // These load the document again, also at an address with a fragment.
            ![
                WKNavigationType::Reload,
                WKNavigationType::FormSubmitted,
                WKNavigationType::FormResubmitted,
            ]
            .contains(&kind)
                && url
                    .strip_prefix(page.as_str())
                    .is_some_and(|rest| rest.starts_with('#'))
        }
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TopIvars]
    pub(crate) struct TopGuard;

    unsafe impl NSObjectProtocol for TopGuard {}

    impl TopGuard {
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

    unsafe impl WKNavigationDelegate for TopGuard {
        // wry's handler hears only the address, not which frame asks.
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn policy(
            &self,
            webview: &WKWebView,
            action: &WKNavigationAction,
            handler: &Block<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: questions about the action WebKit just gave, on the main thread.
            let (top, url, kind) = unsafe {
                (
                    action.targetFrame().is_some_and(|frame| frame.isMainFrame()),
                    action.request().URL().and_then(|url| url.absoluteString()),
                    action.navigationType(),
                )
            };
            let url = url.map(|url| url.to_string()).unwrap_or_default();
            if top && !top_may_load(&self.ivars().page, &url, kind) {
                handler.call((WKNavigationActionPolicy::Cancel,));
                return;
            }
            // SAFETY: the same selector and arguments WebKit gave this method.
            unsafe {
                let _: () = msg_send![
                    &*self.ivars().wry,
                    webView: webview,
                    decidePolicyForNavigationAction: action,
                    decisionHandler: handler
                ];
            }
        }
    }

    unsafe impl WKScriptMessageHandler for TopGuard {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn received(&self, _: &WKUserContentController, message: &WKScriptMessage) {
            // SAFETY: on the main thread, where WebKit calls.
            let body = unsafe { message.body() };
            let told = body.downcast_ref::<NSString>().map(ToString::to_string);
            if let Some(PageEvent::Link(url)) = told.and_then(|told| page_event(&told)) {
                (self.ivars().clicked)(url);
            }
        }
    }
);

/// Holds the top page of `page` to Perihelion's own load and tells `clicked` the web
/// links the user clicks. Before the load; the guard has to live as long as the page,
/// which holds it weakly.
pub(crate) fn guard(
    page: &wry::WebView,
    clicked: impl Fn(String) + 'static,
) -> Option<Retained<TopGuard>> {
    let mtm = MainThreadMarker::new()?;
    let webview = page.webview();
    // SAFETY: WebKit calls on the main thread, where this runs.
    unsafe {
        let wry = webview.navigationDelegate()?;
        let guard = mtm.alloc::<TopGuard>().set_ivars(TopIvars {
            wry,
            page: OnceCell::new(),
            clicked: Box::new(clicked),
        });
        let guard: Retained<TopGuard> = msg_send![super(guard), init];
        webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*guard)));
        let world = WKContentWorld::defaultClientWorld(mtm);
        let content = page.manager();
        content.addScriptMessageHandler_contentWorld_name(
            ProtocolObject::from_ref(&*guard),
            &world,
            &NSString::from_str(HANDLER),
        );
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
            mtm.alloc::<WKUserScript>(),
            &NSString::from_str(LINKS),
            WKUserScriptInjectionTime::AtDocumentStart,
            false,
            &world,
        );
        content.addUserScript(&script);
        Some(guard)
    }
}
