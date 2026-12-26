//! "Perihelion Wrapped 2026": a short story about the year with the agents,
//! after T3 Code's `WrappedPage.tsx` and `WrappedStory.tsx` (MIT). It covers the
//! window as the media viewer does, in a dialog that keeps the keyboard.

mod card;

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    WindowExt as _, dialog::DialogEntrance, dialog::DialogId, tooltip::Tooltip,
};
use gpui_kit::{
    Animation, AnimationExt as _, ClipboardItem, FocusHandle, Global, HighlightStyle, Hsla, Image,
    ImageFormat, KeyDownEvent, StyledText, Task, anchored, point, relative,
};
use perihelion_engine::{
    UsageProvider, WRAPPED_MIN_PROMPTS, WrappedChart, WrappedReport, WrappedSlide, WrappedSlideId,
    wrapped_slides,
};

use header::icon_button;

/// How long a slide stays before the next one, unless paused.
const SLIDE_TIME: Duration = Duration::from_secs(8);

/// Whether the gift has its dot, asked once per run.
#[derive(Default)]
struct Dot(Option<bool>);
impl Global for Dot {}

enum Phase {
    Start {
        tried: bool,
    },
    Playing {
        slides: Rc<[WrappedSlide]>,
        at: usize,
        /// Counts slides shown, so each one animates anew.
        run: usize,
        paused: bool,
    },
}

pub(super) struct Story {
    engine: Engine,
    workspace: WeakEntity<Workspace>,
    focus: FocusHandle,
    report: Option<Result<std::sync::Arc<WrappedReport>, String>>,
    /// Agents whose histories Usage has not asked about yet.
    unasked: Vec<UsageProvider>,
    phase: Phase,
    /// The card's frame is the dark one.
    dark: bool,
    card: Option<Result<std::sync::Arc<Vec<u8>>, String>>,
    /// What the last copy or save came to.
    status: Option<&'static str>,
    load: Task<()>,
    timer: Task<()>,
    draw: Task<()>,
    dialog: Option<DialogId>,
}

impl Workspace {
    /// Opens the story over everything.
    pub(super) fn open_wrapped(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Story> {
        cx.default_global::<Dot>().0 = Some(false);
        let engine = self.engine.clone();
        let unasked = engine
            .settings()
            .map(|settings| settings.usage.unasked(&self.agents))
            .unwrap_or_default();
        let workspace = cx.entity().downgrade();
        let dark = cx.theme().is_dark();
        let story = cx.new(|cx| {
            let mut story = Story {
                engine,
                workspace,
                focus: cx.focus_handle(),
                report: None,
                unasked,
                phase: Phase::Start { tried: false },
                dark,
                card: None,
                status: None,
                load: Task::ready(()),
                timer: Task::ready(()),
                draw: Task::ready(()),
                dialog: None,
            };
            story.read(cx);
            story
        });
        let (shown, focus) = (story.clone(), story.read(cx).focus.clone());
        let id = window.open_dialog(cx, move |dialog, _, _| {
            // The surface has no size: the story draws over the window itself, as its footer.
            dialog
                .title("Wrapped 2026")
                .w(px(0.))
                .p_0()
                .border_0()
                .bg(gpui_kit::transparent_black())
                .shadow_none()
                .overlay(false)
                .overlay_closable(false)
                .close_button(false)
                .entrance(DialogEntrance::None)
                .footer(
                    anchored()
                        .position(point(px(0.), px(0.)))
                        .child(shown.clone()),
                )
        });
        story.update(cx, |story, _| story.dialog = Some(id));
        window.defer(cx, move |window, cx| window.focus(&focus, cx));
        cx.notify();
        story
    }

    /// The gift in the sidebar's footer, with a dot until the story was opened.
    pub(super) fn wrapped_gift(&self, cx: &mut Context<Self>) -> AnyElement {
        let dot = match cx.default_global::<Dot>().0 {
            Some(dot) => dot,
            // shortcut: a first year that begins while the app runs gets its dot at the next
            // start; ask again on reload if that matters.
            None => {
                let dot = self.engine.wrapped_unopened();
                cx.default_global::<Dot>().0 = Some(dot);
                dot
            }
        };
        div()
            .relative()
            .child(
                icon_button("open-wrapped", IconName::Gift)
                    .size_8()
                    .accessibility_label("Wrapped 2026")
                    .tooltip("Wrapped 2026")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_wrapped(window, cx);
                    })),
            )
            .when(dot, |gift| {
                gift.child(
                    div()
                        .id("wrapped-dot")
                        .test_support()
                        .absolute()
                        .top(px(4.))
                        .right(px(4.))
                        .size(px(8.))
                        .rounded_full()
                        .bg(cx.theme().primary),
                )
            })
            .into_any_element()
    }
}

