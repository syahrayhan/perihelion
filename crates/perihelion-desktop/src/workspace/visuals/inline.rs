//! A visual or app that runs in its reply's place: the one under the pointer,
//! the one clicked or the one with the keyboard, exactly where its picture is.
//!
//! Only macOS can clip a native page to the transcript. Elsewhere a page runs
//! only full screen, as before, and nothing here starts.

use super::*;
use gpui_kit::{
    Bounds, DispatchPhase, Hitbox, MouseExitEvent, MouseMoveEvent, Point, point, size as sized,
};
use std::cell::RefCell;

/// Whether a page can run in the chat here.
pub(super) const PLACES: bool = cfg!(target_os = "macos");
/// How long the pointer rests on a picture before its page runs.
const DWELL: Duration = Duration::from_millis(150);
/// A page takes clicks only once the pointer has been on it this long, where
/// it now lies, so a click meant for the chat never lands in one that just
/// appeared or moved there.
const ARM: Duration = Duration::from_millis(300);
const AT_ONCE: usize = 2;
/// Room right of a visual for its buttons, which a live page would cover.
const GUTTER: f32 = 28.;
/// The strip at the foot of the transcript that "Scroll to bottom" is in.
const FOOT: f32 = 48.;

#[derive(Default)]
pub(in crate::workspace) struct Inline {
    /// Least recently used first.
    pub(super) pages: Vec<Live>,
    /// The picture the pointer rests on, where it lay, and the wait to run it.
    pointed: Option<(ItemId, Bounds<Pixels>, Task<()>)>,
    handles: RefCell<HashMap<ItemId, FocusHandle>>,
    /// Where the rows painted their visuals in the frame being drawn.
    painted: RefCell<HashMap<ItemId, Hitbox>>,
    /// The same in the frame on screen: what says a pointer is on a visual and
    /// not on something that lies over it.
    hitboxes: HashMap<ItemId, Hitbox>,
    /// What of the window a page may cover.
    clip: Bounds<Pixels>,
    /// The visual whose row or page has the keyboard.
    pub(super) focused: Option<ItemId>,
    /// Pages being pictured a last time.
    retiring: HashMap<ItemId, Task<()>>,
}

/// A page running in the chat.
pub(in crate::workspace) struct Live {
    pub(super) run: Running,
    look: Look,
    /// Clicked or typed in: it stays when the pointer leaves.
    pub(super) kept: bool,
    /// Loaded, and drawn over its picture.
    pub(super) shown: bool,
    placed: Option<Bounds<Pixels>>,
    pub(super) armed: bool,
    arming: Option<Task<()>>,
    /// The pointer is on the buttons beside it, whose tooltips it would cover.
    over_actions: bool,
}

impl Live {
    /// Nothing is lost with it: a hover may end it for another page. Only a
    /// click or the keyboard ends one the user worked in or that asks.
    fn spare(&self) -> bool {
        self.run.stopped.is_some() || !self.kept && self.run.ask.is_none() && !self.run.asks_link()
    }

    fn disarm(&mut self, cx: &mut App) {
        self.arming = None;
        if std::mem::take(&mut self.armed)
            && let Some(page) = &self.run.page
        {
            page.view.read(cx).set_clickable(false);
        }
    }
}

/// The visual and the room of its buttons.
fn with_gutter(visual: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = sized(visual.size.width + px(GUTTER), visual.size.height);
    Bounds::new(visual.origin, size)
}

/// What of the transcript a page may cover.
fn clip_of(transcript: Bounds<Pixels>, button_at_foot: bool) -> Bounds<Pixels> {
    let foot = if button_at_foot { px(FOOT) } else { px(0.) };
    let height = (transcript.size.height - foot).max(px(0.));
    Bounds::new(transcript.origin, sized(transcript.size.width, height))
}

fn on_screen(visual: Bounds<Pixels>, clip: Bounds<Pixels>) -> bool {
    !visual.intersect(&clip).is_empty()
}

impl Inline {
    pub(super) fn get_mut(&mut self, item: &ItemId) -> Option<&mut Live> {
        self.pages.iter_mut().find(|live| live.run.item == *item)
    }

    pub(super) fn get(&self, item: &ItemId) -> Option<&Live> {
        self.pages.iter().find(|live| live.run.item == *item)
    }

    pub(super) fn handle(&self, item: &ItemId, cx: &App) -> FocusHandle {
        let mut handles = self.handles.borrow_mut();
        handles
            .entry(item.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }
}

impl Workspace {
    /// Whether something of ours lies over the transcript, or over a page `at`
    /// that place, where the native page would draw above it.
    fn inline_covered(&self, at: Option<Bounds<Pixels>>, window: &Window, cx: &App) -> bool {
        let chat = self.open.as_ref().map(|open| &open.thread.id);
        // The rule of the browser panel.
        self.native_views_covered()
            || self.chat_covered(window)
            || cx.has_active_drag()
            || self.thread_find.is_some()
            || self.hovered_marker.is_some()
            || !self.clones.is_empty()
            || self.skill_card.is_some()
            || self.quit_keys.hint.is_some()
            || self.swipe.swiping()
            // The details card over the messages; beside them it takes their room.
            || self.details_shown() && self.card_inset.get() == px(0.)
            || !self.sidebar_open && self.undo.pending()
            || self.toasts.held()
            // Only a page a toast lies on: the column is at the window's right.
            || at.is_some_and(|at| {
                let dock = self.columns.read(cx).sizes().get(2).copied();
                let right = window.viewport_size().width - at.right();
                let dock = dock.unwrap_or_default();
                self.top_under_toasts(dock, right, at.size.width, window) > at.top()
            })
            || chat.is_some_and(|chat| {
                self.devices.floating.contains_key(chat)
                    || self.agent_browsers.floating(chat).is_some()
            })
    }

