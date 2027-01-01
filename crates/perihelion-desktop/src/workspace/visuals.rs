//! Pages an agent published with `html_render`, drawn above its reply.
//!
//! In the chat each is a still picture of a web view that lives only while it
//! is drawn, one at a time, so any number of them scroll, clip and sit under
//! menus like the other rows. The page itself runs full screen, and in place
//! while the user is at it (`inline`).

mod inline;

use super::*;
use gpui_kit::base::{FocusTrapElement as _, TestSupportExt as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{WindowExt as _, h_flex};
use gpui_kit::{ClipboardItem, FocusHandle, RenderImage, Task, canvas, img};
use perihelion_engine::{
    HTML_RENDER_MIN_HEIGHT, HtmlRender, MAX_SELECTION, MCP_APP_HEIGHT, McpApp, html_render_of,
    mcp_app_document, mcp_app_of, visual_document,
};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::Arc;
use std::time::Instant;

/// Pictures kept, about four bytes a pixel.
const PICTURE_BYTES: usize = 192 << 20;
/// Visuals waiting for their picture; the oldest ask is dropped first.
const WAITING: usize = 16;
/// How long a link must show before a click can open it.
pub(super) const UNREAD: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Visuals {
    drawn: HashMap<ItemId, Drawn>,
    /// Newest last.
    waiting: Vec<Want>,
    drawing: Option<(ItemId, Look, Task<()>)>,
    pub(super) previews: super::html_preview::Previews,
    pub(super) full: Option<Running>,
    inline: inline::Inline,
    /// When a page's doing last moved the transcript's rows.
    moved: Option<std::time::Instant>,
    clock: Cell<u64>,
}

/// What a picture was taken for; another width or theme needs another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Look {
    width: u32,
    theme: u64,
}

struct Want {
    item: ItemId,
    look: Look,
    css: String,
    dark: bool,
}

struct Drawn {
    picture: Result<Arc<RenderImage>, &'static str>,
    look: Look,
    height: f32,
    used: Cell<u64>,
}

impl Drawn {
    fn bytes(&self) -> usize {
        self.picture.as_ref().map_or(0, |picture| {
            let size = picture.size(0);
            size.width.0.max(0) as usize * size.height.0.max(0) as usize * 4
        })
    }
}

impl Visuals {
    /// The page of `item` that runs, full screen or in the chat.
    pub(super) fn running(&self, item: &ItemId) -> Option<&Running> {
        match &self.full {
            Some(full) if full.item == *item => Some(full),
            _ => self.inline.get(item).map(|live| &live.run),
        }
    }

    pub(super) fn running_mut(&mut self, item: &ItemId) -> Option<&mut Running> {
        match &mut self.full {
            Some(full) if full.item == *item => Some(full),
            _ => self.inline.get_mut(item).map(|live| &mut live.run),
        }
    }

    /// Asks for a picture; the last asked is drawn first.
    fn queue(&mut self, want: Want) {
        if self
            .drawing
            .as_ref()
            .is_some_and(|(item, look, _)| *item == want.item && *look == want.look)
        {
            return;
        }
        self.waiting.retain(|waiting| waiting.item != want.item);
        self.waiting.push(want);
        if self.waiting.len() > WAITING {
            self.waiting.remove(0);
        }
    }

    /// Takes out the pictures seen longest ago, never `keep`'s, until the rest
    /// fit in `budget` bytes.
    fn evict(&mut self, keep: &ItemId, budget: usize) -> Vec<Drawn> {
        let mut held: usize = self.drawn.values().map(Drawn::bytes).sum();
        let mut out = Vec::new();
        while held > budget {
            let Some(oldest) = self
                .drawn
                .iter()
                .filter(|(item, _)| *item != keep)
                .min_by_key(|(_, drawn)| drawn.used.get())
                .map(|(item, _)| item.clone())
            else {
                break;
            };
            if let Some(drawn) = self.drawn.remove(&oldest) {
                held -= drawn.bytes();
                out.push(drawn);
            }
        }
        out
    }
}

/// A page that runs: the one full screen, or one in its place in the chat.
pub(super) struct Running {
    chat: ThreadId,
    pub(super) item: ItemId,
    title: SharedString,
    /// `None` until the page is read, and once it is stopped.
    pub(super) page: Option<FullPage>,
    /// The requests of the page's app running now; closing ends them.
    pub(super) calls: HashMap<u64, Task<()>>,
    /// A request of the page's app, waiting for the user.
    pub(super) ask: Option<mcp_apps::AppAsk>,
    /// The text the page says is selected, for "Cite".
    selected: String,
    /// A link the page asked to open, waiting for the user, and since when.
    link: Option<(url::Url, Instant)>,
    stopped: Option<&'static str>,
    /// The overlay full screen; the visual's row in the chat.
    focus: FocusHandle,
    before: Option<FocusHandle>,
    _run: Task<()>,
}

impl Running {
    fn new(
        chat: ThreadId,
        item: ItemId,
        title: SharedString,
        focus: FocusHandle,
        before: Option<FocusHandle>,
        run: Task<()>,
    ) -> Self {
        Self {
            chat,
            item,
            title,
            page: None,
            calls: HashMap::new(),
            ask: None,
            selected: String::new(),
            link: None,
            stopped: None,
            focus,
            before,
            _run: run,
        }
    }

    /// The first link stays until it is answered, so the page cannot swap it
    /// while it is read.
    pub(super) fn asks_link(&self) -> bool {
        self.link.is_some()
    }

    /// Whether it now asks to open `link`.
    fn ask(&mut self, link: &str, now: Instant) -> bool {
        if self.link.is_some() {
            return false;
        }
        let parsed = url::Url::parse(link).ok();
        let Some(link) = parsed.filter(|link| link.host_str().is_some()) else {
            return false;
        };
        self.link = Some((link, now));
        self.moved(now);
        true
    }

    /// Its questions lie elsewhere now: a click on one has only just come to it.
    pub(super) fn moved(&mut self, now: Instant) {
        if let Some((_, asked)) = &mut self.link {
            *asked = now;
        }
        if let Some(ask) = &mut self.ask {
            ask.restart(now);
        }
    }
}

/// The address with its middle cut out when it is longer than `limit`. The
/// start, with the host, always stays.
fn middle_cut(link: &url::Url, limit: usize) -> String {
    // A parsed address is ASCII: any byte index is a character's.
    let text = link.as_str();
    if text.len() <= limit {
        return text.to_owned();
    }
    let host_end = link[..url::Position::BeforePath].len();
    let head = host_end.max(limit * 2 / 3).min(text.len());
    let tail = limit.saturating_sub(head).min(text.len() - head);
    format!("{}…{}", &text[..head], &text[text.len() - tail..])
}

#[cfg(target_os = "macos")]
pub(super) struct FullPage {
    pub(super) view: Entity<gpui_webview::WebView>,
    _held: crate::browser_view::visual_page::Hardened,
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code, reason = "never built: only macOS draws pages")]
pub(super) struct FullPage {
    pub(super) view: Entity<gpui_webview::WebView>,
}