impl Story {
    /// Counts the year off the UI thread.
    fn read(&mut self, cx: &mut Context<Self>) {
        self.report = None;
        let engine = self.engine.clone();
        self.load = cx.spawn(async move |this, cx| {
            let report = cx
                .background_spawn(async move {
                    let _ = engine.mark_wrapped_opened();
                    engine.wrapped().map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.report = Some(report);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn answer_usage(&mut self, allow: bool, window: &mut Window, cx: &mut Context<Self>) {
        let unasked = std::mem::take(&mut self.unasked);
        let saved = self.engine.update_usage_settings(|usage| {
            for provider in unasked {
                usage.access.insert(provider.id().into(), allow);
            }
        });
        let _ = self.workspace.update(cx, |workspace, cx| {
            if let Err(error) = &saved {
                workspace.fail("Couldn't save usage settings", error);
            }
            let _ = workspace.sync_usage_access(cx);
        });
        window.focus(&self.focus, cx);
        self.read(cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            self.timer = Task::ready(());
            window.close_dialog_by_id(id, cx);
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(report)) = &self.report else {
            return;
        };
        if report.prompts < WRAPPED_MIN_PROMPTS {
            self.phase = Phase::Start { tried: true };
        } else {
            self.phase = Phase::Playing {
                slides: wrapped_slides(report).into(),
                at: 0,
                run: 1,
                paused: cx.reduce_motion(),
            };
            self.shown(cx);
        }
        cx.notify();
    }

    /// Shows slide `to`, or the nearest there is.
    fn go(&mut self, to: isize, cx: &mut Context<Self>) {
        let Phase::Playing {
            slides, at, run, ..
        } = &mut self.phase
        else {
            return;
        };
        let to = to.clamp(0, slides.len() as isize - 1) as usize;
        if to != *at {
            *at = to;
            *run += 1;
            self.shown(cx);
            cx.notify();
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Phase::Playing { at, .. } = &self.phase {
            self.go(*at as isize + by, cx);
        }
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        if let Phase::Playing { paused, .. } = &mut self.phase {
            *paused = !*paused;
            self.shown(cx);
            cx.notify();
        }
    }

    /// Times the slide on show, and draws the card when it is the last.
    fn shown(&mut self, cx: &mut Context<Self>) {
        let Phase::Playing {
            slides, at, paused, ..
        } = &self.phase
        else {
            return;
        };
        let (at, last) = (*at, *at + 1 == slides.len());
        self.status = None;
        self.timer = if *paused || last {
            Task::ready(())
        } else {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SLIDE_TIME).await;
                let _ = this.update(cx, |this, cx| this.go(at as isize + 1, cx));
            })
        };
        if last && self.card.is_none() {
            self.draw_card(cx);
        }
    }

    fn draw_card(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(report)) = &self.report else {
            return;
        };
        let report = report.clone();
        let (theme, palette) = theme::of_mode(self.dark, cx);
        let colors = card::Colors::of(&theme, &palette);
        self.card = None;
        self.draw = cx.spawn(async move |this, cx| {
            let drawn = cx
                .background_spawn(async move { card::png(&report, &colors) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.card = Some(drawn);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(png)) = &self.card else { return };
        let image = Image::from_bytes(ImageFormat::Png, png.to_vec());
        cx.write_to_clipboard(ClipboardItem::new_image(&image));
        self.status = Some("Copied");
        cx.notify();
    }

    /// Saves the card where the user says.
    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(png)) = &self.card else { return };
        let png = png.clone();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let folder = home
            .map(|home| home.join("Downloads"))
            .filter(|folder| folder.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let chosen = cx.prompt_for_new_path(&folder, Some("perihelion-wrapped-2026.png"));
        cx.spawn(async move |this, cx| {
            let written = match chosen.await {
                Ok(Ok(Some(target))) => cx
                    .background_spawn(async move { std::fs::write(target, &*png) })
                    .await
                    .is_ok(),
                Ok(Err(_)) => false,
                _ => return,
            };
            let _ = this.update(cx, |this, cx| {
                this.status = Some(if written { "Saved" } else { "Failed" });
                cx.notify();
            });
        })
        .detach();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let held = &event.keystroke.modifiers;
        if held.control || held.platform || held.alt {
            return;
        }
        let playing = matches!(self.phase, Phase::Playing { .. });
        match event.keystroke.key.as_str() {
            "right" | "space" if playing => self.step(1, cx),
            "left" if playing => self.step(-1, cx),
            "enter" if !playing && self.focus.is_focused(window) => self.start(cx),
            _ => return,
        }
        // A control the pointer left focused would take the next key for itself.
        window.focus(&self.focus, cx);
        cx.stop_propagation();
    }

    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        Button::new(id)
            .small()
            .label(label)
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus, cx);
                run(this, window, cx);
            }))
    }

    fn render_start(&self, tried: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let reading = self.report.is_none();
        let too_few = tried
            && matches!(&self.report, Some(Ok(report)) if report.prompts < WRAPPED_MIN_PROMPTS);
        let failed = match &self.report {
            Some(Err(error)) => Some(error.clone()),
            _ => None,
        };
        let question = (!self.unasked.is_empty()).then(|| {
            let agents: Vec<&str> = self.unasked.iter().map(|p| p.label()).collect();
            v_flex()
                .id("wrapped-usage-question")
                .max_w(px(520.))
                .gap_2()
                .p_4()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .bg(theme::palette(cx).surface)
                .text_sm()
                .child(div().font_semibold().child("Show agent usage?"))
                .child(div().text_color(muted).child(format!(
                    "Perihelion reads token counts from each agent, system-wide: {}. Change \
                     this later in Settings → Providers.",
                    agents.join(", ")
                )))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            self.button("wrapped-deny", "Don't allow", cx, |this, w, cx| {
                                this.answer_usage(false, w, cx)
                            })
                            .ghost(),
                        )
                        .child(
                            self.button("wrapped-allow", "Allow", cx, |this, w, cx| {
                                this.answer_usage(true, w, cx)
                            })
                            .primary(),
                        ),
                )
        });
        let title = if too_few {
            "Not enough prompts."
        } else {
            "Your year in Perihelion."
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_6()
            .px_8()
            .child(img(theme::logo_image(96.)).size(px(96.)))
            .child(div().text_size(px(44.)).font_bold().child(title))
            .children(failed.map(|error| div().text_color(cx.theme().danger).child(error)))
            .children(question)
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        self.button("wrapped-back", "Back", cx, |this, w, cx| this.close(w, cx))
                            .ghost(),
                    )
                    .when(!too_few, |row| {
                        let label = if reading {
                            "Reading your year…"
                        } else {
                            "Start"
                        };
                        row.child(
                            self.button("wrapped-start", label, cx, |this, _, cx| this.start(cx))
                                .primary()
                                .disabled(
                                    reading || self.report.as_ref().is_some_and(|r| r.is_err()),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_finale(&self, slide: &WrappedSlide, cx: &mut Context<Self>) -> AnyElement {
        let picture = match &self.card {
            Some(Ok(png)) => img(std::sync::Arc::new(Image::from_bytes(
                ImageFormat::Png,
                png.to_vec(),
            )))
            .size_full()
            .into_any_element(),
            Some(Err(error)) => div()
                .text_color(cx.theme().danger)
                .child(error.clone())
                .into_any_element(),
            None => Spinner::new().into_any_element(),
        };
        let ready = matches!(self.card, Some(Ok(_)));
        let dark = self.dark;
        let frame = |id, label, wants: bool, cx: &mut Context<Self>| {
            self.button(id, label, cx, move |this, _, cx| {
                if this.dark != wants {
                    this.dark = wants;
                    this.draw_card(cx);
                }
            })
            .ghost()
            .selected(dark == wants)
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .gap_3()
            .px_8()
            .child(
                div()
                    .id("wrapped-card")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(picture),
            )
            .child(div().text_xl().font_bold().child(slide.sentence()))
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_2()
                    .child(frame("wrapped-frame-dark", "Dark", true, cx))
                    .child(frame("wrapped-frame-light", "Light", false, cx))
                    .child(
                        self.button("wrapped-copy", "Copy image", cx, |this, _, cx| {
                            this.copy(cx)
                        })
                        .disabled(!ready),
                    )
                    .child(
                        self.button("wrapped-save", "Save image…", cx, |this, _, cx| {
                            this.save(cx)
                        })
                        .primary()
                        .disabled(!ready),
                    )
                    .children(self.status.map(|status| {
                        div()
                            .id("wrapped-status")
                            .self_center()
                            .text_sm()
                            .child(status)
                    })),
            )
            .into_any_element()
    }

    fn render_chart(&self, chart: &WrappedChart, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (theme, palette) = (cx.theme(), theme::palette(cx));
        let colors = card::family_colors(theme, &palette);
        let (ink, muted, accent) = (theme.foreground, theme.muted_foreground, palette.accent);
        let ends = |from: &str, to: &str| {
            h_flex()
                .justify_between()
                .pt_2()
                .text_xs()
                .text_color(muted)
                .child(from.to_owned())
                .child(to.to_owned())
        };
        let hint = |id: (&'static str, usize), text: &str| {
            let text = SharedString::from(text.to_owned());
            div().id(id).when(!text.is_empty(), |cell| {
                cell.tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            })
        };
        let chart = match chart {
            WrappedChart::None => return None,
            WrappedChart::Columns { columns, from, to } => {
                let gap = match columns.len() {
                    ..60 => px(3.),
                    60..150 => px(1.),
                    _ => px(0.),
                };
                v_flex()
                    .child(
                        h_flex()
                            .h(px(240.))
                            .items_end()
                            .gap(gap)
                            .border_b_2()
                            .border_color(ink)
                            .children(columns.iter().enumerate().map(|(at, column)| {
                                let other: Hsla = if column.hot { accent } else { ink };
                                hint(("wrapped-column", at), &column.hint)
                                    .flex_1()
                                    .min_w(px(1.))
                                    .h_full()
                                    .flex()
                                    .flex_col_reverse()
                                    .children(column.parts.iter().map(|(family, share)| {
                                        div()
                                            .w_full()
                                            .flex_none()
                                            .h(relative(*share))
                                            .rounded_t(px(2.))
                                            .bg(card::family_color(*family, &colors, other))
                                    }))
                            })),
                    )
                    .child(ends(from, to))
            }
            WrappedChart::Bars(bars) => v_flex().gap_2().children(bars.iter().map(|bar| {
                h_flex()
                    .gap_3()
                    .items_center()
                    .text_sm()
                    .child(
                        div()
                            .w(px(220.))
                            .flex_none()
                            .truncate()
                            .child(bar.label.clone()),
                    )
                    .child(
                        div().flex_1().h(px(22.)).child(
                            div()
                                .h_full()
                                .w(relative(bar.share.max(0.01)))
                                .rounded_md()
                                .bg(card::family_color(bar.family, &colors, accent)),
                        ),
                    )
                    .child(
                        div()
                            .w(px(130.))
                            .flex_none()
                            .text_color(muted)
                            .child(bar.value.clone()),
                    )
            })),
            WrappedChart::Lanes { lanes, from, to } => {
                let mut run = 0;
                let lanes: Vec<AnyElement> = lanes
                    .iter()
                    .take(12)
                    .map(|lane| {
                        div()
                            .relative()
                            .w_full()
                            .h(px(14.))
                            .children(lane.iter().map(|(start, end, text)| {
                                run += 1;
                                hint(("wrapped-run", run), text)
                                    .absolute()
                                    .top_0()
                                    .h_full()
                                    .left(relative(*start))
                                    .w(relative((end - start).max(0.004)))
                                    .rounded_full()
                                    .bg(accent)
                            }))
                            .into_any_element()
                    })
                    .collect();
                v_flex()
                    .child(v_flex().gap_2().children(lanes))
                    .child(ends(from, to))
            }
        };
        Some(chart.w_full().into_any_element())
    }

    fn render_slide(
        &self,
        slide: &WrappedSlide,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accent = theme::palette(cx).accent;
        let mut sentence = String::new();
        let mut marks = Vec::new();
        for (text, hot) in &slide.title {
            let from = sentence.len();
            sentence.push_str(text);
            if *hot {
                let style = HighlightStyle {
                    color: Some(accent),
                    ..Default::default()
                };
                marks.push((from..sentence.len(), style));
            }
        }
        let size = (width * 0.042).clamp(px(28.), px(56.));
        // Centred by margins of its own: a slide taller than the window scrolls from its top.
        let words = v_flex()
            .my_auto()
            .flex_none()
            .w_full()
            .gap_5()
            .px_8()
            .child(
                div()
                    .id("wrapped-title")
                    .test_support()
                    .w_full()
                    .text_size(size)
                    .line_height(relative(1.15))
                    .font_bold()
                    .child(StyledText::new(sentence).with_highlights(marks)),
            )
            .children(slide.line.clone().map(|line| {
                div()
                    .text_lg()
                    .text_color(cx.theme().muted_foreground)
                    .child(line)
            }))
            .children(self.render_chart(&slide.chart, cx))
            .when(!slide.legend.is_empty(), |story| {
                let colors = card::family_colors(cx.theme(), &theme::palette(cx));
                story.child(h_flex().flex_wrap().gap_4().text_sm().children(
                    slide.legend.iter().map(|family| {
                        let color = card::family_color(Some(*family), &colors, accent);
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().size(px(10.)).rounded_sm().bg(color))
                            .child(family.name())
                    }),
                ))
            })
            .children(slide.note.clone().map(|note| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note)
            }));
        v_flex()
            .id("wrapped-slide")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .max_w(px(920.))
            .overflow_y_scroll()
            .child(words)
            .into_any_element()
    }

    fn render_playing(&self, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let Phase::Playing {
            slides,
            at,
            run,
            paused,
        } = &self.phase
        else {
            return div().into_any_element();
        };
        let (at, run, paused, slides) = (*at, *run, *paused, slides.clone());
        let (ink, accent) = (cx.theme().foreground, theme::palette(cx).accent);
        let still = cx.reduce_motion();
        let last = at + 1 == slides.len();
        let progress = h_flex()
            .id("wrapped-progress")
            .w_full()
            .gap_1()
            .px_4()
            .children((0..slides.len()).map(|ix| {
                let track = div()
                    .flex_1()
                    .h(px(3.))
                    .rounded_full()
                    .bg(ink.opacity(0.18));
                let fill = div().h_full().rounded_full().bg(accent);
                if ix < at || (ix == at && (paused || last)) {
                    track.child(fill.w_full())
                } else if ix == at {
                    track.child(fill.with_animation(
                        ("wrapped-progress-fill", run),
                        Animation::new(SLIDE_TIME),
                        |fill, t| fill.w(relative(t)),
                    ))
                } else {
                    track
                }
            }));
        let slide = &slides[at];
        let body = if slide.id == WrappedSlideId::Finale {
            self.render_finale(slide, cx)
        } else {
            self.render_slide(slide, width, cx)
        };
        let body = v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .child(body);
        let transport = h_flex()
            .justify_center()
            .gap_2()
            .pb_5()
            .pt_3()
            .child(
                self.button("wrapped-previous", "Back", cx, move |this, w, cx| {
                    if at == 0 {
                        this.close(w, cx);
                    } else {
                        this.step(-1, cx);
                    }
                }),
            )
            .when(!last, |row| {
                let label = if paused { "Play" } else { "Pause" };
                row.child(self.button("wrapped-pause", label, cx, |this, _, cx| this.pause(cx)))
                    .child(
                        self.button("wrapped-next", "Next", cx, |this, _, cx| this.step(1, cx))
                            .primary(),
                    )
            })
            .when(last, |row| {
                row.child(self.button("wrapped-replay", "Replay", cx, |this, _, cx| {
                    if let Phase::Playing { paused, .. } = &mut this.phase {
                        *paused = cx.reduce_motion();
                    }
                    this.go(0, cx);
                }))
                .child(self.button(
                    "wrapped-close",
                    "Close",
                    cx,
                    |this, w, cx| this.close(w, cx),
                ))
            });
        v_flex()
            .size_full()
            .items_center()
            .pt_3()
            .child(progress)
            .child(
                h_flex()
                    .w_full()
                    .justify_center()
                    .items_center()
                    .gap_2()
                    .pt_3()
                    .text_sm()
                    .font_medium()
                    .text_color(cx.theme().muted_foreground)
                    .child(img(theme::logo_image(18.)).size(px(18.)))
                    .child("Perihelion Wrapped 2026"),
            )
            .map(|story| {
                if still {
                    story.child(body)
                } else {
                    story.child(body.with_animation(
                        ("wrapped-enter", run),
                        Animation::new(Duration::from_millis(280)),
                        |body, t| body.opacity(t),
                    ))
                }
            })
            .child(transport)
            .into_any_element()
    }
}

