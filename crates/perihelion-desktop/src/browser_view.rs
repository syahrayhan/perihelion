//! Browser pane: a web page beside the chat, by default the open worktree's
//! running app, so the result is visible while the agent works.
//!
//! On macOS the page is a native `WKWebView` (through Wry and
//! `gpui-webview`). Elsewhere the pane shows the address and opens it in the
//! default browser. The owner picks the address, tells the pane when it is on
//! screen with [`BrowserView::set_shown`], and handles [`BrowserEvent`]s.
//!
//! Addresses on this machine wait until a server listens there, so pressing
//! Run and opening the pane in any order ends on the app rather than on an
//! error page. Errors the page logs (`console.error`, uncaught exceptions and
//! rejections) are collected so they can be handed to the agent.

#[cfg(target_os = "macos")]
mod agent_native;
#[cfg(target_os = "macos")]
mod annotate;
pub(crate) mod asks;
mod audio;
mod automation;
#[cfg(target_os = "macos")]
pub(crate) use annotate::png;
pub(crate) use automation::Picture;
use profile::StoresGoing;
pub(crate) use profile::profile_cleared;
#[cfg(target_os = "macos")]
mod before_leave;
#[cfg(target_os = "macos")]
pub(crate) mod data_store;
#[cfg(target_os = "macos")]
mod departure;
pub(crate) mod element_context;
pub(crate) mod empty;
#[cfg(target_os = "macos")]
mod find;
pub(crate) mod keys;
#[cfg(target_os = "macos")]
mod mirror;
mod more;
#[cfg(target_os = "macos")]
mod native_js;
#[cfg(target_os = "macos")]
mod navigation;
mod profile;
#[cfg(target_os = "macos")]
mod record;
mod tab;
#[cfg(target_os = "macos")]
pub(crate) mod trust;
mod unreachable;
#[cfg(target_os = "macos")]
mod windows;
#[cfg(target_os = "macos")]
pub(crate) use record::finish_recordings_on_quit;
#[cfg(target_os = "macos")]
pub(crate) use video::Picture as Bitmap;
#[cfg(target_os = "macos")]
pub(crate) mod file_page;
pub(crate) mod size_fields;
#[cfg(target_os = "macos")]
mod video;
mod viewport;
#[cfg(target_os = "macos")]
pub(crate) mod visual_page;
#[cfg(target_os = "macos")]
mod visual_review;
#[cfg(target_os = "macos")]
use element_context::ElementPick;

use crate::motion::Button;
use std::cell::Cell;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs as _};
use std::rc::Rc;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    AppSettings, BrowserAppearance, BrowserViewport, PageFailure, address_or_search, local_endpoint,
};
#[cfg(target_os = "macos")]
use {
    perihelion_core::{ProjectId, ThreadId},
    std::path::PathBuf,
};

use crate::theme;

/// How long the pane waits for a local server before giving up.
const WAIT_LIMIT: Duration = Duration::from_secs(180);
/// Pause between attempts to reach a local server.
const WAIT_STEP: Duration = Duration::from_millis(500);
/// Page errors kept per page; older ones are dropped.
const MAX_ERRORS: usize = 50;
/// Characters kept of one page error.
const MAX_ERROR_LEN: usize = 2_000;

/// Reports page errors to the pane through Wry's IPC channel. Runs before the
/// page's own scripts in every main-frame document.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ERROR_HOOK: &str = r#"(() => {
  if (window.__perihelionErrors) return;
  window.__perihelionErrors = true;
  const send = (kind, text) => {
    try { window.ipc.postMessage(JSON.stringify({ kind, text: String(text) })); } catch (_) {}
  };
  const show = (value) => {
    if (value instanceof Error) return value.stack || String(value);
    if (value && typeof value === "object") {
      try { return JSON.stringify(value); } catch (_) { return String(value); }
    }
    return String(value);
  };
  const original = console.error;
  console.error = function (...args) {
    send("console", args.map(show).join(" "));
    return original.apply(this, args);
  };
  window.addEventListener("error", (event) => {
    if (event.error) send("error", show(event.error));
    else if (event.message) send("error", `${event.message} (${event.filename}:${event.lineno})`);
  });
  window.addEventListener("unhandledrejection", (event) => send("rejection", show(event.reason)));
})();"#;