    /// Whether the pointer is on `item`'s visual with nothing in between.
    fn under_pointer(&self, item: &ItemId, window: &Window) -> bool {
        (self.visuals.inline.hitboxes.get(item))
            .is_some_and(|hitbox| hitbox.is_hovered_at(window.mouse_position(), window))
    }

    /// Whether a hover may start one more page.
    fn hover_may_run(&self) -> bool {
        let inline = &self.visuals.inline;
        inline.pages.len() < AT_ONCE
            || (inline.pages.iter())
                .any(|live| live.spare() && inline.focused.as_ref() != Some(&live.run.item))
    }

    /// Before each frame: the keyboard starts and keeps pages, the chat's end
    /// ends them, and anything over the transcript hides them.
    pub(in crate::workspace) fn sync_inline_visuals(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !PLACES {
            return;
        }
        let inline = &self.visuals.inline;
        let focused = (inline.handles.borrow().iter())
            .find(|(_, handle)| handle.contains_focused(window, cx))
            .map(|(item, _)| item.clone());
        if focused != self.visuals.inline.focused {
            let left = std::mem::replace(&mut self.visuals.inline.focused, focused.clone());
            // Untouched, and the pointer is elsewhere: the picture comes back.
            if let Some(left) = left
                && self.visuals.inline.get(&left).is_some_and(|live| {
                    !live.kept
                        && !live
                            .placed
                            .is_some_and(|at| with_gutter(at).contains(&window.mouse_position()))
                })
            {
                self.retire_visual(&left, window, cx);
            }
            if let Some(item) = focused {
                self.run_visual(item, false, window, cx);
            }
        }
        if self.visuals.inline.pages.is_empty() && self.visuals.inline.pointed.is_none() {
            return;
        }
        let theme = hash(&root_css(cx.theme().is_dark(), cx));
        let chat = (self.open.as_ref())
            .map(|open| open.thread.id.clone())
            .filter(|chat| !self.popped(chat));
        let gone: Vec<ItemId> = (self.visuals.inline.pages.iter())
            .filter(|live| Some(&live.run.chat) != chat.as_ref() || live.look.theme != theme)
            .map(|live| live.run.item.clone())
            .collect();
        for item in gone {
            self.retire_visual(&item, window, cx);
        }
        if self.inline_covered(None, window, cx) {
            self.visuals.inline.pointed = None;
        }
        let hidden: Vec<bool> = (self.visuals.inline.pages.iter())
            .map(|live| live.over_actions || self.inline_covered(live.placed, window, cx))
            .collect();
        for (live, hidden) in self.visuals.inline.pages.iter_mut().zip(hidden) {
            if let Some(page) = &live.run.page {
                // Only the page's own focus, which a click or Enter gave it.
                let focused = page.view.read(cx).focus_handle(cx).is_focused(window);
                live.kept |= focused;
                page.view.update(cx, |view, _| {
                    if view.visible() != hidden {
                        return;
                    }
                    if hidden {
                        return view.hide();
                    }
                    view.show();
                    // Hiding took the native keyboard from a page that still has ours.
                    if focused && let Err(error) = view.focus() {
                        log::warn!("giving a visual the keyboard back: {error}");
                    }
                });
            }
            if hidden {
                live.disarm(cx);
            }
        }
    }

    /// Runs `item`'s page in the place of its picture.
    pub(super) fn run_visual(
        &mut self,
        item: ItemId,
        kept: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !PLACES || self.visuals.full.is_some() {
            return;
        }
        if let Some(at) = (self.visuals.inline.pages.iter()).position(|live| live.run.item == item)
        {
            let mut live = self.visuals.inline.pages.remove(at);
            live.kept |= kept;
            let stopped = live.run.stopped.is_some();
            self.visuals.inline.pages.push(live);
            // A click tries a stopped page again.
            if !(stopped && kept) {
                return cx.notify();
            }
            self.retire_visual(&item, window, cx);
        }
        let (css, dark) = (root_css(cx.theme().is_dark(), cx), cx.theme().is_dark());
        let theme = hash(&css);
        // Without its picture there is no place for it to take.
        let Some((look, height)) = (self.visuals.drawn.get(&item))
            .filter(|drawn| drawn.picture.is_ok() && drawn.look.theme == theme)
            .map(|drawn| (drawn.look, drawn.height))
        else {
            return;
        };
        let Some(chat) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        while self.visuals.inline.pages.len() >= AT_ONCE {
            let inline = &self.visuals.inline;
            let unused = |live: &&Live| Some(&live.run.item) != inline.focused.as_ref();
            let oldest = (inline.pages.iter().filter(unused))
                .find(|live| live.spare())
                .or_else(|| inline.pages.iter().find(unused))
                .unwrap_or(&inline.pages[0])
                .run
                .item
                .clone();
            self.retire_visual(&oldest, window, cx);
        }
        let engine = self.engine.clone();
        let app = self.app_of(&item);
        let size = (look.width, height);
        let run = cx.spawn_in(window, {
            let item = item.clone();
            async move |this, cx| {
                native::run(this, engine, item, css, dark, app, Some(size), cx).await
            }
        });
        let focus = self.visuals.inline.handle(&item, cx);
        self.visuals.inline.pages.push(Live {
            run: Running::new(chat, item, SharedString::default(), focus, None, run),
            look,
            kept,
            shown: false,
            placed: None,
            armed: false,
            arming: None,
            over_actions: false,
        });
        cx.notify();
    }