/// The app's space motif: an orbit round the mark's corner, its planet a step on with each
/// slide, among a few stars.
fn sky(step: f32, width: Pixels, height: Pixels, cx: &App) -> AnyElement {
    let ink = cx.theme().foreground;
    let accent = theme::palette(cx).accent;
    // Small enough that the planet never crosses a slide's words.
    let radius = width.min(height) * 0.34;
    let (cx_, cy_) = (width, height);
    // Fixed places: the same sky every time.
    let stars = (1..48_u32).map(|n| {
        let at = |seed: u32| (n.wrapping_mul(seed) % 997) as f32 / 997.;
        let size = px(1. + (n % 3) as f32);
        div()
            .absolute()
            .left(width * at(613))
            .top(height * at(389))
            .size(size)
            .rounded_full()
            .bg(ink.opacity(0.1 + 0.2 * at(211)))
    });
    let angle = std::f32::consts::PI * (1.05 + 0.4 * step);
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .children(stars)
        .child(
            div()
                .absolute()
                .left(cx_ - radius)
                .top(cy_ - radius)
                .size(radius * 2.)
                .rounded_full()
                .border_1()
                .border_color(ink.opacity(0.12)),
        )
        .child(
            div()
                .absolute()
                .left(cx_ + radius * angle.cos() - px(7.))
                .top(cy_ + radius * angle.sin() - px(7.))
                .size(px(14.))
                .rounded_full()
                .bg(accent),
        )
        .into_any_element()
}

impl Render for Story {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = window.viewport_size();
        let (step, body) = match &self.phase {
            Phase::Start { tried } => (0., self.render_start(*tried, cx)),
            Phase::Playing { slides, at, .. } => (
                *at as f32 / (slides.len().max(2) - 1) as f32,
                self.render_playing(size.width, cx),
            ),
        };
        div()
            .id("wrapped")
            .test_support()
            .track_focus(&self.focus)
            .key_context("Wrapped")
            .on_key_down(cx.listener(Self::key))
            .occlude()
            .relative()
            .w(size.width)
            .h(size.height)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(sky(step, size.width, size.height, cx))
            .child(div().relative().size_full().child(body))
    }
}

#[cfg(test)]
mod tests;