/// Events a [`BrowserView`] emits for its owner.
#[derive(Clone, Debug)]
pub enum BrowserEvent {
    #[allow(dead_code)]
    Close,
    /// The user typed an address or followed a link to `url`.
    Navigated(String),
    /// Put this text in the composer, such as the page's errors.
    SendToChat(String),
    /// Why the page on show was not handed to the system, for the window to say.
    Refused(String),
    /// Something the pane could not do, for the window to say.
    #[cfg(target_os = "macos")]
    Failed(&'static str),
    /// Insert a reviewed structure-only description into this thread's draft.
    #[cfg(target_os = "macos")]
    InsertElementContext {
        thread: ThreadId,
        origin: String,
        text: String,
    },
    /// What the user marked on the page, and a picture of it, for the draft of the tab's chat.
    #[cfg(target_os = "macos")]
    Annotation {
        png: Vec<u8>,
        annotation: Box<perihelion_engine::PageAnnotation>,
        /// The user's own words.
        comment: String,
    },
    #[cfg(target_os = "macos")]
    RecordingStarted(async_channel::Receiver<Result<PathBuf, String>>),
    /// A recording ended by itself, and why.
    #[cfg(target_os = "macos")]
    RecordingEnded(&'static str),
    /// The user opened `url` themselves; kept for the empty tab.
    Visited(String),
    /// The page at `url` is called `title`.
    Titled { url: String, title: String },
    /// Ask whether to trust a certificate the system refused.
    #[cfg(target_os = "macos")]
    Certificate(Box<trust::CertificateAsk>),
    /// The page wants another app to open this address; ask the user.
    External(String),
    /// Remove `url` from the history.
    Forget(String),
    /// Go back to the worktree's own app.
    Home,
    /// The user's click asked for `url` in a tab of its own.
    NewTab { url: String, background: bool },
    /// The user took or released an agent's tab.
    ControlChanged,
    /// The page started or stopped playing sound, or was muted or unmuted.
    AudioChanged,
    /// Ask "Leave this page?"; the answer goes to [`BrowserView::answer_leave`].
    LeaveAsked,
    /// Ask a site's question; the answer goes to [`BrowserView::answer_site`].
    SiteAsked { serial: u64, question: String },
    /// The system refuses a device the user allowed a site.
    SystemBlocked(String),
}

/// What the pane is doing with its address.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// No address yet.
    Empty,
    /// The address is on this machine and nothing listens there yet.
    Waiting,
    /// Waited [`WAIT_LIMIT`] and still nothing listened.
    NotListening,
    /// The page is loaded (or, without an embedded view, ready to open).
    Showing,
}

/// Something the page reported from a Wry callback.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum PageMessage {
    /// With the address that now fills the page.
    Started(String),
    Finished(String),
    Error(String),
    Title(String),
    /// The page did not load.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Failed(PageFailure),
    /// The failed load was for a certificate the user may trust.
    #[cfg(target_os = "macos")]
    Certificate(Box<trust::CertificateAsk>),
    /// The page tried to go to an address another app opens.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    External(String),
    /// The load ended with nothing to show for it, as one that left for another app.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Stopped,
    /// The page asked for a new window; it opens in the pane instead.
    OpenHere(String),
    /// A new window or tab was asked for, with what WebKit knows of the asking.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Window {
        url: String,
        by_user: bool,
        /// Cmd or the middle button: behind the tab on show.
        aside: bool,
        /// The page gave a size, as a sign-in popup does.
        sized: bool,
    },
    /// A browser shortcut pressed while the page had the keyboard.
    Shortcut(keys::PageKey),
    /// What a find on page reported.
    #[cfg(target_os = "macos")]
    Found {
        request: u64,
        result: Option<String>,
    },
    /// The user clicked or typed into the page.
    Human,
    /// The page has unsaved changes and the user is leaving it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    LeaveAsked,
    /// The page stayed, without a question.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Stayed,
    /// A site wants the camera, the microphone or the location.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    SiteWanted,
    /// The page was refused the camera or microphone.
    MediaRefused(Vec<asks::Device>),
    /// A load for another site the page started is held in the view's questions.
    #[cfg(target_os = "macos")]
    Departing,
    /// Delivered only by the isolated native WebKit completion, never page IPC.
    #[cfg(target_os = "macos")]
    Annotation {
        token: String,
        reply: Option<String>,
    },
    #[cfg(target_os = "macos")]
    AnnotationCollected {
        token: String,
        reply: Option<String>,
    },
    #[cfg(target_os = "macos")]
    ElementPicked {
        request: u64,
        text: Option<String>,
    },
}

/// The native features can only operate within this thread's configured preview.
#[cfg(target_os = "macos")]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PreviewScope {
    pub(crate) project: ProjectId,
    pub(crate) thread: ThreadId,
    pub(crate) worktree: PathBuf,
    pub(crate) origin: String,
}