    /// A running page used a wheel over it, or left it over. What is left over
    /// scrolls the chat, by as much as the host saw and never on the page's word.
    pub(super) fn wheel_visual(&mut self, item: &ItemId, free: bool, cx: &mut Context<Self>) {
        let seen = (self.visuals.inline.get(item))
            .and_then(|live| live.run.page.as_ref())
            .map_or(0., |page| page.view.read(cx).take_wheel());
        self.wheeled(item, free, seen, cx);
    }

    /// `seen` is what the user turned the wheel, toward the chat's end.
    fn wheeled(&mut self, item: &ItemId, free: bool, seen: f32, cx: &mut Context<Self>) {
        if seen == 0. {
            return;
        }
        if free {
            // When it says so is the page's choice, up to a moment after the wheel.
            self.page_moved_rows(cx);
            self.transcript_scroll.scroll_by(px(seen));
            cx.notify();
        } else if let Some(live) = self.visuals.inline.get_mut(item) {
            live.kept = true;
        }
    }

    /// Whether `item`'s running page has the keyboard.
    fn page_focused(&self, item: &ItemId, window: &Window, cx: &App) -> bool {
        (self.visuals.inline.get(item))
            .and_then(|live| live.run.page.as_ref())
            .is_some_and(|page| page.view.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Whether the user's keys are in `item`'s page, in sight. Only then may
    /// the page move them.
    fn page_has_keys(&self, item: &ItemId, window: &Window, cx: &App) -> bool {
        let at = self.visuals.inline.get(item).and_then(|live| live.placed);
        self.page_focused(item, window, cx) && !self.inline_covered(at, window, cx)
    }

    /// Escape in a running page gives the keys back to the chat.
    pub(super) fn page_escape(
        &mut self,
        item: &ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.page_has_keys(item, window, cx) {
            self.focus_content(window, cx);
        }
    }

    /// Whether a running page may end itself: not when that would take the
    /// keys from where the user has them.
    pub(in crate::workspace) fn page_may_close(
        &self,
        item: &ItemId,
        window: &Window,
        cx: &App,
    ) -> bool {
        let row =
            (self.visuals.inline.get(item)).is_some_and(|live| live.run.focus.is_focused(window));
        let moves = row || self.page_focused(item, window, cx);
        !moves || self.page_has_keys(item, window, cx)
    }

    /// Enter on a visual: the keyboard goes into its page.
    pub(super) fn enter_visual(
        &mut self,
        item: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(live) = self.visuals.inline.get_mut(&item)
            && live.shown
            && let Some(page) = &live.run.page
        {
            live.kept = true;
            let handle = page.view.read(cx).focus_handle(cx);
            handle.focus(window, cx);
            if let Err(error) = page.view.read(cx).focus() {
                log::warn!("giving a visual the keyboard: {error}");
            }
            return;
        }
        self.run_visual(item, true, window, cx);
    }

    /// Ends the page and leaves its picture, taken anew if the user worked in it.
    pub(in crate::workspace) fn retire_visual(
        &mut self,
        item: &ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = (self.visuals.inline.pages.iter()).position(|live| live.run.item == *item)
        else {
            return;
        };
        let live = self.visuals.inline.pages.remove(at);
        let Live {
            run,
            look,
            kept,
            shown,
            ..
        } = live;
        // Its row grows while it asks something.
        let asked = run.ask.is_some() || run.link.is_some();
        // The keys go back to the chat before what has them is gone.
        let page_focused = (run.page.as_ref())
            .is_some_and(|page| page.view.read(cx).focus_handle(cx).is_focused(window));
        if page_focused || run.focus.is_focused(window) {
            self.focus_content(window, cx);
        }
        let height = self.visuals.drawn.get(item).map(|drawn| drawn.height);
        if let Some(page) = run.page {
            page.view.update(cx, |view, _| {
                view.set_clickable(false);
                view.hide();
            });
            if shown
                && kept
                && let Some(height) = height
            {
                self.picture_retired(item.clone(), look, height, page, window, cx);
            }
        }
        if asked {
            self.remeasure_visual(item);
        }
        cx.notify();
    }

    /// The last state of a page the user worked in becomes its picture.
    fn picture_retired(
        &mut self,
        item: ItemId,
        look: Look,
        height: f32,
        page: FullPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.spawn_in(window, {
            let item = item.clone();
            async move |this, cx| {
                let picture = native::last_picture(page, look.width, height, cx).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.visuals.inline.retiring.remove(&item);
                    let drawn = this.visuals.drawn.get_mut(&item);
                    if let (Some(drawn), Ok(picture)) = (drawn, picture)
                        && drawn.look == look
                        && let Ok(old) = std::mem::replace(&mut drawn.picture, Ok(picture))
                    {
                        cx.drop_image(old, Some(window));
                        cx.notify();
                    }
                });
            }
        });
        self.visuals.inline.retiring.insert(item, task);
    }