/// The theme's variables, as T3 Code names them.
pub(super) fn root_css(dark: bool, cx: &App) -> String {
    let (theme, palette) = theme::of_mode(dark, cx);
    let dark = theme.is_dark();
    let mut css = format!(
        ":root{{color-scheme:{};",
        if dark { "dark" } else { "light" }
    );
    let colors = [
        ("background", theme.background),
        ("foreground", theme.foreground),
        ("muted", theme.muted),
        ("muted-foreground", theme.muted_foreground),
        ("card", palette.surface),
        ("card-foreground", theme.foreground),
        ("popover", theme.popover),
        ("popover-foreground", theme.popover_foreground),
        ("secondary", theme.secondary),
        ("secondary-foreground", theme.secondary_foreground),
        ("border", theme.border),
        ("input", theme.input),
        ("ring", theme.ring),
        ("primary", theme.primary),
        ("primary-foreground", theme.primary_foreground),
        ("accent", palette.accent),
        ("accent-foreground", theme.accent_foreground),
        ("accent-surface", palette.accent_surface),
        ("accent-surface-foreground", theme.foreground),
        ("destructive", theme.danger),
        ("destructive-foreground", theme.danger_foreground),
        (
            "destructive-surface",
            palette
                .error_surface
                .unwrap_or_else(|| theme.danger.opacity(0.13)),
        ),
        ("warning", palette.warning),
        ("warning-foreground", theme.foreground),
        ("warning-surface", palette.warning_surface),
        ("success", theme.success),
        ("success-foreground", theme.success_foreground),
        ("info", palette.info),
        ("info-foreground", theme.foreground),
        ("code-background", palette.inset),
        ("code-foreground", theme.foreground),
        ("chart-1", theme.chart_1),
        ("chart-2", theme.chart_2),
        ("chart-3", theme.chart_3),
        ("chart-4", theme.chart_4),
        ("chart-5", theme.chart_5),
        ("chart-6", palette.info),
    ];
    for (name, color) in colors {
        let color = gpui_kit::Rgba::from(color);
        let byte = |part: f32| (part.clamp(0., 1.) * 255.).round() as u8;
        css.push_str(&format!(
            "--{name}:#{:02x}{:02x}{:02x}{:02x};",
            byte(color.r),
            byte(color.g),
            byte(color.b),
            byte(color.a)
        ));
    }
    css.push_str(
        "--radius:0.625rem;\
         --font-sans:-apple-system,BlinkMacSystemFont,\"Segoe UI\",system-ui,sans-serif;\
         --font-mono:\"SF Mono\",\"SFMono-Regular\",Menlo,Consolas,monospace}",
    );
    css
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The page with the theme around it, read off the UI thread.
#[cfg(target_os = "macos")]
async fn document(
    engine: Engine,
    item: ItemId,
    css: String,
    app: bool,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Result<String, &'static str> {
    cx.background_spawn(async move {
        let page = engine.html_render_page(&item).ok().flatten()?;
        Some(if app {
            mcp_app_document(&page)
        } else {
            visual_document(&page, &css)
        })
    })
    .await
    .ok_or("The page of this visual is missing.")
}

#[cfg(target_os = "macos")]
pub(super) mod native {
    use super::*;
    use crate::browser_view::visual_page::{self, VisualMessage};
    use futures_lite::future::or;
    use gpui_webview::WebViewHandle;
    use perihelion_engine::McpAppStep;
    use perihelion_engine::{HTML_RENDER_MAX_HEIGHT, PageEvent};
    use std::rc::Rc;

    /// A page that has not loaded, or does not answer, for this long is stopped.
    pub(in crate::workspace) const LIMIT: Duration = Duration::from_secs(10);
    /// For the page to lay out again at its own height.
    pub(in crate::workspace) const SETTLE: Duration = Duration::from_millis(250);
    pub(in crate::workspace) const LATE: &str = "Stopped: the page did not finish in 10 seconds.";
    const SILENT: &str = "Stopped: the page did not answer for 10 seconds.";
    pub(in crate::workspace) const CRASHED: &str =
        "Stopped: the page's process ended. It may use too much memory.";
    pub(in crate::workspace) const FAILED: &str = "The visual could not be drawn.";
    /// An app that has said nothing for this long has drawn what it loaded.
    const QUIET: Duration = Duration::from_millis(800);

    /// Answers an app while its picture is taken: it may load its data, and
    /// nothing that needs the user's word is done. Its height, if it says one.
    async fn answer_app(
        engine: &Engine,
        item: &ItemId,
        app: &McpApp,
        message: String,
        dark: bool,
        page: &wry::WebView,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) -> Option<u32> {
        let messages = match mcp_apps::read(engine, item, app, message, dark, false, cx).await? {
            McpAppStep::Send(messages) => messages,
            McpAppStep::Ask(_, request) => vec![request.declined()],
            McpAppStep::Run(request) => {
                // Given up on time out, as the call is dropped.
                let call = engine.mcp_app_start(item, request);
                vec![timeout(LIMIT, call.done.recv(), cx).await?.ok()?.reply]
            }
            McpAppStep::Height(height) => return Some(height),
            McpAppStep::Nothing | McpAppStep::Close => return None,
        };
        for script in mcp_apps::scripts(&messages) {
            let _ = page.evaluate_script(&script);
        }
        None
    }

    fn owned(page: &Rc<wry::WebView>) -> &wry::WebView {
        page
    }

    pub(in crate::workspace) async fn timeout<T>(
        time: Duration,
        work: impl Future<Output = T>,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) -> Option<T> {
        let timer = cx.background_executor().timer(time);
        or(async { Some(work.await) }, async {
            timer.await;
            None
        })
        .await
    }

    pub(in crate::workspace) fn out_of_sight(width: u32, height: u32) -> wry::Rect {
        wry::Rect {
            position: wry::dpi::LogicalPosition::new(-20_000., 0.).into(),
            size: wry::dpi::LogicalSize::new(f64::from(width), f64::from(height)).into(),
        }
    }

    /// A hardened web view out of sight that loads `document`; dropping what it
    /// returns ends the page.
    pub(in crate::workspace) fn load(
        document: String,
        width: u32,
        dark: bool,
        messages: async_channel::Sender<VisualMessage>,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) -> Result<(Rc<wry::WebView>, visual_page::Hardened), &'static str> {
        cx.update(|window, _| {
            let page = visual_page::builder(messages)
                .with_bounds(out_of_sight(width, 600))
                .build_as_child(&*window)
                .map_err(|error| {
                    log::warn!("building a visual's web view: {error}");
                    FAILED
                })?;
            let page = Rc::new(page);
            let held = visual_page::harden(page.clone(), owned, dark, move |page| {
                page.load_html(&document)
            })?;
            Ok::<_, &'static str>((page, held))
        })
        .map_err(|_| FAILED)?
    }

    /// Loads the page out of sight, at the chat's width, and takes its picture.
    pub(super) async fn picture(
        engine: Engine,
        item: ItemId,
        css: String,
        dark: bool,
        width: u32,
        app: Option<McpApp>,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) -> Result<(Arc<RenderImage>, f32), &'static str> {
        let document = document(engine.clone(), item.clone(), css, app.is_some(), cx).await?;
        let (messages, heard) = async_channel::bounded(64);
        let (page, _held) = load(document, width, dark, messages, cx)?;
        let started = std::time::Instant::now();
        let (mut ready, mut said) = (None, None);
        loop {
            let waiting = if ready.is_some() { QUIET } else { LIMIT };
            match timeout(waiting, heard.recv(), cx).await {
                Some(Ok(VisualMessage::Page(PageEvent::Ready(height)))) => ready = Some(height),
                Some(Ok(VisualMessage::Page(PageEvent::App(message)))) => {
                    if let Some(app) = &app {
                        let height =
                            answer_app(&engine, &item, app, message, dark, &page, cx).await;
                        said = height.or(said);
                    }
                }
                Some(Ok(VisualMessage::Crashed) | Err(_)) => return Err(CRASHED),
                Some(Ok(_)) => {}
                None => break,
            }
            // A page is drawn once ready; an app, once it is quiet too.
            if ready.is_some() && app.is_none() || started.elapsed() >= LIMIT {
                break;
            }
        }
        let height = said
            .or(ready)
            .ok_or(LATE)?
            .clamp(HTML_RENDER_MIN_HEIGHT, HTML_RENDER_MAX_HEIGHT);
        let _ = page.set_bounds(out_of_sight(width, height));
        cx.background_executor().timer(SETTLE).await;
        let shot = visual_page::snapshot(&page, f64::from(width));
        Ok((taken(shot, cx).await?, height as f32))
    }

    /// The picture of a page that ran in the chat, taken out of sight so that
    /// it may be scrolled or covered by now.
    pub(super) async fn last_picture(
        page: FullPage,
        width: u32,
        height: f32,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) -> Result<Arc<RenderImage>, &'static str> {
        let shot = cx
            .update(|_, cx| {
                page.view.update(cx, |view, _| {
                    view.unclip();
                    let zoom = f64::from(crate::zoom::factor());
                    let (wide, high) = (f64::from(width) * zoom, f64::from(height) * zoom);
                    let _ = view.set_bounds(out_of_sight(wide as u32, high as u32));
                    view.show();
                });
            })
            .map(|()| page)
            .map_err(|_| FAILED)?;
        cx.background_executor().timer(SETTLE).await;
        let taken_of = cx
            .update(|_, cx| visual_page::snapshot(shot.view.read(cx).raw(), f64::from(width)))
            .map_err(|_| FAILED)?;
        taken(taken_of, cx).await
    }

    async fn taken(
        shot: async_channel::Receiver<Option<crate::browser_view::Picture>>,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) -> Result<Arc<RenderImage>, &'static str> {
        let shot = timeout(LIMIT, shot.recv(), cx)
            .await
            .ok_or(LATE)?
            .ok()
            .flatten()
            .ok_or(FAILED)?;
        cx.background_spawn(async move {
            // All of it, or only the unsendable field inside would move.
            let shot = shot;
            let tiff = shot.0.TIFFRepresentation()?.to_vec();
            let mut pixels = image::load_from_memory_with_format(&tiff, image::ImageFormat::Tiff)
                .ok()?
                .into_rgba8();
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2); // GPUI RenderImage uses BGRA.
            }
            Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
        })
        .await
        .ok_or(FAILED)
    }

    /// Runs the page until its task is dropped: full screen, or in the chat
    /// at the size of its picture, `in_place`.
    #[allow(clippy::too_many_arguments, reason = "one spawned task's inputs")]
    pub(super) async fn run(
        workspace: gpui_kit::WeakEntity<Workspace>,
        engine: Engine,
        item: ItemId,
        css: String,
        dark: bool,
        app: Option<McpApp>,
        in_place: Option<(u32, f32)>,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) {
        let stop = |why: &'static str, cx: &mut gpui_kit::AsyncWindowContext| {
            let _ = workspace.update_in(cx, |this, window, cx| {
                this.stop_visual(&item, why, window, cx)
            });
        };
        let document = match document(engine.clone(), item.clone(), css, app.is_some(), cx).await {
            Ok(document) => document,
            Err(why) => return stop(why, cx),
        };
        let (messages, heard) = async_channel::bounded(64);
        let shown = workspace.update_in(cx, |this, window, cx| {
            let view = gpui_webview::WebView::build(visual_page::builder(messages), window, cx)
                .map_err(|error| {
                    log::warn!("building a visual's web view: {error}");
                    FAILED
                })?;
            let held = visual_page::harden(view.handle(), WebViewHandle::raw, dark, move |page| {
                page.load_html(&document)
            })?;
            // In the chat it loads out of sight, its picture still showing.
            if let Some((width, height)) = in_place {
                let zoom = crate::zoom::factor();
                let (width, height) = (width as f32 * zoom, height * zoom);
                let _ = view.set_bounds(out_of_sight(width as u32, height as u32));
                let _ = view.set_zoom(f64::from(zoom));
            }
            let view = cx.new(|_| view);
            if let Some(run) = this.visuals.running_mut(&item) {
                run.page = Some(FullPage { view, _held: held });
                cx.notify();
            }
            Ok::<_, &'static str>(())
        });
        match shown {
            Ok(Ok(())) => {}
            Ok(Err(why)) => return stop(why, cx),
            Err(_) => return,
        }
        let started = std::time::Instant::now();
        let mut heard_at = started;
        let (mut ready, mut hidden) = (false, in_place.is_some());
        loop {
            // A page is shown once ready; an app, once it is quiet too.
            let settling = hidden && ready;
            if settling && (app.is_none() || started.elapsed() >= LIMIT) {
                hidden = false;
                let _ = workspace.update(cx, |this, cx| this.show_visual(&item, cx));
                continue;
            }
            let tick = Duration::from_secs(2);
            match timeout(if settling { QUIET } else { tick }, heard.recv(), cx).await {
                Some(Ok(VisualMessage::Page(event))) => {
                    heard_at = std::time::Instant::now();
                    match event {
                        PageEvent::Ready(_) => ready = true,
                        PageEvent::Selection(selected) => {
                            let _ = workspace.update(cx, |this, cx| {
                                if let Some(run) = this.visuals.running_mut(&item) {
                                    run.selected = selected;
                                    cx.notify();
                                }
                            });
                        }
                        PageEvent::Link(link) => {
                            let _ = workspace
                                .update(cx, |this, cx| this.ask_for_link(&item, &link, cx));
                        }
                        PageEvent::Escape => {
                            let _ = workspace.update_in(cx, |this, window, cx| match in_place {
                                Some(_) => this.page_escape(&item, window, cx),
                                None => this.close_full_visual(window, cx),
                            });
                            if in_place.is_none() {
                                return;
                            }
                        }
                        PageEvent::Wheel(free) => {
                            if in_place.is_some() {
                                let _ = workspace
                                    .update(cx, |this, cx| this.wheel_visual(&item, free, cx));
                            }
                        }
                        PageEvent::App(message) => {
                            let Some(app) = &app else { continue };
                            let full = in_place.is_none();
                            // One at a time, so they stay in order.
                            let step =
                                mcp_apps::read(&engine, &item, app, message, dark, full, cx).await;
                            if let Some(step) = step {
                                let _ = workspace.update_in(cx, |this, window, cx| {
                                    this.apply_app_step(&item, step, window, cx)
                                });
                            }
                        }
                        PageEvent::Size(_) | PageEvent::Console { .. } => {}
                    }
                }
                Some(Ok(VisualMessage::Crashed) | Err(_)) => return stop(CRASHED, cx),
                None if settling => {
                    hidden = false;
                    let _ = workspace.update(cx, |this, cx| this.show_visual(&item, cx));
                }
                None => {
                    if hidden && started.elapsed() >= LIMIT {
                        return stop(LATE, cx);
                    }
                    let Ok(Some(answer)) = workspace.update(cx, |this, cx| {
                        let page = this.visuals.running(&item)?.page.as_ref()?;
                        Some(visual_page::ping(page.view.read(cx).raw()))
                    }) else {
                        return;
                    };
                    if timeout(tick, answer.recv(), cx).await.is_some() {
                        heard_at = std::time::Instant::now();
                    } else if heard_at.elapsed() >= LIMIT {
                        return stop(SILENT, cx);
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    use super::*;

    const ONLY_MACOS: &str = "Visuals are drawn on macOS only for now.";

    pub(super) async fn picture(
        _: Engine,
        _: ItemId,
        _: String,
        _: bool,
        _: u32,
        _: Option<McpApp>,
        _: &mut gpui_kit::AsyncWindowContext,
    ) -> Result<(Arc<RenderImage>, f32), &'static str> {
        Err(ONLY_MACOS)
    }

    pub(super) async fn last_picture(
        _: FullPage,
        _: u32,
        _: f32,
        _: &mut gpui_kit::AsyncWindowContext,
    ) -> Result<Arc<RenderImage>, &'static str> {
        Err(ONLY_MACOS)
    }

    #[allow(clippy::too_many_arguments, reason = "as on macOS")]
    pub(super) async fn run(
        workspace: gpui_kit::WeakEntity<Workspace>,
        _: Engine,
        item: ItemId,
        _: String,
        _: bool,
        _: Option<McpApp>,
        _: Option<(u32, f32)>,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) {
        let _ = workspace.update_in(cx, |this, window, cx| {
            this.stop_visual(&item, ONLY_MACOS, window, cx)
        });
    }
}

impl Workspace {
    /// A published page in its reply's place: its picture, or its text while
    /// there is none.
    pub(super) fn render_visual(
        &self,
        open: &OpenThread,
        item: &Item,
        visual: HtmlRender,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let id = |prefix: &str| SharedString::from(format!("{prefix}-{}", item.id));
        let css = root_css(cx.theme().is_dark(), cx);
        let (theme_hash, dark) = (hash(&css), cx.theme().is_dark());
        let drawn = self.visuals.drawn.get(&item.id);
        if let Some(drawn) = drawn {
            drawn.used.set(self.visuals.clock.get() + 1);
            self.visuals.clock.set(drawn.used.get());
        }
        let height = drawn.map_or(visual.height as f32, |drawn| drawn.height);
        let body = match drawn.map(|drawn| (&drawn.picture, drawn.look.width)) {
            Some((Ok(picture), width)) => img(picture.clone())
                .flex_none()
                .w(px(width as f32))
                .h(px(height))
                .into_any_element(),
            Some((Err(why), _)) => v_flex()
                .id(id("visual-problem"))
                .size_full()
                .gap_1()
                .p_2()
                .overflow_hidden()
                .text_xs()
                .text_color(palette.text_secondary)
                .child(
                    h_flex().gap_2().child(SharedString::from(*why)).child(
                        Button::new(id("visual-retry"))
                            .outline()
                            .xsmall()
                            .label("Try again")
                            .on_click(cx.listener({
                                let item = item.id.clone();
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.retry_visual(&item, cx)
                                }
                            })),
                    ),
                )
                .child(SharedString::from(item.text.clone()))
                .into_any_element(),
            None => div()
                .p_2()
                .text_xs()
                .text_color(palette.text_secondary)
                .child(format!("Drawing {}…", visual.title))
                .into_any_element(),
        };
        let live = self.visuals.inline.get(&item.id);
        // Over its picture, which shows again whenever the page is hidden.
        let page_view = (live.filter(|live| live.shown))
            .and_then(|live| live.run.page.as_ref())
            .map(|page| page.view.clone());
        let body = match page_view {
            Some(view) => div()
                .size_full()
                .relative()
                .child(body)
                .child(div().absolute().top_0().left_0().size_full().child(view))
                .into_any_element(),
            None => body,
        };
        let seen = drawn.map(|drawn| drawn.look);
        let this = cx.weak_entity();
        let (watching, watched) = (this.clone(), item.id.clone());
        let wanted = item.id.clone();
        // Asks for a picture once the column's width is known.
        let measure = canvas(
            move |bounds, window, cx| {
                // On top of the picture: hovered only with nothing over the visual.
                let hitbox = window.insert_hitbox(bounds, gpui_kit::HitboxBehavior::Normal);
                if inline::PLACES {
                    inline::painted(&this, &wanted, hitbox.clone(), cx);
                }
                let width = f32::from(bounds.size.width).round().max(0.) as u32;
                let look = Look {
                    width,
                    theme: theme_hash,
                };
                if width == 0 || seen == Some(look) {
                    return hitbox;
                }
                let want = Want {
                    item: wanted,
                    look,
                    css,
                    dark,
                };
                window.defer(cx, move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.want_visual(want, window, cx));
                });
                hitbox
            },
            move |_, hitbox, window, _| {
                if inline::PLACES {
                    inline::watch_pointer(watching, watched, hitbox, window);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let group = id("visual");
        let action = |prefix: &str, icon: IconName, label: &'static str| {
            Button::new(id(prefix))
                .outline()
                .xsmall()
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
        };
        let (full, browser, copy) = (item.id.clone(), item.id.clone(), item.id.clone());
        let chat = open.thread.id.clone();
        let title = SharedString::from(visual.title.clone());
        // An app has no page of its own to copy or open elsewhere.
        let page = mcp_app_of(item).is_none();
        let actions = div()
            .absolute()
            .flex()
            .gap_1()
            // Where a page runs in place it would cover them: they stand beside.
            .map(|actions| match inline::PLACES {
                true => actions.flex_col().top_0().left_full().pl_0p5(),
                false => actions.top_1().right_1(),
            })
            .when(live.is_none(), |actions| {
                actions
                    .invisible()
                    .group_hover(group.clone(), |actions| actions.visible())
            })
            .child(
                action("visual-full", IconName::Maximize2, "Full screen").on_click(cx.listener({
                    let title = title.clone();
                    move |this, _, window, cx| {
                        cx.stop_propagation();
                        let (chat, item) = (chat.clone(), full.clone());
                        this.open_full_visual(chat, item, title.clone(), window, cx)
                    }
                })),
            )
            .when(page, |actions| {
                let title = title.clone();
                actions
                    .child(
                        action("visual-browser", IconName::ExternalLink, "Open in browser")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let title = title.clone();
                                this.open_visual_in_browser(browser.clone(), title, cx)
                            })),
                    )
                    .child(
                        action("visual-copy", IconName::Copy, "Copy").on_click(cx.listener(
                            move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.copy_visual(copy.clone(), cx)
                            },
                        )),
                    )
            });
        let chat = open.thread.id.clone();
        let focus = self.visuals.inline.handle(&item.id, cx);
        let ring = (self.visuals.inline.focused.as_ref() == Some(&item.id)).then(|| {
            div()
                .absolute()
                .top(px(-2.))
                .left(px(-2.))
                .right(px(-2.))
                .bottom(px(-2.))
                .border_2()
                .border_color(cx.theme().ring)
                .rounded(cx.theme().radius)
        });
        let body =
            div()
                .id(group.clone())
                .test_support()
                .relative()
                .w_full()
                .h(px(height))
                .overflow_hidden()
                .rounded(cx.theme().radius)
                .aria_label(title.clone())
                .cursor_pointer()
                .when(inline::PLACES, |visual| {
                    visual
                        .track_focus(&focus)
                        // Escape here leaves the visual; it does not stop the turn.
                        .on_action(cx.listener(|this, _: &StopTurn, window, cx| {
                            this.focus_content(window, cx)
                        }))
                        .on_key_down(cx.listener(
                            |this, event: &gpui_kit::KeyDownEvent, window, cx| {
                                if event.keystroke.key == "escape" {
                                    cx.stop_propagation();
                                    this.focus_content(window, cx);
                                }
                            },
                        ))
                })
                .on_click(cx.listener({
                    let (title, item) = (title.clone(), item.id.clone());
                    move |this, event: &gpui_kit::ClickEvent, window, cx| {
                        let pictured = (this.visuals.drawn.get(&item))
                            .is_some_and(|drawn| drawn.picture.is_ok());
                        if !inline::PLACES || !pictured {
                            let (chat, title) = (chat.clone(), title.clone());
                            this.open_full_visual(chat, item.clone(), title, window, cx)
                        } else if matches!(event, gpui_kit::ClickEvent::Keyboard(_)) {
                            this.enter_visual(item.clone(), window, cx)
                        } else {
                            this.run_visual(item.clone(), true, window, cx)
                        }
                    }
                }))
                .child(body)
                .child(measure);
        // What the running page asks stands above it, as full screen.
        let asks = live.map(|live| {
            let stopped = live.run.stopped.map(|why| {
                div()
                    .text_xs()
                    .text_color(palette.text_secondary)
                    .child(why)
            });
            v_flex()
                .children(self.render_link_prompt(&live.run, cx))
                .children(self.render_app_ask(&live.run, cx))
                .children(stopped)
        });
        v_flex()
            .w_full()
            .children(asks)
            .child(
                div()
                    .relative()
                    .w_full()
                    .group(group)
                    .child(body)
                    .children(ring)
                    .child(actions),
            )
            .into_any_element()
    }

    fn want_visual(&mut self, want: Want, window: &mut Window, cx: &mut Context<Self>) {
        self.visuals.queue(want);
        self.draw_next_visual(window, cx);
    }

    /// Drops the kept failure, so the row asks for a picture again.
    fn retry_visual(&mut self, item: &ItemId, cx: &mut Context<Self>) {
        self.visuals.drawn.remove(item);
        self.remeasure_visual(item);
        cx.notify();
    }

    pub(super) fn remeasure_visual(&mut self, item: &ItemId) {
        if let Some(open) = &mut self.open
            && let Some(ix) = open.items.iter().position(|other| other.id == *item)
        {
            open.transcript.changed(ix);
        }
    }

    fn draw_next_visual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visuals.drawing.is_some() {
            return;
        }
        // The last asked for is the one on screen.
        let Some(want) = self.visuals.waiting.pop() else {
            return;
        };
        let engine = self.engine.clone();
        let (item, look) = (want.item.clone(), want.look);
        let app = self.app_of(&item);
        let task = cx.spawn_in(window, async move |this, cx| {
            let picture = native::picture(
                engine,
                want.item.clone(),
                want.css,
                want.dark,
                look.width,
                app,
                cx,
            )
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.visual_drawn(want.item, look, picture, window, cx)
            });
        });
        self.visuals.drawing = Some((item, look, task));
    }

    fn visual_drawn(
        &mut self,
        item: ItemId,
        look: Look,
        picture: Result<(Arc<RenderImage>, f32), &'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.visuals.drawing = None;
        let index = self
            .open
            .as_ref()
            .and_then(|open| open.items.iter().position(|other| other.id == item));
        let shown = index.and_then(|ix| Some(&self.open.as_ref()?.items[ix]));
        let fallback = match shown.and_then(html_render_of) {
            Some(visual) => visual.height,
            None if shown.and_then(mcp_app_of).is_some() => MCP_APP_HEIGHT,
            None => HTML_RENDER_MIN_HEIGHT,
        };
        let (picture, height) = match picture {
            Ok((picture, height)) => (Ok(picture), height),
            Err(why) => (Err(why), fallback as f32),
        };
        // How high it is, the page chose.
        if (self.visuals.drawn.get(&item)).is_none_or(|before| before.height != height) {
            self.page_moved_rows(cx);
        }
        self.visuals.clock.set(self.visuals.clock.get() + 1);
        let drawn = Drawn {
            picture,
            look,
            height,
            used: self.visuals.clock.clone(),
        };
        let mut dropped: Vec<Drawn> = self
            .visuals
            .drawn
            .insert(item.clone(), drawn)
            .into_iter()
            .collect();
        dropped.extend(self.visuals.evict(&item, PICTURE_BYTES));
        for drawn in dropped {
            if let Ok(picture) = drawn.picture {
                cx.drop_image(picture, Some(window));
            }
        }
        self.remeasure_visual(&item);
        cx.notify();
        self.draw_next_visual(window, cx);
    }

    /// A running page asked to open a link.
    fn ask_for_link(&mut self, item: &ItemId, link: &str, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if (self.visuals.running_mut(item)).is_some_and(|run| run.ask(link, now)) {
            self.page_moved_rows(cx);
            self.remeasure_visual(item);
            cx.notify();
        }
    }

    /// Something a page did changed the height of its row, so what lies around
    /// it moved.
    pub(super) fn page_moved_rows(&mut self, cx: &App) {
        self.visuals.moved = Some(cx.background_executor().now());
    }

    /// Whether a page moved the rows too lately for a click on them to be meant.
    pub(super) fn rows_just_moved(&self, cx: &App) -> bool {
        let now = cx.background_executor().now();
        (self.visuals.moved).is_some_and(|moved| now - moved < UNREAD)
    }

    /// The page can't go on: says why in its place.
    fn stop_visual(
        &mut self,
        item: &ItemId,
        why: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let full = self
            .visuals
            .full
            .as_ref()
            .is_some_and(|full| full.item == *item);
        let Some(run) = self.visuals.running(item) else {
            return;
        };
        // The page had the keys: something of ours takes them, for Escape.
        let page = run.page.as_ref();
        if full && run.focus.contains_focused(window, cx) {
            run.focus.clone().focus(window, cx);
        } else if !full
            && page.is_some_and(|page| page.view.read(cx).focus_handle(cx).is_focused(window))
        {
            self.focus_content(window, cx);
        }
        if let Some(live) = self.visuals.inline.get_mut(item)
            && !full
        {
            live.shown = false;
        }
        if let Some(run) = self.visuals.running_mut(item) {
            run.page = None;
            run.stopped = Some(why);
        }
        if !full {
            self.page_moved_rows(cx);
        }
        self.remeasure_visual(item);
        cx.notify();
    }

    pub(super) fn open_full_visual(
        &mut self,
        chat: ThreadId,
        item: ItemId,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One page of a visual at a time.
        self.retire_visual(&item, window, cx);
        let (css, dark) = (root_css(cx.theme().is_dark(), cx), cx.theme().is_dark());
        let engine = self.engine.clone();
        let before = window.focused(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let app = self.app_of(&item);
        let run = cx.spawn_in(window, {
            let item = item.clone();
            async move |this, cx| native::run(this, engine, item, css, dark, app, None, cx).await
        });
        self.visuals.full = Some(Running::new(chat, item, title, focus, before, run));
        cx.notify();
    }

    /// The user closes full screen: the keys go back to where they were.
    pub(super) fn close_full_visual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let held = self
            .visuals
            .full
            .as_ref()
            .is_some_and(|full| full.focus.contains_focused(window, cx));
        if let Some(full) = self.take_full_visual(cx)
            && held
            && let Some(before) = full.before
        {
            before.focus(window, cx);
        }
    }

    /// Ends full screen and leaves the focus where it is.
    fn take_full_visual(&mut self, cx: &mut Context<Self>) -> Option<Running> {
        let full = self.visuals.full.take()?;
        if let Some(page) = &full.page {
            page.view.update(cx, |view, _| view.hide());
        }
        cx.notify();
        Some(full)
    }

    /// Full screen ends with anything that would have to show above the page.
    pub(super) fn settle_visuals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(full) = &self.visuals.full else {
            return;
        };
        let elsewhere = self.panel != Panel::Chat
            || self.palette.is_some()
            || window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
            || self.open.as_ref().is_none_or(|open| open.thread.id != full.chat)
            // Opened by a shortcut, these would be under the page.
            || self.recent.is_open()
            || self.model_menu_open
            || self.permission_menu_open
            // The keys must never go to something the page hides.
            || window.focused(cx).is_some() && !full.focus.contains_focused(window, cx);
        if elsewhere {
            self.take_full_visual(cx);
        }
    }

    /// Takes the full-screen page out of the way, or puts it back.
    pub(super) fn show_full_visual(&self, shown: bool, cx: &mut Context<Self>) {
        if let Some(page) = self
            .visuals
            .full
            .as_ref()
            .and_then(|full| full.page.as_ref())
        {
            page.view.update(cx, |view, _| {
                if view.visible() != shown {
                    if shown { view.show() } else { view.hide() }
                }
            });
        }
    }

    pub(super) fn render_full_visual(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let full = self.visuals.full.as_ref()?;
        // The frame grows with the window's zoom; the page's own content must follow.
        if let Some(page) = &full.page {
            let (view, zoom) = (page.view.read(cx), f64::from(crate::zoom::factor()));
            if view.zoom() != zoom
                && let Err(error) = view.set_zoom(zoom)
            {
                log::warn!("zooming a visual's web view: {error}");
            }
        }
        let palette = theme::palette(cx);
        let (item, title) = (full.item.clone(), full.title.clone());
        let page = self.app_of(&item).is_none();
        let header = h_flex()
            .gap_2()
            .px_3()
            .py_2()
            // Clear of the window's own buttons.
            .when(cfg!(target_os = "macos"), |header| header.pl(px(84.)))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(full.title.clone()),
            )
            .when(page && !full.selected.trim().is_empty(), |header| {
                header.children(self.visual_selection_actions(full, cx))
            })
            .when(page, |header| {
                header
                    .child(
                        Button::new("visual-full-browser")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ExternalLink)
                            .accessibility_label("Open in browser")
                            .tooltip("Open in browser")
                            .on_click(cx.listener({
                                let item = item.clone();
                                move |this, _, _, cx| {
                                    this.open_visual_in_browser(item.clone(), title.clone(), cx)
                                }
                            })),
                    )
                    .child(
                        Button::new("visual-full-copy")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Copy)
                            .accessibility_label("Copy")
                            .tooltip("Copy")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.copy_visual(item.clone(), cx)
                            })),
                    )
            })
            .child(
                Button::new("visual-full-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .accessibility_label("Exit full screen")
                    .tooltip("Exit full screen (Esc)")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.close_full_visual(window, cx)),
                    ),
            );
        let prompt = self.render_link_prompt(full, cx);
        let body = match (&full.page, full.stopped) {
            (Some(page), _) => div().size_full().child(page.view.clone()),
            (None, why) => div()
                .p_4()
                .text_sm()
                .text_color(palette.text_secondary)
                .child(why.unwrap_or("Loading…")),
        };
        Some(
            v_flex()
                .id("visual-fullscreen")
                .test_support()
                .on_key_down(
                    cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.close_full_visual(window, cx);
                        }
                    }),
                )
                .absolute()
                .inset_0()
                .occlude()
                .bg(cx.theme().background)
                .child(header)
                .children(prompt)
                .children(self.render_app_ask(full, cx))
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .justify_center()
                        .child(div().h_full().w_full().max_w(px(1176.)).child(body)),
                )
                .focus_trap("visual-trap", &full.focus)
                .into_any_element(),
        )
    }

    /// A link a running page asked to open, waiting for the user.
    fn render_link_prompt(&self, run: &Running, cx: &mut Context<Self>) -> Option<AnyElement> {
        let palette = theme::palette(cx);
        run.link
            .clone()
            .map(|(link, _)| {
                let address = SharedString::from(link.to_string());
                let item = run.item.clone();
                let answered = {
                    let item = item.clone();
                    move |this: &mut Self, cx: &mut Context<Self>| {
                        if let Some(run) = this.visuals.running_mut(&item) {
                            run.link = None;
                        }
                        // The page chose the height of what goes away.
                        this.page_moved_rows(cx);
                        this.remeasure_visual(&item);
                        cx.notify();
                    }
                };
                let cancelled = answered.clone();
                v_flex()
                    .id("visual-link")
                    .test_support()
                    .w_full()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(format!(
                                "Open link on {}?",
                                link.host_str().unwrap_or_default()
                            )))
                            .child(
                                Button::new("visual-link-open")
                                    .primary()
                                    .xsmall()
                                    .label("Open link")
                                    .on_click(cx.listener({
                                        let address = address.clone();
                                        let item = run.item.clone();
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            // Meant for the page, or for the link before.
                                            // The wait may have begun again since this was drawn.
                                            let asked = (this.visuals.running(&item))
                                                .and_then(|run| Some(run.link.as_ref()?.1));
                                            let now = cx.background_executor().now();
                                            if asked.is_none_or(|asked| now - asked < UNREAD) {
                                                return;
                                            }
                                            if let Err(why) = crate::links::open_url(&address, cx) {
                                                this.notice = Some(why.into());
                                            }
                                            answered(this, cx)
                                        }
                                    })),
                            )
                            .child(
                                Button::new("visual-link-cancel")
                                    .ghost()
                                    .xsmall()
                                    .label("Cancel")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        cancelled(this, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("visual-link-address")
                            .w_full()
                            .min_w_0()
                            .line_clamp(3)
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(middle_cut(&link, 240))
                            .tooltip(move |window, cx| {
                                Tooltip::new(address.clone()).build(window, cx)
                            }),
                    )
            })
            .map(IntoElement::into_any_element)
    }

    /// "Cite" and "Ask in side chat" for what is selected on the full screen
    /// page. Only a click here does anything with the page's text.
    fn visual_selection_actions(&self, full: &Running, cx: &mut Context<Self>) -> Vec<Button> {
        let too_long = full.selected.chars().count() > MAX_SELECTION;
        let action = |id: &'static str, icon: IconName, label: &'static str, aside: bool| {
            Button::new(id)
                .outline()
                .xsmall()
                .icon(icon)
                .label(label)
                .accessibility_label(label)
                .disabled(too_long)
                .when(too_long, |this| {
                    this.tooltip("The selection is too long to quote")
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.quote_visual_selection(aside, window, cx)
                }))
        };
        vec![
            action("visual-cite", IconName::MessageSquareQuote, "Cite", false),
            action(
                "visual-ask-side",
                IconName::MessagesSquare,
                "Ask in side chat",
                true,
            ),
        ]
    }

    fn quote_visual_selection(&mut self, aside: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(full) = &self.visuals.full else {
            return;
        };
        let (chat, item, selected) = (full.chat.clone(), full.item.clone(), full.selected.clone());
        self.close_full_visual(window, cx);
        if !aside {
            return self.cite(&item, &selected, window, cx);
        }
        self.ask_in_side_chat(&chat, &selected, window, cx);
    }

    /// Writes the page to a file of the user's own and hands it to the system.
    fn open_visual_in_browser(
        &mut self,
        item: ItemId,
        title: SharedString,
        cx: &mut Context<Self>,
    ) {
        let (engine, css) = (self.engine.clone(), root_css(cx.theme().is_dark(), cx));
        cx.spawn(async move |this, cx| {
            let file = cx
                .background_spawn(async move {
                    let page = engine
                        .html_render_page(&item)
                        .map_err(|error| error.to_string())?
                        .ok_or("the page is missing")?;
                    let copy =
                        perihelion_engine::browser_document(&title, &visual_document(&page, &css));
                    write_private(&item, &copy).map_err(|error| error.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| match file {
                Ok(file) => cx.open_with_system(&file),
                Err(error) => {
                    this.fail("Could not open the visual", error);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn copy_visual(&mut self, item: ItemId, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let page = cx
                .background_spawn(async move { engine.html_render_page(&item) })
                .await;
            let _ = this.update(cx, |this, cx| match page {
                Ok(Some(page)) => cx.write_to_clipboard(ClipboardItem::new_string(page)),
                Ok(None) => this.fail("Could not copy the visual", "the page is missing"),
                Err(error) => this.fail("Could not copy the visual", error),
            });
        })
        .detach();
    }
}

/// A file only this user reads, made anew so nothing already there is written
/// through.
fn write_private(item: &ItemId, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let folder = copies_folder();
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{item}.html"));
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path)?.write_all(text.as_bytes())?;
    Ok(path)
}

fn copies_folder() -> PathBuf {
    std::env::temp_dir().join("perihelion-visuals")
}

/// Removes the pages written for the browser. Links are not followed: neither a
/// linked folder nor anything in it that is not a plain `.html` file.
fn remove_copies(folder: &std::path::Path) {
    if !std::fs::symlink_metadata(folder).is_ok_and(|folder| folder.is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_file())
            && path
                .extension()
                .is_some_and(|extension| extension == "html")
            && let Err(error) = std::fs::remove_file(&path)
        {
            log::warn!("removing a visual's browser copy: {error}");
        }
    }
}

/// Keeps a browser copy no longer than the run of Perihelion that wrote it, so a
/// deleted chat leaves none behind.
pub fn remove_visual_copies(cx: &mut App) {
    remove_copies(&copies_folder());
    cx.on_app_quit(|_| {
        remove_copies(&copies_folder());
        std::future::ready(())
    })
    .detach();
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    /// A picture of `side` by `side` pixels, last seen at `used`.
    pub(super) fn drawn(side: u32, used: u64) -> Drawn {
        let pixels = image::RgbaImage::new(side, side);
        Drawn {
            picture: Ok(Arc::new(RenderImage::new([image::Frame::new(pixels)]))),
            look: Look {
                width: side,
                theme: 0,
            },
            height: side as f32,
            used: Cell::new(used),
        }
    }

    fn want(item: &ItemId, width: u32) -> Want {
        Want {
            item: item.clone(),
            look: Look { width, theme: 0 },
            css: String::new(),
            dark: false,
        }
    }

    #[test]
    fn the_pictures_seen_longest_ago_go_first() {
        let mut visuals = Visuals::default();
        let [old, new, kept] = std::array::from_fn(|_| ItemId::generate());
        // 400 bytes each.
        visuals.drawn.insert(old.clone(), drawn(10, 2));
        visuals.drawn.insert(new.clone(), drawn(10, 3));
        visuals.drawn.insert(kept.clone(), drawn(10, 1));
        assert!(visuals.evict(&kept, 1200).is_empty());
        assert_eq!(visuals.evict(&kept, 800).len(), 1);
        assert!(!visuals.drawn.contains_key(&old));
        assert_eq!(visuals.evict(&kept, 0).len(), 1);
        assert!(visuals.drawn.contains_key(&kept));
    }

    #[test]
    fn only_the_last_asked_pictures_wait() {
        let mut visuals = Visuals::default();
        let items: Vec<ItemId> = (0..=WAITING).map(|_| ItemId::generate()).collect();
        for item in &items {
            visuals.queue(want(item, 400));
        }
        assert_eq!(visuals.waiting.len(), WAITING);
        assert!(!visuals.waiting.iter().any(|want| want.item == items[0]));
        // Asked again, it waits once, and is the next one drawn.
        visuals.queue(want(&items[1], 500));
        assert_eq!(visuals.waiting.len(), WAITING);
        assert_eq!(visuals.waiting.last().unwrap().item, items[1]);
        // The picture being taken is not asked twice; another width is.
        visuals.waiting.clear();
        visuals.drawing = Some((items[0].clone(), want(&items[0], 400).look, Task::ready(())));
        visuals.queue(want(&items[0], 400));
        assert!(visuals.waiting.is_empty());
        visuals.queue(want(&items[0], 500));
        assert_eq!(visuals.waiting.len(), 1);
    }

    #[gpui_kit::test]
    fn the_first_link_stays_until_it_is_answered(cx: &mut TestAppContext) {
        let mut full = cx.update(|cx| Running {
            chat: ThreadId::generate(),
            item: ItemId::generate(),
            title: "Page".into(),
            page: None,
            calls: HashMap::new(),
            ask: None,
            selected: String::new(),
            link: None,
            stopped: None,
            focus: cx.focus_handle(),
            before: None,
            _run: Task::ready(()),
        });
        let now = Instant::now();
        full.ask("not an address", now);
        assert!(full.link.is_none());
        full.ask("https://example.com/a", now);
        full.ask("https://elsewhere.example/b", now);
        assert_eq!(full.link.unwrap().0.as_str(), "https://example.com/a");

        let link = format!("https://example.com/{}end", "a".repeat(500));
        let cut = middle_cut(&url::Url::parse(&link).unwrap(), 60);
        assert!(cut.starts_with("https://example.com/") && cut.ends_with("end"));
        assert_eq!(cut.chars().count(), 61);
        // The host stays whole, however long it is.
        let host = format!("{0}.{0}.example", "h".repeat(60));
        let link = url::Url::parse(&format!("https://{host}/{}", "p".repeat(100))).unwrap();
        assert!(middle_cut(&link, 40).starts_with(&format!("https://{host}…")));
    }

    #[cfg(unix)]
    #[test]
    fn only_the_folders_own_pages_are_removed() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let (folder, other) = (root.path().join("copies"), root.path().join("other"));
        std::fs::create_dir_all(folder.join("folder.html")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        for file in [
            folder.join("a.html"),
            folder.join("notes.txt"),
            other.join("b.html"),
        ] {
            std::fs::write(file, "x").unwrap();
        }
        symlink(other.join("b.html"), folder.join("link.html")).unwrap();
        symlink(&other, root.path().join("linked")).unwrap();
        remove_copies(&root.path().join("linked"));
        remove_copies(&folder);
        assert!(!folder.join("a.html").exists());
        assert!(folder.join("notes.txt").exists() && folder.join("folder.html").exists());
        assert!(folder.join("link.html").exists() && other.join("b.html").exists());
    }

    /// Full screen from the composer. The page is not in the store, so no web
    /// view is built.
    fn open_full(
        cx: &mut TestAppContext,
        owner: &Entity<Workspace>,
        window: AnyWindowHandle,
        chat: &ThreadId,
    ) {
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.focus_content(window, cx);
                let item = ItemId::generate();
                view.open_full_visual(chat.clone(), item, "Page".into(), window, cx);
            });
            window.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// Whether full screen is up, and whether the composer has the keys.
    fn state(
        cx: &mut TestAppContext,
        owner: &Entity<Workspace>,
        window: AnyWindowHandle,
    ) -> (bool, bool) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let view = owner.read(app);
            let composer = view.composer.read(app).focus_handle(app);
            (view.visuals.full.is_some(), composer.is_focused(window))
        })
        .unwrap()
    }

    #[gpui_kit::test]
    fn escape_on_full_screen_gives_the_keys_back(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        open_full(cx, &owner, window, &ids[0]);
        assert_eq!(state(cx, &owner, window), (true, false));
        cx.update_window(window, |_, window, app| window.press("escape", app))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(state(cx, &owner, window), (false, true));
    }

    #[gpui_kit::test]
    fn an_app_asks_one_thing_at_a_time_above_its_page(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let chat = ids[0].clone();
        let item = Item {
            id: ItemId::generate(),
            thread_id: chat.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind: ItemKind::HandoffMarker,
            text: "App from charts: sales".into(),
            detail: Some(serde_json::json!({"mcp_app": {"server": "charts", "tool": "sales"}})),
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        };
        let app_item = item.id.clone();
        let hear = |cx: &mut TestAppContext, message: serde_json::Value| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    let app = view.app_of(&app_item).unwrap();
                    let step = view
                        .engine
                        .mcp_app_hear(&app_item, &app, &message, false, true);
                    view.apply_app_step(&app_item, step, window, cx)
                });
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let asked = |cx: &mut TestAppContext| {
            cx.update(|app| {
                let full = owner.read(app).visuals.full.as_ref().unwrap();
                full.ask.is_some()
            })
        };
        let click = |cx: &mut TestAppContext, id: &'static str| {
            cx.update_window(window, |_, window, app| window.click(id, app))
                .unwrap();
            cx.run_until_parked();
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open.as_mut().unwrap().items.push(item.clone());
                view.open_full_visual(chat.clone(), item.id.clone(), "App".into(), window, cx);
            });
            window.render_frame(app);
        })
        .unwrap();

        // Neither opening a link nor sending a message happens by itself.
        hear(
            cx,
            serde_json::json!({"id": 1, "method": "ui/open-link",
                "params": {"url": "https://example.com/"}}),
        );
        assert!(asked(cx));
        hear(
            cx,
            serde_json::json!({"id": 2, "method": "ui/message",
                "params": {"content": [{"type": "text", "text": "hello"}]}}),
        );
        // A click that was meant for the page does not allow it.
        click(cx, "visual-app-allow");
        assert!(asked(cx));
        click(cx, "visual-app-cancel");
        assert!(!asked(cx));
        // Another scheme is not even asked about.
        hear(
            cx,
            serde_json::json!({"id": 3, "method": "ui/open-link",
                "params": {"url": "file:///etc/passwd"}}),
        );
        assert!(!asked(cx));
    }

    #[gpui_kit::test]
    fn tab_stays_in_full_screen(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        open_full(cx, &owner, window, &ids[0]);
        for key in ["tab"; 5].into_iter().chain(["shift-tab"; 9]) {
            cx.update_window(window, |_, window, app| window.press(key, app))
                .unwrap();
            cx.run_until_parked();
            assert_eq!(state(cx, &owner, window), (true, false));
        }
    }

    #[gpui_kit::test]
    fn a_link_must_show_a_while_before_a_click_opens_it(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        open_full(cx, &owner, window, &ids[0]);
        let click = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                window.click("visual-link-open", app)
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|app| {
                owner
                    .read(app)
                    .visuals
                    .full
                    .as_ref()
                    .unwrap()
                    .link
                    .is_some()
            })
        };
        cx.update(|app| {
            owner.update(app, |view, cx| {
                let now = cx.background_executor().now();
                let full = view.visuals.full.as_mut().unwrap();
                full.ask("https://example.com/a", now);
                cx.notify();
            })
        });
        state(cx, &owner, window);
        assert!(click(cx));
        assert_eq!(cx.opened_url(), None);
        cx.executor().advance_clock(UNREAD);
        assert!(!click(cx));
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/a"));
    }

    #[gpui_kit::test]
    fn a_palette_over_full_screen_keeps_the_keys(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        open_full(cx, &owner, window, &ids[0]);
        cx.update_window(window, |_, window, app| {
            window.dispatch_action(Box::new(OpenCommandPalette), app)
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(state(cx, &owner, window), (false, false));
        cx.update_window(window, |_, window, app| {
            window.input("ab", app);
            let view = owner.read(app);
            let (palette, ..) = view.palette.as_ref().unwrap();
            assert_eq!(palette.read(app).typed(app), "ab");
            assert_eq!(view.composer.read(app).value(), "");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_dialog_over_full_screen_keeps_the_keys(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        open_full(cx, &owner, window, &ids[0]);
        cx.update_window(window, |_, window, app| {
            window.open_dialog(app, |dialog, _, _| dialog)
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(state(cx, &owner, window), (false, false));
    }

    #[gpui_kit::test]
    fn a_failed_picture_is_asked_for_again(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let item = Item {
            id: ItemId::generate(),
            thread_id: ids[0].clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: "Visual: Chart".into(),
            detail: Some(serde_json::json!({"html_render": {"title": "Chart", "height": 200}})),
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 1,
        };
        let id = item.id.clone();
        cx.update(|app| {
            owner.update(app, |view, cx| {
                let open = view.open.as_mut().unwrap();
                open.items.push(item);
                open.transcript.changed(0);
                cx.notify();
            })
        });
        let draw = |cx: &mut TestAppContext| {
            // One frame to measure the row, one to show what was drawn.
            for _ in 0..2 {
                cx.update_window(window, |_, window, app| window.render_frame(app))
                    .unwrap();
                cx.run_until_parked();
            }
        };
        let width = |cx: &mut TestAppContext| {
            cx.update(|app| {
                let drawn = owner.read(app).visuals.drawn.get(&id);
                drawn.map(|drawn| (drawn.picture.is_err(), drawn.look.width))
            })
        };
        draw(cx);
        let (failed, asked) = width(cx).unwrap();
        assert!(failed && asked > 1);

        // A picture taken for another width is taken again.
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.visuals.drawn.get_mut(&id).unwrap().look.width = 1;
                view.remeasure_visual(&id);
                cx.notify();
            })
        });
        draw(cx);
        assert_eq!(width(cx), Some((true, asked)));

        cx.update_window(window, |_, window, app| {
            window.click(SharedString::from(format!("visual-retry-{id}")), app);
            // Not full screen: the button's click is its own.
            assert!(owner.read(app).visuals.full.is_none());
        })
        .unwrap();
        draw(cx);
        assert_eq!(width(cx), Some((true, asked)));
    }

    #[gpui_kit::test]
    fn text_selected_on_a_page_is_cited_or_asked_aside_only_by_a_click(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let chat = ids[0].clone();
        let item = Item {
            id: ItemId::generate(),
            thread_id: chat.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind: ItemKind::HandoffMarker,
            text: "Page: sales".into(),
            detail: Some(serde_json::json!({"html_render": {"title": "Sales", "height": 100}})),
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        };
        let select = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    let chat = chat.clone();
                    view.open_full_visual(chat, item.id.clone(), "Sales".into(), window, cx);
                    view.visuals.full.as_mut().unwrap().selected = "up 3%".into();
                });
                window.render_frame(app);
            })
            .unwrap();
        };
        let click = |cx: &mut TestAppContext, id: &'static str| {
            cx.update_window(window, |_, window, app| window.click(id, app))
                .unwrap();
            cx.run_until_parked();
        };
        cx.update(|app| {
            owner.update(app, |view, _| {
                // A side chat starts after the first message.
                view.engine.store().insert_item(&item).unwrap();
                view.open.as_mut().unwrap().items.push(item.clone())
            })
        });
        select(cx);
        // The page's word alone attaches nothing.
        cx.update(|app| assert!(owner.read(app).attached_references.is_empty()));
        click(cx, "visual-cite");
        cx.update(|app| {
            let view = owner.read(app);
            assert!(view.visuals.full.is_none());
            let quote = view.attached_references[0].quote.as_ref().unwrap();
            assert_eq!((quote.text.as_str(), &quote.message), ("up 3%", &item.id));
            assert!(view.source_destination(&chat, &item.id).is_some());
        });
        select(cx);
        click(cx, "visual-ask-side");
        cx.update(|app| {
            let view = owner.read(app);
            let side = view.side_chats[&chat][0].id.clone();
            let said = view.side_boxes[&side].input.read(app).value();
            assert_eq!(said, "> up 3%\n\n");
        });
    }
}
