//! The terminal drawer under the chat as T3 Code sizes it: at least 180 px, at
//! most three quarters of the window, each chat at its own height. And what the
//! terminal area shows while it has no shell.

use super::right_panel::Surface;
use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::resizable::ResizablePanelEvent;

const MIN_H: f32 = 180.;
const DEFAULT_H: f32 = 280.;
const MAX_SHARE: f32 = 0.75;
const KEY: &str = "terminal_heights";

#[derive(Default)]
pub(super) struct TerminalHeights {
    saved: HashMap<ThreadId, f32>,
    /// The chat whose height the drawer was last given, and that height.
    given: Option<(ThreadId, Pixels)>,
}

impl TerminalHeights {
    pub(super) fn load(engine: &Engine) -> Self {
        let saved = engine.store().get_setting(KEY).ok().flatten();
        let saved: HashMap<ThreadId, f32> = saved
            .and_then(|saved| serde_json::from_str(&saved).ok())
            .unwrap_or_default();
        Self { saved, given: None }
    }
}

/// The heights the drawer can be dragged between in `window`.
pub(super) fn height_range(window: &Window) -> std::ops::Range<Pixels> {
    let max = (window.viewport_size().height * MAX_SHARE).floor();
    px(MIN_H)..max.max(px(MIN_H))
}

impl Workspace {
    /// Keeps the height the user dragged the drawer to.
    pub(super) fn watch_terminal_height(rows: &Entity<ResizableState>, cx: &mut Context<Self>) {
        cx.subscribe(rows, |this, rows, _: &ResizablePanelEvent, cx| {
            let Some(open) = this.open.as_ref().filter(|_| this.terminal_open) else {
                return;
            };
            let thread = open.thread.id.clone();
            let Some(&height) = rows.read(cx).sizes().get(1) else {
                return;
            };
            // Else the height just given, clamped to this window, would replace the chosen one.
            let given = this.terminal_heights.given.as_ref();
            if height <= px(0.) || given.is_some_and(|given| *given == (thread.clone(), height)) {
                return;
            }
            this.terminal_heights.given = Some((thread.clone(), height));
            this.terminal_heights.saved.insert(thread, height.into());
            let saved = serde_json::to_string(&this.terminal_heights.saved).expect("plain map");
            if let Err(error) = this.engine.store().set_setting(KEY, &saved) {
                this.fail("Couldn't remember the terminal's height", error);
            }
        })
        .detach();
    }

    /// The open chat's height; gives it to the drawer when another chat shows it.
    pub(super) fn terminal_height(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Pixels {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return px(DEFAULT_H);
        };
        let saved = self.terminal_heights.saved.get(&thread);
        let range = height_range(window);
        let height = px(saved.copied().unwrap_or(DEFAULT_H)).clamp(range.start, range.end);
        let given = self.terminal_heights.given.as_ref();
        if self.terminal_open && given.is_none_or(|(shown, _)| *shown != thread) {
            self.terminal_heights.given = Some((thread, height));
            // The panel can be sized only once this frame has laid it out.
            cx.defer_in(window, move |this, window, cx| {
                this.rows
                    .update(cx, |rows, cx| rows.resize_panel(1, height, window, cx));
                // What the kit made of it is not the user's choice either.
                let sized = this.rows.read(cx).sizes().get(1).copied();
                if let (Some(given), Some(sized)) = (&mut this.terminal_heights.given, sized) {
                    given.1 = sized;
                }
            });
        }
        height
    }

    /// The terminal area while it has no shell; `None` when it is not on screen.
    pub(super) fn render_no_terminal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Without a chat there is no folder to start a shell in.
        self.open.as_ref()?;
        if !self.terminal_open && self.surface() != Some(Surface::Terminal) {
            return None;
        }
        Some(
            v_flex()
                .id("no-terminal")
                .test_support()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .bg(theme::palette(cx).terminal)
                .child("No terminal sessions for this thread yet.")
                .child(
                    Button::new("no-terminal-new")
                        .outline()
                        .xsmall()
                        .label("New Terminal")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.add_terminal_tab(window, cx)),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn each_chat_keeps_the_height_of_its_drawer_within_its_limits(cx: &mut TestAppContext) {
        // Starts real shells.
        cx.executor().allow_parking();
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let step = |cx: &mut TestAppContext, act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
        };
        let open = |cx: &mut TestAppContext, ix: usize| {
            step(cx, &|window, app| {
                owner.update(app, |view, cx| {
                    view.open_thread(&ids[ix], window, cx);
                    if !view.terminal_open {
                        view.toggle_terminal(window, cx);
                    }
                });
            });
        };
        let drag_to = |cx: &mut TestAppContext, height: f32| {
            step(cx, &|window, app| {
                let rows = owner.read(app).rows.clone();
                rows.update(app, |rows, cx| rows.resize_panel(1, px(height), window, cx));
            });
        };
        let height =
            |cx: &mut TestAppContext| cx.read(|app| owner.read(app).rows.read(app).sizes()[1]);
        let max = cx
            .update_window(window, |_, window, _| height_range(window).end)
            .unwrap();

        open(cx, 0);
        assert_eq!(height(cx), px(DEFAULT_H));
        drag_to(cx, 100.);
        assert_eq!(height(cx), px(MIN_H));
        drag_to(cx, 5000.);
        assert!(height(cx) <= max, "{:?} over {max:?}", height(cx));
        drag_to(cx, 320.);
        open(cx, 1);
        assert_eq!(height(cx), px(DEFAULT_H), "a chat of its own");
        open(cx, 0);
        assert_eq!(height(cx), px(320.));
        cx.read(|app| {
            let kept = TerminalHeights::load(&owner.read(app).engine);
            assert_eq!(kept.saved.get(&ids[0]), Some(&320.));
        });

        // A drawer that was hidden comes back at the height of the chat on screen.
        let toggle = |cx: &mut TestAppContext| {
            step(cx, &|window, app| {
                owner.update(app, |view, cx| view.toggle_terminal(window, cx));
            });
        };
        toggle(cx);
        step(cx, &|window, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[1], window, cx));
        });
        toggle(cx);
        assert_eq!(height(cx), px(DEFAULT_H));
        cx.read(|app| {
            let kept = TerminalHeights::load(&owner.read(app).engine);
            assert_eq!(kept.saved.get(&ids[0]), Some(&320.));
        });

        // With its shells gone, the area says so and starts one.
        step(cx, &|window, app| {
            owner.update(app, |view, cx| {
                view.terminals.clear();
                cx.notify();
            });
            window.render_frame(app);
            window.click("no-terminal-new", app);
        });
        cx.read(|app| assert!(owner.read(app).active_terminal_view().is_some()));

        // With no chat left, the drawer offers nothing.
        step(cx, &|window, app| {
            owner.update(app, |view, cx| {
                view.terminals.clear();
                view.open = None;
                assert!(view.render_no_terminal(cx).is_none());
            });
            window.render_frame(app);
        });
    }
}