    /// A page has loaded: it is drawn over its picture from now on.
    pub(super) fn show_visual(&mut self, item: &ItemId, cx: &mut Context<Self>) {
        if let Some(live) = self.visuals.inline.get_mut(item) {
            live.shown = true;
            live.placed = None;
            cx.notify();
        }
    }

    fn arm_visual(&mut self, item: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.spawn_in(window, {
            let item = item.clone();
            async move |this, cx| {
                cx.background_executor().timer(ARM).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    let placed = this.visuals.inline.get(&item).and_then(|live| live.placed);
                    let covered = this.inline_covered(placed, window, cx);
                    let at = window.mouse_position();
                    let clip = this.visuals.inline.clip;
                    let hovered = this.under_pointer(&item, window);
                    let Some(live) = this.visuals.inline.get_mut(&item) else {
                        return;
                    };
                    live.arming = None;
                    if covered
                        || !hovered
                        || !live.shown
                        || !live
                            .placed
                            .is_some_and(|placed| placed.intersect(&clip).contains(&at))
                    {
                        return;
                    }
                    live.armed = true;
                    if let Some(page) = &live.run.page {
                        page.view.read(cx).set_clickable(true);
                    }
                });
            }
        });
        if let Some(live) = self.visuals.inline.get_mut(&item) {
            live.arming = Some(task);
        }
    }

    /// The pointer moved, `at` being `None` once it left the window.
    fn visual_pointer(
        &mut self,
        item: &ItemId,
        hitbox: &Hitbox,
        at: Option<Point<Pixels>>,
        pressed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clip = self.visuals.inline.clip;
        let visual = hitbox.bounds;
        let inside = at.is_some_and(|at| with_gutter(visual).intersect(&clip).contains(&at));
        // Not merely where it lies: nothing of ours may be in between.
        let over = at.is_some_and(|at| {
            visual.intersect(&clip).contains(&at) && hitbox.is_hovered_at(at, window)
        });
        let focused = self.visuals.inline.focused.as_ref() == Some(item);
        if let Some(live) = self.visuals.inline.get_mut(item) {
            if live.over_actions != (inside && !over) {
                live.over_actions = inside && !over;
                cx.notify();
            }
            if !over {
                live.disarm(cx);
            }
            let wait = over && live.shown && !live.armed && live.arming.is_none();
            // A question stays until it is answered.
            let asks = live.run.ask.is_some() || live.run.link.is_some();
            if !inside && !live.kept && !focused && !asks {
                self.retire_visual(item, window, cx);
            } else if wait {
                self.arm_visual(item.clone(), window, cx);
            }
            return;
        }
        let pointed = (self.visuals.inline.pointed.as_ref()).is_some_and(|(of, ..)| of == item);
        if !inside {
            if pointed {
                self.visuals.inline.pointed = None;
            }
            return;
        }
        if pointed || pressed || !over || self.inline_covered(Some(visual), window, cx) {
            return;
        }
        let wait = cx.spawn_in(window, {
            let item = item.clone();
            async move |this, cx| {
                cx.background_executor().timer(DWELL).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    let Some((of, visual, _)) = this.visuals.inline.pointed.take() else {
                        return;
                    };
                    if of == item
                        && this.under_pointer(&item, window)
                        && !this.inline_covered(Some(visual), window, cx)
                        && this.hover_may_run()
                    {
                        this.run_visual(item, false, window, cx);
                    }
                });
            }
        });
        self.visuals.inline.pointed = Some((item.clone(), visual, wait));
    }

    /// After the transcript was laid out: pages move with their rows, and one
    /// that is out of view ends.
    fn place_visuals(
        &mut self,
        rows: HashMap<ItemId, Hitbox>,
        clip: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.visuals.inline.clip = clip;
        // Scrolled from under a pointer that did not move: no page for it.
        if (self.visuals.inline.pointed.as_ref())
            .is_some_and(|(item, at, _)| rows.get(item).map(|row| row.bounds) != Some(*at))
        {
            self.visuals.inline.pointed = None;
        }
        let gone: Vec<ItemId> = (self.visuals.inline.pages.iter())
            .map(|live| live.run.item.clone())
            .filter(|item| {
                !rows
                    .get(item)
                    .is_some_and(|row| on_screen(row.bounds, clip))
            })
            .collect();
        for item in gone {
            self.retire_visual(&item, window, cx);
        }
        let pointer = window.mouse_position();
        // The one under the pointer is the one a click could go to.
        let under = (rows.values()).find(|row| row.bounds.contains(&pointer));
        let covered = self.inline_covered(under.map(|row| row.bounds), window, cx);
        let mut arm = None;
        for live in &mut self.visuals.inline.pages {
            let Some(row) = rows.get(&live.run.item) else {
                continue;
            };
            let at = row.bounds;
            // The picture of another width is the one its last state replaces.
            live.look.width = f32::from(at.size.width).round().max(0.) as u32;
            if live.placed != Some(at) {
                live.placed = Some(at);
                live.disarm(cx);
                // Whatever moved them, its questions came here just now.
                live.run.moved(cx.background_executor().now());
            }
            // Also for a pointer at rest, as after a cover over the page closed.
            if live.shown
                && !covered
                && !live.over_actions
                && !live.armed
                && live.arming.is_none()
                && at.intersect(&clip).contains(&pointer)
                && row.is_hovered_at(pointer, window)
            {
                arm = Some(live.run.item.clone());
            }
            if live.shown
                && let Some(page) = &live.run.page
            {
                let view = page.view.read(cx);
                let zoom = f64::from(crate::zoom::factor());
                if view.zoom() != zoom
                    && let Err(error) = view.set_zoom(zoom)
                {
                    log::warn!("zooming a visual's web view: {error}");
                }
                if let Err(error) = view.set_clipped_geometry(at, clip) {
                    log::warn!("placing a visual's web view: {error:#}");
                }
            }
        }
        self.visuals.inline.hitboxes = rows;
        if let Some(item) = arm {
            self.arm_visual(item, window, cx);
        }
    }

    /// Goes after the transcript's list, which paints the rows first.
    pub(in crate::workspace) fn render_visual_placer(
        &self,
        button_at_foot: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !PLACES {
            return None;
        }
        let this = cx.weak_entity();
        let placer = canvas(
            move |transcript, window, cx| {
                let Some(workspace) = this.upgrade() else {
                    return;
                };
                let inline = &workspace.read(cx).visuals.inline;
                let rows = inline.painted.take();
                if rows.is_empty() && inline.pages.is_empty() && inline.pointed.is_none() {
                    // Still what a pointer is compared against.
                    if inline.clip == clip_of(transcript, button_at_foot) {
                        return;
                    }
                }
                let this = this.clone();
                window.defer(cx, move |window, cx| {
                    let clip = clip_of(transcript, button_at_foot);
                    let _ = this.update(cx, |this, cx| this.place_visuals(rows, clip, window, cx));
                });
            },
            |_, _, _, _| {},
        );
        Some(placer.absolute().inset_0().into_any_element())
    }
}