/// The browser pane.
pub struct BrowserView {
    address: gpui_kit::Entity<InputState>,
    /// The page shown or waited for.
    url: Option<String>,
    title: Option<String>,
    phase: Phase,
    loading: bool,
    /// Errors the current page reported, oldest first.
    errors: Vec<String>,
    suggestions: empty::Suggestions,
    /// The owner has the pane on screen and nothing covers it.
    shown: bool,
    /// Text for the address bar, applied at the next render (which has the window).
    pending_address: Option<String>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    messages: Sender<PageMessage>,
    /// What WebKit waits on the user for. Before `page`, which it must not outlive unanswered.
    asks: Rc<asks::Asks>,
    #[cfg(target_os = "macos")]
    page: Option<gpui_kit::Entity<gpui_webview::WebView>>,
    /// The address last handed to the page.
    #[cfg(target_os = "macos")]
    requested: Option<String>,
    /// Where the address bar sends text that is not an address.
    search_url: String,
    /// The color scheme pages are told to prefer.
    appearance: BrowserAppearance,
    /// The one last handed to the page.
    #[cfg(target_os = "macos")]
    applied_appearance: Option<BrowserAppearance>,
    /// Why the native page could not be created, if it failed.
    page_error: Option<SharedString>,
    /// Why the address on show did not load; the native page is hidden meanwhile.
    failure: Option<PageFailure>,
    /// How often a page's question (another app, a certificate) was answered no since the
    /// user last moved.
    declined: u8,
    /// It was told that macOS refuses a page the camera or microphone.
    told_blocked: bool,
    /// "Details" of the failure are open.
    failure_details: bool,
    /// Holds the delegate the page reports failures to, which it holds weakly.
    #[cfg(target_os = "macos")]
    navigation_guard: Option<objc2::rc::Retained<navigation::NavigationGuard>>,
    #[cfg(target_os = "macos")]
    window_guard: Option<objc2::rc::Retained<windows::WindowGuard>>,
    #[cfg(target_os = "macos")]
    preview_scope: Option<PreviewScope>,
    #[cfg(target_os = "macos")]
    visual_review: visual_review::Review,
    #[cfg(target_os = "macos")]
    capture_task: Task<()>,
    #[cfg(target_os = "macos")]
    element_pick: ElementPick,
    #[cfg(target_os = "macos")]
    element_request: u64,
    #[cfg(target_os = "macos")]
    annotating: Option<annotate::Annotating>,
    #[cfg(target_os = "macos")]
    annotation_task: Task<()>,
    #[cfg(target_os = "macos")]
    record_options: record::Options,
    #[cfg(target_os = "macos")]
    recording: Option<record::Recording>,
    /// The chat this pane is on screen for, as its owner last said.
    #[cfg(target_os = "macos")]
    on_screen_for: Option<ThreadId>,
    /// The pane's own focus, so its shortcuts work after a toolbar click.
    focus_handle: FocusHandle,
    #[cfg(target_os = "macos")]
    find: Option<find::Find>,
    /// The page asked for find on page; opened at the next render.
    pending_find: bool,
    /// Set for a tab an agent drives.
    agent: Option<automation::AgentState>,
    #[cfg(target_os = "macos")]
    panel_guard: Option<objc2::rc::Retained<agent_native::PanelGuard>>,
    /// The page floats over the chat.
    floating: bool,
    /// The move that waits for the page's or the user's answer.
    _departure: Task<()>,
    /// The page is shown in a window of its own too.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    mirrored: bool,
    /// Its secrets are hidden, so it may be pictured for that window.
    #[cfg(target_os = "macos")]
    mirror_dressed: Rc<Cell<bool>>,
    /// Focus the address bar at the next render.
    pending_focus_address: bool,
    /// Page zoom in percent, and the setting it started from.
    zoom: u16,
    default_zoom: u16,
    /// The page zoom last handed to the page.
    #[cfg(target_os = "macos")]
    applied_zoom: Option<f64>,
    /// The size pages are laid out at, and the setting it started from.
    viewport: BrowserViewport,
    resizing: Option<viewport::Drag>,
    default_viewport: BrowserViewport,
    /// What the page has room for, measured while painting.
    area: Rc<Cell<(f32, f32)>>,
    size_fields: size_fields::SizeFields,
    /// The device list is open.
    picking_device: bool,
    profiles: profile::Profiles,
    audio: audio::Audio,
    _wait: Task<()>,
    _listen: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BrowserEvent> for BrowserView {}

impl BrowserView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Search or enter URL"));
        let subscription = cx.subscribe_in(
            &address,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let typed = address_or_search(&input.read(cx).value(), &this.search_url);
                    if let Some(typed) = typed {
                        this.visit(typed, cx);
                    }
                }
            },
        );
        let cleared = cx.observe_global_in::<StoresGoing>(window, Self::stores_changed);
        let (messages, inbox) = async_channel::unbounded();
        let listen = cx.spawn(async move |this, cx| listen(this, inbox, cx).await);
        Self {
            address,
            url: None,
            title: None,
            phase: Phase::Empty,
            loading: false,
            errors: Vec::new(),
            suggestions: Default::default(),
            shown: false,
            pending_address: None,
            messages,
            asks: Rc::default(),
            #[cfg(target_os = "macos")]
            page: None,
            #[cfg(target_os = "macos")]
            requested: None,
            search_url: AppSettings::default().search_url_template().to_owned(),
            appearance: BrowserAppearance::System,
            #[cfg(target_os = "macos")]
            applied_appearance: None,
            page_error: None,
            failure: None,
            declined: 0,
            told_blocked: false,
            failure_details: false,
            #[cfg(target_os = "macos")]
            navigation_guard: None,
            #[cfg(target_os = "macos")]
            window_guard: None,
            #[cfg(target_os = "macos")]
            preview_scope: None,
            #[cfg(target_os = "macos")]
            visual_review: visual_review::Review::default(),
            #[cfg(target_os = "macos")]
            capture_task: Task::ready(()),
            #[cfg(target_os = "macos")]
            element_pick: ElementPick::Idle,
            #[cfg(target_os = "macos")]
            element_request: 0,
            #[cfg(target_os = "macos")]
            annotating: None,
            #[cfg(target_os = "macos")]
            annotation_task: Task::ready(()),
            #[cfg(target_os = "macos")]
            record_options: record::Options::default(),
            #[cfg(target_os = "macos")]
            recording: None,
            #[cfg(target_os = "macos")]
            on_screen_for: None,
            focus_handle: cx.focus_handle(),
            #[cfg(target_os = "macos")]
            find: None,
            pending_find: false,
            agent: None,
            #[cfg(target_os = "macos")]
            panel_guard: None,
            floating: false,
            _departure: Task::ready(()),
            mirrored: false,
            #[cfg(target_os = "macos")]
            mirror_dressed: Rc::default(),
            pending_focus_address: false,
            zoom: 100,
            default_zoom: 100,
            #[cfg(target_os = "macos")]
            applied_zoom: None,
            viewport: BrowserViewport::Fill,
            resizing: None,
            default_viewport: BrowserViewport::Fill,
            area: Rc::default(),
            size_fields: size_fields::SizeFields::new(window, cx, Self::set_viewport),
            picking_device: false,
            profiles: Default::default(),
            audio: Default::default(),
            _wait: Task::ready(()),
            _listen: listen,
            _subscriptions: vec![subscription, cleared],
        }
    }

    /// The page shown or waited for.
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    pub(crate) fn shows_page(&self) -> bool {
        self.phase == Phase::Showing
    }

    pub(crate) fn is_shown(&self) -> bool {
        self.shown
    }

    /// The user takes the page elsewhere: what a page was told no to, or told, may come again.
    fn user_moved(&mut self) {
        self.declined = 0;
        self.told_blocked = false;
    }

    /// Shows `url`. An address on this machine is loaded once a server
    /// listens there; until then the pane says it is waiting.
    pub fn navigate(&mut self, url: String, cx: &mut Context<Self>) {
        if self.url.as_deref() == Some(url.as_str())
            && self.phase != Phase::NotListening
            && self.failure.is_none()
        {
            return;
        }
        self.failure = None;
        self.title = None;
        self.user_moved();
        self.reset_element_pick(cx);
        self.pause_visual_review();
        self.pending_address = Some(url.clone());
        self.url = Some(url.clone());
        self.errors.clear();
        self.wait_or_show(url, cx);
        cx.notify();
    }

    /// Loads the current address again, waiting for its server if needed.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.url.clone() else { return };
        self.user_moved();
        self.reset_element_pick(cx);
        self.pause_visual_review();
        self.errors.clear();
        // A failed load left the page on the address before, so this one is asked for anew.
        let failed = self.failure.take().is_some();
        if failed {
            #[cfg(target_os = "macos")]
            {
                self.requested = None;
            }
        }
        if failed || self.phase != Phase::Showing {
            self.wait_or_show(url, cx);
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            self.asks.leaving();
            self.loading = page.read(cx).raw().reload().is_ok();
        }
        cx.notify();
    }

    /// Takes over the Browser settings. A zoom chosen in the pane stays until
    /// the default changes.
    pub fn apply_settings(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        self.follow_profiles(settings, cx);
        #[cfg(target_os = "macos")]
        self.follow_recording_settings(settings);
        if self.default_zoom != settings.browser_zoom {
            self.default_zoom = settings.browser_zoom;
            self.set_zoom(settings.browser_zoom, cx);
        }
        if self.default_viewport != settings.browser_viewport {
            self.default_viewport = settings.browser_viewport.clone();
            self.set_viewport(settings.browser_viewport.clone(), cx);
        }
        if self.search_url != settings.search_url_template() {
            self.search_url = settings.search_url_template().to_owned();
        }
        if self.appearance != settings.browser_appearance {
            self.appearance = settings.browser_appearance;
            cx.notify();
        }
    }

    fn set_zoom(&mut self, percent: u16, cx: &mut Context<Self>) {
        if self.zoom != percent {
            self.zoom = percent;
            cx.notify();
        }
    }

    /// Whether the owner has the pane on screen with nothing above it. The
    /// native page draws over GPUI, so it is hidden whenever this is false.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if !shown {
            // Not an annotation: a menu over the page hides it for a moment.
            #[cfg(target_os = "macos")]
            self.cancel_element_pick(cx);
            self.pause_visual_review();
        }
        self.sync_native(cx);
        cx.notify();
    }

    fn wait_or_show(&mut self, url: String, cx: &mut Context<Self>) {
        let Some(endpoint) = local_endpoint(&url) else {
            self._wait = Task::ready(());
            self.show_page(cx);
            return;
        };
        self.phase = Phase::Waiting;
        self.sync_native(cx);
        self._wait = cx.spawn(async move |this, cx| {
            let attempts = (WAIT_LIMIT.as_millis() / WAIT_STEP.as_millis()).max(1);
            for attempt in 0..attempts {
                let endpoint = endpoint.clone();
                let listening = cx
                    .background_spawn(async move { is_listening(&endpoint) })
                    .await;
                if listening {
                    let _ = this.update(cx, |this, cx| {
                        if this.url.as_deref() == Some(url.as_str()) {
                            this.show_page(cx);
                        }
                    });
                    return;
                }
                if attempt + 1 < attempts {
                    cx.background_executor().timer(WAIT_STEP).await;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.url.as_deref() == Some(url.as_str()) {
                    this.phase = Phase::NotListening;
                    cx.notify();
                }
            });
        });
    }

    fn show_page(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Showing;
        #[cfg(target_os = "macos")]
        {
            // The page is created or pointed at the address in `render`, which
            // has the window. A page already on this address is reloaded so a
            // server that just came up replaces the error it showed before.
            if self.requested == self.url
                && let Some(page) = &self.page
            {
                let _ = page.read(cx).raw().reload();
            }
            self.requested = None;
        }
        self.sync_native(cx);
        cx.notify();
    }

    /// Shows or hides the native page to match [`Self::shown`] and the phase.
    fn sync_native(&mut self, cx: &mut Context<Self>) {
        // An agent's page, and one with a window of its own, is moved off screen instead,
        // so it keeps drawing.
        if (self.agent.is_some() || self.mirrored) && !self.shown {
            return self.sync_hidden(cx);
        }
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            let visible = self.shown
                && self.phase == Phase::Showing
                && self.failure.is_none()
                && !self.visual_review.comparing;
            if page.read(cx).visible() != visible {
                page.update(cx, |page, _| {
                    if let Err(error) = page.set_visible(visible) {
                        log::warn!("browser pane visibility: {error}");
                    }
                });
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cx;
    }

    #[cfg(target_os = "macos")]
    fn address_on_show(&self, cx: &gpui_kit::App) -> Option<String> {
        navigation::address_on_show(self.page.as_ref()?.read(cx).raw())
    }

    /// The page is somewhere else now, wherever that came from: at `url`, unless WebKit says
    /// better.
    fn came_to(&mut self, url: String, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        let url = self.address_on_show(cx).unwrap_or(url);
        // The hidden page behind an address that is waited for moves by itself.
        if self.phase != Phase::Showing {
            return;
        }
        if url.is_empty()
            || url == "about:blank"
            || (self.url.as_deref())
                .is_some_and(|current| perihelion_engine::same_page(current, &url))
        {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            self.requested = Some(url.clone());
        }
        self.url = Some(url.clone());
        self.pending_address = Some(url.clone());
        cx.emit(BrowserEvent::Navigated(url));
    }

    fn on_message(&mut self, message: PageMessage, cx: &mut Context<Self>) {
        match message {
            PageMessage::Started(url) => {
                // At once, not when it has loaded: a page that never finishes must
                // not stand under the address of one that failed.
                self.came_to(url, cx);
                self.reset_element_pick(cx);
                self.pause_visual_review();
                #[cfg(target_os = "macos")]
                self.recording_page_left();
                self.loading = true;
                self.failure = None;
                self.errors.clear();
                self.sync_native(cx);
            }
            PageMessage::Failed(mut failure) => {
                self.asks.settled();
                self.loading = false;
                // WebKit did not say which address: the one asked for.
                if failure.url.is_empty() {
                    failure.url = self.url.clone().unwrap_or_default();
                }
                // A trailing slash apart is the same address: saying it moved would make the
                // owner load its own spelling again, and again.
                let moved = !self
                    .url
                    .as_deref()
                    .is_some_and(|url| perihelion_engine::same_page(url, &failure.url))
                    && !failure.url.is_empty();
                if moved {
                    self.url = Some(failure.url.clone());
                    self.pending_address = Some(failure.url.clone());
                    cx.emit(BrowserEvent::Navigated(failure.url.clone()));
                }
                #[cfg(target_os = "macos")]
                {
                    self.requested = self.url.clone();
                }
                self.failure = Some(failure);
                self.sync_native(cx);
            }
            PageMessage::Stopped => {
                self.asks.settled();
                self.loading = false;
            }
            #[cfg(target_os = "macos")]
            PageMessage::Certificate(ask) => {
                if self.declined < 2 && self.waits_for(&ask) {
                    cx.emit(BrowserEvent::Certificate(ask));
                }
            }
            PageMessage::Finished(url) => {
                self.loading = false;
                #[cfg(target_os = "macos")]
                self.find_in_page("start", cx);
                #[cfg(target_os = "macos")]
                self.dress_shown(cx);
                self.came_to(url, cx);
            }
            PageMessage::Title(title) => {
                self.title = (!title.is_empty()).then(|| title.clone());
                // The page's own address: a title can come before the load is reported.
                #[cfg(target_os = "macos")]
                let url = self.address_on_show(cx).or_else(|| self.url.clone());
                #[cfg(not(target_os = "macos"))]
                let url = self.url.clone();
                if let Some(url) = url {
                    cx.emit(BrowserEvent::Titled { url, title });
                }
            }
            PageMessage::Error(text) => {
                let text: String = text.chars().take(MAX_ERROR_LEN).collect();
                if self.errors.last() != Some(&text) {
                    self.errors.push(text);
                    if self.errors.len() > MAX_ERRORS {
                        self.errors.remove(0);
                    }
                }
            }
            #[cfg(target_os = "macos")]
            PageMessage::ElementPicked { request, text } => {
                let page = self.eligible_element_page(cx);
                self.element_pick.complete(request, page, text);
            }
            #[cfg(target_os = "macos")]
            PageMessage::Annotation { token, reply } => self.annotation_changed(&token, reply, cx),
            #[cfg(target_os = "macos")]
            PageMessage::AnnotationCollected { token, reply } => {
                self.annotation_collected(&token, reply, cx)
            }
            PageMessage::Shortcut(key) => {
                let has_keyboard = self.page_has_keyboard(cx);
                self.page_shortcut(key, has_keyboard, cx);
            }
            #[cfg(target_os = "macos")]
            PageMessage::Found { request, result } => self.found(request, result),
            PageMessage::OpenHere(url)
                if self.agent.is_some() && !perihelion_engine::page_url_allowed(&url) => {}
            PageMessage::OpenHere(url) if perihelion_engine::external_scheme(&url).is_some() => {
                self.ask_to_leave(url, cx);
            }
            // The page that asks is hidden: the pane waits for another address.
            PageMessage::OpenHere(_) if self.phase != Phase::Showing => {}
            PageMessage::OpenHere(url) => {
                // The address shows once its page is there: one that never answers must
                // not stand over what the page that asked still shows.
                #[cfg(target_os = "macos")]
                if self.page.is_some() {
                    self.loading = true;
                    self.depart(departure::Move::Load(url), false, cx);
                    return cx.notify();
                }
                // The page asked, not the user: a "no" still stands, and what was said.
                let said = (self.declined, self.told_blocked);
                self.navigate(url.clone(), cx);
                (self.declined, self.told_blocked) = said;
                cx.emit(BrowserEvent::Navigated(url));
            }
            // Only a click or key of the user's own makes a tab, and never from an agent's page.
            PageMessage::Window {
                url,
                by_user: true,
                aside,
                sized: false,
            } if self.agent.is_none() && self.phase == Phase::Showing && is_web(&url) => {
                cx.emit(BrowserEvent::NewTab {
                    url,
                    background: aside,
                });
            }
            PageMessage::Window { url, .. } => {
                return self.on_message(PageMessage::OpenHere(url), cx);
            }
            PageMessage::External(url) => self.ask_to_leave(url, cx),
            PageMessage::Human => self.human_input(),
            PageMessage::LeaveAsked => cx.emit(BrowserEvent::LeaveAsked),
            // While the user's move is checked, only the page's own can have been kept.
            PageMessage::Stayed if self.asks.is_checking() => {}
            PageMessage::Stayed => self.stayed_here(cx),
            PageMessage::SiteWanted => self.site_wanted(cx),
            PageMessage::MediaRefused(devices) => self.media_refused(devices, cx),
            #[cfg(target_os = "macos")]
            PageMessage::Departing => self.page_departs(cx),
        }
        cx.notify();
    }

    /// The page was not left: the address bar, the title and the loading line say so.
    fn stayed_here(&mut self, cx: &mut Context<Self>) {
        self.asks.checked();
        #[cfg(target_os = "macos")]
        let (url, title) = (self.address_on_show(cx), self.title_on_show(cx));
        #[cfg(not(target_os = "macos"))]
        let (url, title) = (None, None);
        self.stayed(url, title, cx);
    }

    fn stayed(&mut self, url: Option<String>, title: Option<String>, cx: &mut Context<Self>) {
        self.loading = false;
        if let Some(url) = url
            && self.phase == Phase::Showing
            && self.failure.is_none()
            && (self.url.as_deref()).is_some_and(|asked| !perihelion_engine::same_page(asked, &url))
        {
            #[cfg(target_os = "macos")]
            {
                self.requested = Some(url.clone());
            }
            self.url = Some(url.clone());
            self.pending_address = Some(url.clone());
            self.title = title;
            cx.emit(BrowserEvent::Navigated(url));
        }
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    fn title_on_show(&self, cx: &gpui_kit::App) -> Option<String> {
        use objc2::msg_send;
        use wry::WebViewExtMacOS as _;
        let webview = self.page.as_ref()?.read(cx).raw().webview();
        // SAFETY: on the main thread; a property of `WKWebView`, nil without a title.
        let title: Option<objc2::rc::Retained<objc2_foundation::NSString>> =
            unsafe { msg_send![&*webview, title] };
        title
            .map(|title| title.to_string())
            .filter(|title| !title.is_empty())
    }

    /// Passes on a page's wish to open another app. An agent's tab never may, and after two
    /// "no"s nothing is asked until the user moves, so a page cannot ask in a loop: loading
    /// itself again does not count.
    fn ask_to_leave(&mut self, url: String, cx: &mut Context<Self>) {
        if self.agent.is_none() && self.declined < 2 {
            cx.emit(BrowserEvent::External(url));
        }
    }

    pub(crate) fn told_no(&mut self) {
        self.declined = self.declined.saturating_add(1);
    }

    /// The page's errors as a message for the agent.
    fn errors_message(&self) -> String {
        let url = self.url.as_deref().unwrap_or("the page");
        let mut text = format!(
            "The page {url} logged {} error(s) in the browser pane:\n\n```\n",
            self.errors.len()
        );
        for error in &self.errors {
            text.push_str(error.trim_end());
            text.push('\n');
        }
        text.push_str("```\n");
        text
    }

    #[cfg(target_os = "macos")]
    fn ensure_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page.is_some() || self.page_error.is_some() || self.phase != Phase::Showing {
            return;
        }
        if self.store_going(cx) {
            return;
        }
        let messages = self.messages.clone();
        let loads = messages.clone();
        let windows = messages.clone();
        let asks = self.asks.clone();
        let builder = wry::WebViewBuilder::new()
            .with_devtools(true)
            .with_initialization_script(ERROR_HOOK)
            .with_initialization_script(keys::KEY_HOOK)
            .with_ipc_handler(move |request| {
                if let Some(key) = keys::page_key(request.body()) {
                    let _ = messages.try_send(PageMessage::Shortcut(key));
                } else if let Some(devices) = asks::refused_media(request.body()) {
                    let _ = messages.try_send(PageMessage::MediaRefused(devices));
                } else if let Some(text) = page_error(request.body()) {
                    let _ = messages.try_send(PageMessage::Error(text));
                }
            })
            .with_on_page_load_handler(move |event, url| {
                // Here and not with the message: the new page may ask before that is read.
                if matches!(event, wry::PageLoadEvent::Started) {
                    asks.started();
                }
                let message = match event {
                    wry::PageLoadEvent::Started => PageMessage::Started(url),
                    wry::PageLoadEvent::Finished => PageMessage::Finished(url),
                };
                let _ = loads.try_send(message);
            })
            .with_new_window_req_handler(move |url, _| {
                let _ = windows.try_send(PageMessage::OpenHere(url));
                wry::NewWindowResponse::Deny
            });
        let builder = data_store::in_profile(builder, self.profiles.current());
        // An agent's tab: the web only, and nothing that asks the user.
        let builder = if self.agent.is_some() {
            builder
                .with_navigation_handler(|url| perihelion_engine::page_url_allowed(&url))
                .with_permission_handler(|_| wry::PermissionResponse::Deny)
                .with_download_started_handler(|_, _| false)
                .with_focused(false)
        } else {
            let titles = self.messages.clone();
            let builder = builder.with_document_title_changed_handler(move |title| {
                let _ = titles.try_send(PageMessage::Title(title));
            });
            // Another app's address opens only after the user is asked.
            let leaves = self.messages.clone();
            let builder = builder.with_initialization_script(asks::MEDIA_HOOK);
            let builder = builder.with_navigation_handler(move |url| {
                let stays = perihelion_engine::external_scheme(&url).is_none();
                if !stays {
                    let _ = leaves.try_send(PageMessage::External(url));
                }
                stays
            });
            // Without a handler wry grants the microphone and camera to any
            // page; this makes WebKit ask.
            builder.with_permission_handler(|_| wry::PermissionResponse::Default)
        };
        match gpui_webview::WebView::build(builder, window, cx) {
            Ok(page) => {
                if let Some(agent) = &self.agent {
                    self.panel_guard =
                        agent_native::guard(page.raw(), agent.taken.clone(), self.messages.clone());
                    // Without it, a page could stop the app with a file panel.
                    if self.panel_guard.is_none() {
                        self.page_error = Some("The web view could not be guarded.".into());
                        return;
                    }
                }
                // An agent's tab never asks and answers no challenge itself. It shares the
                // profile's store, though, so WebKit reuses there what the user trusted, as in
                // T3 Code.
                let profile = self
                    .agent
                    .is_none()
                    .then(|| self.profiles.current().to_owned());
                if self.agent.is_none() {
                    self.window_guard =
                        windows::guard(page.raw(), self.messages.clone(), self.asks.clone());
                }
                self.navigation_guard = navigation::guard(
                    page.raw(),
                    self.messages.clone(),
                    profile,
                    self.asks.clone(),
                );
                let page = cx.new(|_| page);
                self.page = Some(page);
                self.requested = None;
                self.applied_appearance = None;
                self.applied_zoom = None;
                self.watch_audio(cx);
            }
            Err(error) => {
                log::warn!("creating the browser pane's web view: {error}");
                self.page_error = Some(format!("The web view could not start: {error}").into());
            }
        }
    }

    /// Points the page at the current address, zoom and color scheme.
    #[cfg(target_os = "macos")]
    fn sync_page(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        if self.phase == Phase::Showing && self.requested != self.url {
            if let Some(url) = self.url.clone() {
                self.loading = true;
                self.depart(departure::Move::Load(url), true, cx);
            }
            self.requested = self.url.clone();
        }
        let zoom = self.page_zoom();
        if self.applied_zoom != Some(zoom) {
            self.applied_zoom = Some(zoom);
            if let Err(error) = page.read(cx).set_zoom(zoom) {
                log::debug!("browser pane zoom: {error}");
            }
        }
        if self.applied_appearance != Some(self.appearance) {
            self.applied_appearance = Some(self.appearance);
            let theme = match self.appearance {
                BrowserAppearance::System => wry::Theme::Auto,
                BrowserAppearance::Light => wry::Theme::Light,
                BrowserAppearance::Dark => wry::Theme::Dark,
            };
            if let Err(error) = page.read(cx).set_theme(theme) {
                log::debug!("browser pane theme: {error}");
            }
        }
        self.sync_native(cx);
    }

    #[cfg(not(target_os = "macos"))]
    fn reset_element_pick(&mut self, _: &mut Context<Self>) {}

    #[cfg(not(target_os = "macos"))]
    fn pause_visual_review(&mut self) {}

    #[cfg(not(target_os = "macos"))]
    fn annotate_button(&self, _: &mut Context<Self>) -> Option<Button> {
        None
    }

    #[cfg(target_os = "macos")]
    fn toolbar_record_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        Some(self.record_button(cx))
    }

    #[cfg(not(target_os = "macos"))]
    fn toolbar_record_button(&self, _: &mut Context<Self>) -> Option<Button> {
        None
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_page = self.phase == Phase::Showing && self.url.is_some();
        let embedded = cfg!(target_os = "macos");
        h_flex()
            .h(theme::layout::subbar_h())
            .gap_2()
            .px_3()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("browser-back")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back")
                    .disabled(!(has_page && embedded))
                    .on_click(cx.listener(|this, _, _, cx| this.history(false, cx))),
            )
            .child(
                Button::new("browser-forward")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowRight)
                    .accessibility_label("Forward")
                    .disabled(!(has_page && embedded))
                    .on_click(cx.listener(|this, _, _, cx| this.history(true, cx))),
            )
            .child(
                Button::new("browser-reload")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .accessibility_label("Reload")
                    .disabled(self.url.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.address).px_3()),
            )
            .when(self.zoom != 100, |this| {
                this.child(
                    Button::new("browser-zoom-reset")
                        .ghost()
                        .xsmall()
                        .label(format!("{}%", self.zoom))
                        .accessibility_label("Reset zoom")
                        .on_click(cx.listener(|this, _, _, cx| this.set_zoom(100, cx))),
                )
            })
            .when(embedded, |this| this.child(self.profile_button(cx)))
            .when(embedded, |this| {
                let shown = self.viewport.size().is_some();
                this.child(
                    Button::new("browser-device-toggle")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Smartphone)
                        .toggled(shown)
                        .accessibility_label(if shown {
                            "Hide device toolbar"
                        } else {
                            "Show device toolbar"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_device_toolbar(cx))),
                )
                .child(
                    Button::new("browser-find")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Search)
                        .accessibility_label("Find in page")
                        .disabled(!has_page)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pending_find = true;
                            cx.notify();
                        })),
                )
                .children(self.annotate_button(cx))
            })
            .children(self.toolbar_record_button(cx))
            .when(embedded, |this| this.child(self.more_button(cx)))
            .child(
                Button::new("browser-home")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Play)
                    .accessibility_label("This worktree's app")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BrowserEvent::Home))),
            )
            .child(
                Button::new("browser-external")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .accessibility_label("Open in your browser")
                    .disabled(self.url.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_outside(cx);
                    })),
            )
            .into_any_element()
    }

    /// Hands the page on show to the default browser.
    fn open_outside(&mut self, cx: &mut Context<Self>) {
        let Some(url) = &self.url else { return };
        // A page file, as "Open in the preview browser" loads it, opens in a browser too.
        // A page may have led elsewhere, so no other kind of file does.
        let page = url::Url::parse(url).is_ok_and(|url| {
            let path = url.path().to_ascii_lowercase();
            url.scheme() == "file" && (path.ends_with(".html") || path.ends_with(".htm"))
        });
        if page {
            cx.open_url(url);
        } else if let Err(reason) = crate::links::open_url(url, cx) {
            cx.emit(BrowserEvent::Refused(reason));
        }
    }

    fn history(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.user_moved();
        self.reset_element_pick(cx);
        self.pause_visual_review();
        // A failed load is not in the page's history: "back" is the page still behind it.
        if !forward && self.leave_failure(cx) {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let to = match forward {
                true => departure::Move::Forward,
                false => departure::Move::Back,
            };
            self.depart(to, true, cx);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (forward, cx);
    }

    /// The error strip under the toolbar: how many errors the page logged and
    /// a button that hands them to the agent.
    fn render_errors(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.errors.is_empty() {
            return None;
        }
        let count = self.errors.len();
        let last = self
            .errors
            .last()
            .and_then(|error| error.lines().next())
            .unwrap_or_default()
            .to_owned();
        Some(
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().danger.opacity(0.08))
                .child(
                    Icon::new(IconName::CircleAlert)
                        .small()
                        .text_color(cx.theme().danger),
                )
                .child(div().flex_1().min_w_0().text_xs().truncate().child(format!(
                    "{count} page error{}: {last}",
                    if count == 1 { "" } else { "s" }
                )))
                .child(
                    Button::new("browser-send-errors")
                        .ghost()
                        .xsmall()
                        .icon(IconName::MessageSquare)
                        .label("Send to chat")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let text = this.errors_message();
                            cx.emit(BrowserEvent::SendToChat(text));
                        })),
                )
                .child(
                    Button::new("browser-clear-errors")
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label("Dismiss the errors")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.errors.clear();
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// What fills the pane when no page is on screen.
    fn render_placeholder(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(failure) = &self.failure
            && self.phase == Phase::Showing
        {
            return self.render_unreachable(failure, cx);
        }
        let muted = cx.theme().muted_foreground;
        let url = self.url.clone().unwrap_or_default();
        let (spinner, title, detail): (bool, String, String) = match &self.phase {
            Phase::Empty => (
                false,
                "No preview yet".into(),
                "Type a URL above, or run a dev script. Local servers this thread starts will \
                 show up here automatically."
                    .into(),
            ),
            Phase::Waiting => (
                true,
                format!("Waiting for {url}"),
                "The page opens as soon as the server answers. Press Run if it isn't started."
                    .into(),
            ),
            Phase::NotListening => (
                false,
                format!("Nothing answered at {url}"),
                "Start the server with Run, then press Reload.".into(),
            ),
            Phase::Showing => match &self.page_error {
                Some(error) => (
                    false,
                    "The page can't be shown here".into(),
                    error.to_string(),
                ),
                None => (
                    false,
                    url.clone(),
                    "The embedded browser is available on macOS. Here the page opens in your \
                     default browser."
                        .into(),
                ),
            },
        };
        let open_external = self.phase == Phase::Showing && self.url.is_some();
        let suggestions = (self.phase != Phase::Showing)
            .then(|| self.render_suggestions(cx))
            .flatten();
        v_flex()
            .id("browser-placeholder")
            .overflow_y_scroll()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .px_6()
            .py_8()
            .text_center()
            .child(if spinner {
                Spinner::new().into_any_element()
            } else {
                Icon::new(IconName::Globe)
                    .size(px(28.))
                    .text_color(muted)
                    .into_any_element()
            })
            .child(div().text_sm().font_semibold().child(title))
            .child(
                div()
                    .max_w(px(360.))
                    .text_xs()
                    .text_color(muted)
                    .child(detail),
            )
            .children(suggestions)
            .when(open_external, |this| {
                this.child(
                    Button::new("browser-open-default")
                        .small()
                        .icon(IconName::ExternalLink)
                        .label("Open in browser")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_outside(cx);
                        })),
                )
            })
            .into_any_element()
    }
}

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(text) = self.pending_address.take() {
            self.address
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
        if std::mem::take(&mut self.pending_find) {
            #[cfg(target_os = "macos")]
            self.open_find(window, cx);
        }
        if std::mem::take(&mut self.pending_focus_address) {
            self.focus_address(window, cx);
        }
        #[cfg(target_os = "macos")]
        {
            self.ensure_page(window, cx);
            self.sync_page(cx);
            let current = self.eligible_element_page(cx);
            if self.element_pick.stale(current.as_ref()) {
                self.cancel_element_pick(cx);
            }
            // The page left the address the session is on.
            if let Some(annotating) = &self.annotating
                && let Some(page) = &self.page
                && element_context::current_page(page.read(cx).raw())
                    .is_none_or(|current| current != annotating.page)
                && self.shown
            {
                self.end_annotation(cx);
            }
        }
        #[cfg(target_os = "macos")]
        let page = self.page.clone().filter(|_| {
            self.phase == Phase::Showing
                && self.page_error.is_none()
                && !self.visual_review.comparing
        });
        #[cfg(not(target_os = "macos"))]
        let page: Option<AnyElement> = None;
        // A floating page is the page alone.
        let full = !self.floating;
        let control = self.render_control(cx);
        let toolbar = full.then(|| self.render_toolbar(cx));
        let errors = self.render_errors(cx).filter(|_| full);
        #[cfg(target_os = "macos")]
        let element_picker = if self.visual_review.comparing {
            None
        } else {
            self.render_element_picker(cx)
        };
        let device_toolbar = self.render_device_toolbar(window, cx).filter(|_| full);
        let body = match page.filter(|_| self.failure.is_none()) {
            Some(page) => self.frame_page(page, cx),
            None => self.render_placeholder(cx),
        };
        #[cfg(target_os = "macos")]
        let body = self.render_visual_comparison(cx).unwrap_or(body);
        let pane = v_flex()
            .id("browser-pane")
            .size_full()
            .bg(cx.theme().background)
            .track_focus(&self.focus_handle)
            .key_context(keys::KEY_CONTEXT);
        let pane = self
            .pane_actions(pane, cx)
            .children(control)
            .children(toolbar)
            .children(errors)
            .children(device_toolbar)
            .children(self.render_profile_list(cx).filter(|_| full));
        #[cfg(target_os = "macos")]
        let pane = pane.children(self.render_find(cx));
        #[cfg(target_os = "macos")]
        let pane = pane
            .children(self.render_annotation(window, cx).filter(|_| full))
            .children(element_picker)
            .children(self.render_visual_review_controls(cx));
        pane.child(div().relative().flex_1().min_h_0().child(body).when(
            self.loading && self.phase == Phase::Showing,
            |this| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(cx.theme().primary),
                )
            },
        ))
    }
}

/// Feeds [`PageMessage`]s from Wry's callbacks into the view.
async fn listen(
    this: gpui_kit::WeakEntity<BrowserView>,
    inbox: Receiver<PageMessage>,
    cx: &mut gpui_kit::AsyncApp,
) {
    while let Ok(message) = inbox.recv().await {
        if this
            .update(cx, |this, cx| this.on_message(message, cx))
            .is_err()
        {
            break;
        }
    }
}

fn is_web(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// The site of `url`, to name the pane by.
pub(crate) fn host(url: &str) -> Option<SharedString> {
    let host = url.split_once("://")?.1.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then(|| host.to_owned().into())
}

/// The text of an error the page reported over IPC, if the message is one.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn page_error(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let kind = value.get("kind")?.as_str()?;
    let text = value.get("text")?.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    let prefix = match kind {
        "rejection" => "Unhandled rejection: ",
        "error" => "Uncaught: ",
        _ => "",
    };
    Some(format!("{prefix}{text}"))
}

/// Whether a server accepts connections at `endpoint`.
pub(crate) fn is_listening((host, port): &(String, u16)) -> bool {
    let addrs: Vec<SocketAddr> = match (host.as_str(), *port).to_socket_addrs() {
        Ok(addrs) => addrs.collect(),
        Err(_) => return false,
    };
    addrs
        .iter()
        .any(|addr| TcpStream::connect_timeout(addr, Duration::from_millis(300)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_errors_are_read_from_ipc_messages() {
        assert_eq!(
            page_error(r#"{"kind":"console","text":"boom"}"#).as_deref(),
            Some("boom")
        );
        assert_eq!(
            page_error(r#"{"kind":"rejection","text":"nope"}"#).as_deref(),
            Some("Unhandled rejection: nope")
        );
        assert_eq!(
            page_error(r#"{"kind":"error","text":"TypeError: x"}"#).as_deref(),
            Some("Uncaught: TypeError: x")
        );
        assert_eq!(page_error(r#"{"kind":"console","text":"  "}"#), None);
        assert_eq!(page_error("not json"), None);
    }

    #[gpui_kit::test]
    fn a_page_gets_a_tab_only_for_the_users_click(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AppContext as _, base::Root, size};
        use std::cell::RefCell;

        cx.update(gpui_kit::init);
        let mut owner = None;
        let _frame = cx.open_window(size(px(600.), px(400.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let asked: Rc<RefCell<Vec<(String, bool)>>> = Rc::default();
        let seen = asked.clone();
        let _events = cx.update(|app| {
            app.subscribe(&view, move |_, event: &BrowserEvent, _| {
                if let BrowserEvent::NewTab { url, background } = event {
                    seen.borrow_mut().push((url.clone(), *background));
                }
            })
        });
        let wish = |cx: &mut gpui_kit::TestAppContext, url: &str, by_user, aside, sized| {
            cx.update(|app| {
                view.update(app, |view, cx| {
                    view.navigate("https://a.invalid/".into(), cx);
                    let url = url.to_owned();
                    let wish = PageMessage::Window {
                        url,
                        by_user,
                        aside,
                        sized,
                    };
                    view.on_message(wish, cx);
                })
            });
            cx.run_until_parked();
            std::mem::take(&mut *asked.borrow_mut())
        };
        let b = "https://b.invalid/";
        assert_eq!(wish(cx, b, true, false, false), [(b.to_owned(), false)]);
        assert_eq!(wish(cx, b, true, true, false), [(b.to_owned(), true)]);
        // A script alone, a sign-in popup and addresses that are not the web's stay here.
        assert_eq!(wish(cx, b, false, true, false), []);
        assert_eq!(wish(cx, b, true, false, true), []);
        for url in ["file:///etc/hosts", "data:text/html,x", "about:blank"] {
            assert_eq!(wish(cx, url, true, false, false), [], "{url}");
        }
        cx.update(|app| view.update(app, |view, _| view.for_agent()));
        assert_eq!(wish(cx, b, true, false, false), []);
    }

    #[gpui_kit::test]
    fn staying_puts_the_address_and_the_loading_line_back(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AppContext as _, base::Root, size};

        cx.update(gpui_kit::init);
        let mut owner = None;
        let _frame = cx.open_window(size(px(600.), px(400.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.navigate("https://b.invalid/".into(), cx);
                view.loading = true;
                view.stayed(Some("https://a.invalid/".into()), Some("A".into()), cx);
                assert_eq!(view.url(), Some("https://a.invalid/"));
                assert_eq!(view.pending_address.as_deref(), Some("https://a.invalid/"));
                assert_eq!(view.title(), Some("A"));
                assert!(!view.loading);
                // A page behind one that is waited for moves nothing.
                view.phase = Phase::Waiting;
                view.stayed(Some("https://c.invalid/".into()), None, cx);
                assert_eq!(view.url(), Some("https://a.invalid/"));
            })
        });
    }

    #[test]
    fn a_closed_port_is_not_listening() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(is_listening(&("127.0.0.1".into(), port)));
        drop(listener);
        assert!(!is_listening(&("127.0.0.1".into(), port)));
    }
}