/// In a painted visual's row: notes where it lies.
pub(super) fn painted(
    workspace: &gpui_kit::WeakEntity<Workspace>,
    item: &ItemId,
    visual: Hitbox,
    cx: &App,
) {
    if let Some(workspace) = workspace.upgrade() {
        let inline = &workspace.read(cx).visuals.inline;
        inline.painted.borrow_mut().insert(item.clone(), visual);
    }
}

/// In a painted visual's row: follows the pointer.
pub(super) fn watch_pointer(
    workspace: gpui_kit::WeakEntity<Workspace>,
    item: ItemId,
    visual: Hitbox,
    window: &mut Window,
) {
    let (left, gone) = (workspace.clone(), item.clone());
    let leaving = visual.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        let (at, pressed) = (event.position, event.pressed_button.is_some());
        let _ = workspace.update(cx, |this, cx| {
            this.visual_pointer(&item, &visual, Some(at), pressed, window, cx)
        });
    });
    window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
        if phase == DispatchPhase::Bubble {
            let _ = left.update(cx, |this, cx| {
                // Out of the window, so off the visual too.
                let nowhere = point(px(-1.), px(-1.));
                this.visual_pointer(&gone, &leaving, Some(nowhere), false, window, cx)
            });
        }
    });
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, test::TestWindowExt as _};
    use perihelion_engine::McpAppStep;

    #[test]
    fn a_page_covers_the_transcript_but_not_the_button_at_its_foot() {
        let transcript = Bounds::new(point(px(10.), px(20.)), sized(px(500.), px(300.)));
        assert_eq!(clip_of(transcript, false), transcript);
        assert_eq!(clip_of(transcript, true).size.height, px(300. - FOOT));
        let visual = |y| Bounds::new(point(px(30.), px(y)), sized(px(400.), px(100.)));
        assert!(on_screen(visual(-79.), transcript));
        assert!(!on_screen(visual(-80.), transcript));
        assert!(!on_screen(visual(320.), transcript));
        assert_eq!(with_gutter(visual(0.)).size.width, px(400. + GUTTER));
    }

    /// A chat with `visuals` pictured pages. None is in the store, so no web
    /// view is built.
    fn chat(
        cx: &mut TestAppContext,
        visuals: usize,
    ) -> (
        Entity<Workspace>,
        VisualTestContext,
        Vec<ItemId>,
        [tempfile::TempDir; 2],
    ) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        let items: Vec<Item> = (0..visuals)
            .map(|n| Item {
                id: ItemId::generate(),
                thread_id: ids[0].clone(),
                run_id: None,
                run_ordinal: n as _,
                session_id: None,
                kind: ItemKind::AssistantMessage,
                text: "Visual: Chart".into(),
                detail: Some(serde_json::json!({"html_render": {"title": "Chart", "height": 80}})),
                status: ItemStatus::Completed,
                run_status: None,
                created_at: 1,
            })
            .collect();
        let ids: Vec<ItemId> = items.iter().map(|item| item.id.clone()).collect();
        cx.update(|app| {
            let css = root_css(app.theme().is_dark(), app);
            owner.update(app, |view, cx| {
                for (n, item) in items.into_iter().enumerate() {
                    let mut drawn = super::super::tests::drawn(8, n as u64);
                    drawn.look.theme = hash(&css);
                    drawn.height = 80.;
                    view.visuals.drawn.insert(item.id.clone(), drawn);
                    let open = view.open.as_mut().unwrap();
                    open.items.push(item);
                    open.transcript.changed(n);
                }
                cx.notify();
            })
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        draw(&mut visual);
        // The pictures are of the width asked for, so none is taken again.
        visual.update(|_, app| {
            owner.update(app, |view, _| {
                for drawn in view.visuals.drawn.values_mut() {
                    drawn.picture = Ok(super::super::tests::drawn(8, 0).picture.unwrap());
                }
            })
        });
        (owner, visual, ids, dirs)
    }

    fn draw(cx: &mut VisualTestContext) {
        for _ in 0..3 {
            cx.update(|window, app| window.render_frame(app));
            cx.run_until_parked();
        }
    }

    fn visual_bounds(cx: &mut VisualTestContext, item: &ItemId) -> Bounds<Pixels> {
        let id = SharedString::from(format!("visual-{item}"));
        cx.update(|window, _| window.try_find(id).unwrap().bounds())
    }

    fn move_to(cx: &mut VisualTestContext, at: Point<Pixels>) {
        cx.simulate_mouse_move(at, None, Modifiers::default());
        draw(cx);
    }

    fn wait(cx: &mut VisualTestContext, time: Duration) {
        cx.executor().advance_clock(time);
        draw(cx);
    }

    fn live(cx: &mut VisualTestContext, owner: &Entity<Workspace>) -> Vec<ItemId> {
        cx.update(|_, app| {
            let pages = &owner.read(app).visuals.inline.pages;
            pages.iter().map(|live| live.run.item.clone()).collect()
        })
    }

    fn away() -> Point<Pixels> {
        point(px(1.), px(1.))
    }

    #[gpui_kit::test]
    fn the_page_the_pointer_rests_on_runs_and_no_more_than_two(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 3);
        let at: Vec<Point<Pixels>> = (items.iter())
            .map(|item| visual_bounds(&mut cx, item).center())
            .collect();
        // Passing over is not resting on it.
        move_to(&mut cx, at[0]);
        move_to(&mut cx, away());
        wait(&mut cx, DWELL);
        assert!(live(&mut cx, &owner).is_empty());

        move_to(&mut cx, at[0]);
        wait(&mut cx, DWELL);
        assert_eq!(live(&mut cx, &owner), [items[0].clone()]);
        // Untouched, it goes when the pointer does.
        move_to(&mut cx, away());
        assert!(live(&mut cx, &owner).is_empty());

        // A click keeps one; a third ends the one used longest ago.
        for &point in &at {
            move_to(&mut cx, point);
            cx.simulate_click(point, Modifiers::default());
            draw(&mut cx);
            move_to(&mut cx, away());
        }
        assert_eq!(live(&mut cx, &owner), [items[1].clone(), items[2].clone()]);
        cx.update(|_, app| assert!(owner.read(app).visuals.full.is_none()));
    }

    #[gpui_kit::test]
    fn a_page_takes_clicks_only_after_the_pointer_rested_on_it(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 1);
        let center = visual_bounds(&mut cx, &items[0]).center();
        move_to(&mut cx, center);
        wait(&mut cx, DWELL);
        cx.update(|_, app| owner.update(app, |view, cx| view.show_visual(&items[0], cx)));
        draw(&mut cx);
        let armed = |cx: &mut VisualTestContext| {
            cx.update(|_, app| owner.read(app).visuals.inline.pages[0].armed)
        };
        assert!(!armed(&mut cx));
        wait(&mut cx, ARM);
        assert!(armed(&mut cx));
        // A cover closes over a pointer at rest.
        cx.update(|window, app| {
            window.open_dialog(app, |dialog, _, _| dialog);
        });
        draw(&mut cx);
        assert!(!armed(&mut cx));
        cx.update(|window, app| window.close_dialog(app));
        draw(&mut cx);
        wait(&mut cx, ARM);
        assert!(armed(&mut cx));
        // A page that scrolled itself was worked in.
        cx.update(|_, app| owner.update(app, |view, cx| view.wheeled(&items[0], false, 8., cx)));
        cx.update(|_, app| assert!(owner.read(app).visuals.inline.pages[0].kept));
        // It lies elsewhere now: under the pointer only just.
        cx.update(|_, app| {
            owner.update(app, |view, cx| {
                view.visuals.inline.pages[0].placed = None;
                cx.notify();
            })
        });
        draw(&mut cx);
        assert!(!armed(&mut cx));
        wait(&mut cx, ARM);
        assert!(armed(&mut cx));
    }

    #[gpui_kit::test]
    fn the_keyboard_runs_a_page_and_escape_leaves_it(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 1);
        cx.update(|window, app| {
            let handle = owner.read(app).visuals.inline.handle(&items[0], app);
            assert!(handle.tab_stop);
            handle.focus(window, app);
        });
        draw(&mut cx);
        assert_eq!(live(&mut cx, &owner), [items[0].clone()]);
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        cx.update(|window, app| {
            let composer = owner.read(app).composer.read(app).focus_handle(app);
            assert!(composer.is_focused(window));
        });
        // Nothing was done in it.
        assert!(live(&mut cx, &owner).is_empty());
    }

    #[gpui_kit::test]
    fn a_page_ends_with_its_chat_and_waits_under_what_covers_it(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 1);
        let center = visual_bounds(&mut cx, &items[0]).center();
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                view.run_visual(items[0].clone(), true, window, cx)
            })
        });
        draw(&mut cx);
        cx.update(|window, app| {
            window.open_dialog(app, |dialog, _, _| dialog);
        });
        draw(&mut cx);
        // Still there, though hidden.
        assert_eq!(live(&mut cx, &owner), [items[0].clone()]);
        cx.update(|window, app| {
            assert!(owner.read(app).inline_covered(None, window, app));
            window.close_dialog(app);
        });
        draw(&mut cx);
        // Nothing runs for a pointer under a cover.
        cx.update(|window, app| {
            owner.update(app, |view, cx| view.retire_visual(&items[0], window, cx))
        });
        cx.update(|window, app| {
            window.open_dialog(app, |dialog, _, _| dialog);
        });
        draw(&mut cx);
        move_to(&mut cx, center);
        wait(&mut cx, DWELL);
        assert!(live(&mut cx, &owner).is_empty());
        cx.update(|window, app| {
            window.close_dialog(app);
            owner.update(app, |view, cx| {
                view.run_visual(items[0].clone(), true, window, cx);
                view.open = None;
                cx.notify();
            });
        });
        draw(&mut cx);
        assert!(live(&mut cx, &owner).is_empty());
    }

    #[gpui_kit::test]
    fn only_a_wheel_the_host_saw_scrolls_the_chat(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 20);
        let last = items[19].clone();
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                view.run_visual(last.clone(), false, window, cx)
            })
        });
        draw(&mut cx);
        let at = |cx: &mut VisualTestContext| {
            cx.update(|_, app| {
                let list = &owner.read(app).transcript_scroll;
                list.scroll_px_offset_for_scrollbar().y
            })
        };
        let start = at(&mut cx);
        // What the page says, with no wheel the host saw.
        cx.update(|_, app| owner.update(app, |view, cx| view.wheel_visual(&last, true, cx)));
        draw(&mut cx);
        assert_eq!(at(&mut cx), start);
        cx.update(|_, app| owner.update(app, |view, cx| view.wheeled(&last, true, -40., cx)));
        draw(&mut cx);
        assert_ne!(at(&mut cx), start);
    }

    #[gpui_kit::test]
    fn a_question_that_moved_has_to_be_read_again(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 20);
        let last = items[19].clone();
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                view.run_visual(last.clone(), true, window, cx);
                view.ask_for_link(&last, "https://example.com/", cx);
            })
        });
        draw(&mut cx);
        cx.executor().advance_clock(super::super::UNREAD);
        cx.update(|_, app| {
            owner.update(app, |view, cx| {
                view.transcript_scroll.scroll_by(px(-30.));
                cx.notify();
            })
        });
        draw(&mut cx);
        cx.update(|window, app| {
            window.click("visual-link-open", app);
            assert!(owner.read(app).visuals.inline.pages[0].run.link.is_some());
        });
        cx.executor().advance_clock(super::super::UNREAD);
        cx.update(|window, app| {
            window.click("visual-link-open", app);
            assert!(owner.read(app).visuals.inline.pages[0].run.link.is_none());
        });
    }

    #[gpui_kit::test]
    fn a_page_that_moved_the_rows_holds_off_the_permission_card(cx: &mut TestAppContext) {
        holds_off_the_permission_card(cx, |view, item, _, cx| {
            view.ask_for_link(item, "https://example.com/", cx)
        });
    }

    #[gpui_kit::test]
    fn an_answered_question_moves_the_rows(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 1);
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                view.run_visual(items[0].clone(), true, window, cx);
                view.ask_for_link(&items[0], "https://example.com/", cx);
            })
        });
        draw(&mut cx);
        cx.executor().advance_clock(super::super::UNREAD);
        cx.update(|window, app| {
            assert!(!owner.update(app, |view, cx| view.rows_just_moved(cx)));
            window.click("visual-link-cancel", app);
            assert!(owner.update(app, |view, cx| view.rows_just_moved(cx)));
        });
    }

    /// The wait begins again between a frame and the click on what it drew.
    #[gpui_kit::test]
    fn a_link_button_drawn_before_the_rows_moved_waits_too(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 1);
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                view.run_visual(items[0].clone(), true, window, cx);
                view.ask_for_link(&items[0], "https://example.com/", cx);
            })
        });
        draw(&mut cx);
        cx.executor().advance_clock(super::super::UNREAD);
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                let now = cx.background_executor().now();
                view.visuals.inline.pages[0].run.link.as_mut().unwrap().1 = now;
            });
            window.click("visual-link-open", app);
            assert!(owner.read(app).visuals.inline.pages[0].run.link.is_some());
        });
    }

    #[gpui_kit::test]
    fn a_wheel_a_page_left_over_holds_off_the_permission_card(cx: &mut TestAppContext) {
        holds_off_the_permission_card(cx, |view, item, _, cx| view.wheeled(item, true, -4., cx));
    }

    #[gpui_kit::test]
    fn a_picture_of_another_height_holds_off_the_permission_card(cx: &mut TestAppContext) {
        holds_off_the_permission_card(cx, |view, item, window, cx| {
            let before = view.visuals.drawn.get_mut(item).unwrap();
            before.height = 40.;
            let look = before.look;
            view.visual_drawn(item.clone(), look, Err("no"), window, cx)
        });
    }

    fn holds_off_the_permission_card(
        cx: &mut TestAppContext,
        moves: impl FnOnce(&mut Workspace, &ItemId, &mut Window, &mut Context<Workspace>),
    ) {
        let (owner, mut cx, items, _dirs) = chat(cx, 1);
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                view.run_visual(items[0].clone(), true, window, cx);
                let open = view.open.as_mut().unwrap();
                open.running = Some("key".into());
                open.permission = Some(Permission {
                    request_id: "1".into(),
                    title: "Run it".into(),
                    options: Vec::new(),
                    hook: Vec::new(),
                });
            })
        });
        draw(&mut cx);
        // Only what `moves` does may hold the card off.
        cx.executor().advance_clock(super::super::UNREAD);
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                assert!(!view.rows_just_moved(cx));
                moves(view, &items[0], window, cx)
            })
        });
        draw(&mut cx);
        let waits = |app: &App| owner.read(app).open.as_ref().unwrap().permission.is_some();
        cx.update(|window, app| {
            window.click("permission-cancel", app);
            assert!(waits(app));
        });
        cx.executor().advance_clock(super::super::UNREAD);
        cx.update(|window, app| {
            window.click("permission-cancel", app);
            assert!(!waits(app));
        });
    }

    #[gpui_kit::test]
    fn no_page_runs_under_the_details_card_or_the_quit_hint(cx: &mut TestAppContext) {
        let (owner, mut cx, _items, _dirs) = chat(cx, 6);
        cx.simulate_resize(sized(px(900.), px(700.)));
        cx.update(|_, app| {
            owner.update(app, |view, cx| {
                view.details_over_chat = true;
                cx.notify();
            })
        });
        draw(&mut cx);
        // A visual's bit that the card lies over.
        let (item, at) = cx.update(|window, app| {
            let card = window.find("details-card").bounds();
            let under = (owner.read(app).visuals.inline.hitboxes.iter())
                .map(|(item, visual)| (item.clone(), visual.bounds.intersect(&card)))
                .find(|(_, both)| both.size.height > px(4.) && both.size.width > px(4.));
            let (item, both) = under.expect("the card lies over a visual");
            (item, both.center())
        });
        move_to(&mut cx, at);
        // The card's own hitbox is in between.
        cx.update(|window, app| assert!(!owner.read(app).under_pointer(&item, window)));
        wait(&mut cx, DWELL);
        assert!(live(&mut cx, &owner).is_empty());
        cx.update(|window, app| assert!(owner.read(app).inline_covered(None, window, app)));

        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                view.details_over_chat = false;
                cx.notify();
            });
            window.render_frame(app);
            assert!(!owner.read(app).inline_covered(None, window, app));
            owner.update(app, |view, cx| view.quit_asked(Some(false), window, cx));
            assert!(owner.read(app).inline_covered(None, window, app));
        });
    }

    #[gpui_kit::test]
    fn a_hover_ends_no_page_the_user_worked_in(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 3);
        let at: Vec<Point<Pixels>> = (items.iter())
            .map(|item| visual_bounds(&mut cx, item).center())
            .collect();
        for &point in &at[..2] {
            move_to(&mut cx, point);
            cx.simulate_click(point, Modifiers::default());
            draw(&mut cx);
        }
        // With no page in the store they stopped; a stopped one holds nothing.
        cx.update(|_, app| {
            owner.update(app, |view, cx| {
                for live in &mut view.visuals.inline.pages {
                    live.run.stopped = None;
                }
                for item in &items {
                    view.remeasure_visual(item);
                }
                cx.notify();
            })
        });
        draw(&mut cx);
        let at: Vec<Point<Pixels>> = (items.iter())
            .map(|item| visual_bounds(&mut cx, item).center())
            .collect();
        move_to(&mut cx, at[2]);
        cx.update(|_, app| assert!(owner.read(app).visuals.inline.pointed.is_some()));
        wait(&mut cx, DWELL);
        assert_eq!(live(&mut cx, &owner), [items[0].clone(), items[1].clone()]);
        // A click may.
        cx.simulate_click(at[2], Modifiers::default());
        draw(&mut cx);
        assert_eq!(live(&mut cx, &owner), [items[1].clone(), items[2].clone()]);
    }

    #[gpui_kit::test]
    fn a_page_without_the_keys_cannot_move_them(cx: &mut TestAppContext) {
        let (owner, mut cx, items, _dirs) = chat(cx, 1);
        cx.update(|window, app| {
            let handle = owner.read(app).visuals.inline.handle(&items[0], app);
            handle.focus(window, app);
        });
        draw(&mut cx);
        // The keys are on the row, not in the page.
        cx.update(|window, app| {
            owner.update(app, |view, cx| {
                view.page_escape(&items[0], window, cx);
                view.apply_app_step(&items[0], McpAppStep::Close, window, cx);
            })
        });
        draw(&mut cx);
        assert_eq!(live(&mut cx, &owner), [items[0].clone()]);
        cx.update(|window, app| {
            let handle = owner.read(app).visuals.inline.handle(&items[0], app);
            assert!(handle.is_focused(window));
        });
    }

    #[gpui_kit::test]
    fn a_toast_hides_only_a_page_it_lies_on(cx: &mut TestAppContext) {
        let (owner, mut cx, _items, _dirs) = chat(cx, 1);
        cx.update(|_, app| {
            owner.update(app, |view, cx| {
                view.notice = Some("Couldn't link it: no".into());
                cx.notify();
            })
        });
        draw(&mut cx);
        cx.update(|window, app| {
            let wide = window.viewport_size().width;
            let page = |x| Bounds::new(point(x, px(90.)), sized(px(150.), px(100.)));
            let view = owner.read(app);
            assert!(view.inline_covered(Some(page(wide - px(200.))), window, app));
            assert!(!view.inline_covered(Some(page(px(0.))), window, app));
        });
    }
}
