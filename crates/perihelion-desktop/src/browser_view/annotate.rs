//! "Annotate preview", as T3 Code's: one session on the page of a tab of the user's own, to
//! pick elements, mark regions, draw, try styles and comment. The page script
//! (`annotate.js`) marks things on the page; the tools, the comment and the style fields are
//! here, outside it, so nothing the user writes passes through the page. Nothing is sent:
//! what is attached waits in the chat's draft.

use std::{collections::BTreeMap, io::Cursor, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    self as edit, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    AnnotationSession, AnnotationStyle, AnnotationTool, MAX_ANNOTATION_REPLY, annotation_counts,
};

use super::{BrowserEvent, BrowserView, PageMessage, Phase, element_context, native_js};
use crate::dictate_box;
use crate::motion::Button;

const SCRIPT: &str = include_str!("annotate.js");
const CAPTURE_FAILED: &str = "Couldn't capture the annotation. Try again.";
const PAGE_HIDDEN: &str =
    "Couldn't capture the annotation: something covers the page. Close that, then attach again.";
const START_FAILED: &str = "Couldn't annotate this page. Reload it and try again.";
const CAPTURE_LIMIT: Duration = Duration::from_secs(10);

/// A session on `page`.
pub(super) struct Annotating {
    session: AnnotationSession,
    pub(super) page: url::Url,
    comment: Entity<TextareaState>,
    /// The typed styles; the others are picked from a menu.
    fields: Vec<(AnnotationStyle, Entity<InputState>)>,
    /// What the fields were filled with: only another value is applied.
    filled: BTreeMap<AnnotationStyle, String>,
    refill: bool,
    styles_open: bool,
    /// Width and height keep their ratio.
    locked: bool,
    pub(super) collecting: bool,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn png(tiff: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory_with_format(tiff, image::ImageFormat::Tiff).ok()?;
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// The other side of a locked width and height, keeping the ratio of `filled`.
fn locked_side(
    filled: &BTreeMap<AnnotationStyle, String>,
    style: AnnotationStyle,
    typed: &str,
) -> Option<(AnnotationStyle, String)> {
    let other = match style {
        AnnotationStyle::Width => AnnotationStyle::Height,
        AnnotationStyle::Height => AnnotationStyle::Width,
        _ => return None,
    };
    let number = |style| filled.get(&style)?.parse::<f64>().ok().filter(|n| *n > 0.);
    let (before, beside) = (number(style)?, number(other)?);
    let typed: f64 = typed.trim().trim_end_matches("px").parse().ok()?;
    let value = (typed * beside / before).round().max(1.);
    Some((other, format!("{value:.0}")))
}

impl BrowserView {
    /// The page a session may start on: any page of a tab of the user's own, as it shows.
    fn annotatable_page(&self, cx: &gpui_kit::App) -> Option<url::Url> {
        let shows = self.agent.is_none()
            && self.shown
            && !self.loading
            && self.phase == Phase::Showing
            && self.failure.is_none()
            && !self.visual_review.comparing;
        if !shows {
            return None;
        }
        element_context::current_page(self.page.as_ref()?.read(cx).raw())
    }

    /// Calls the session's page script; every argument is always given.
    fn annotation_script(
        &self,
        op: &str,
        [seen, tool, property, value]: [&str; 4],
        cx: &gpui_kit::App,
        result: impl Fn(Option<String>) + 'static,
    ) {
        let (Some(native), Some(annotating)) = (&self.page, &self.annotating) else {
            return;
        };
        let color = super::record::primary_css(cx);
        native_js::call_long(
            native.read(cx).raw(),
            MAX_ANNOTATION_REPLY,
            SCRIPT,
            &[
                ("op", op),
                ("token", annotating.session.token()),
                ("seen", seen),
                ("tool", tool),
                ("property", property),
                ("value", value),
                ("color", &color),
            ],
            result,
        );
    }

    pub(super) fn end_annotation(&mut self, cx: &mut Context<Self>) {
        self.annotation_task = Task::ready(());
        if self.annotating.is_none() {
            return;
        }
        self.annotation_script("end", [""; 4], cx, |_| {});
        if let Some(ended) = self.annotating.take() {
            dictate_box::close(ended.comment.entity_id(), cx);
            // Its picture was being taken with the page's secrets hidden.
            if ended.collecting {
                self.redress(cx);
            }
        }
        cx.notify();
    }

    /// The toolbar's "Annotate preview".
    pub(super) fn annotate_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let active = self.annotating.is_some();
        let usable = active || self.annotatable_page(cx).is_some();
        Some(
            Button::new("browser-annotate")
                .ghost()
                .xsmall()
                .icon(IconName::MousePointerClick)
                .toggled(active)
                .accessibility_label(if active {
                    "Cancel annotation"
                } else {
                    "Annotate preview"
                })
                .tooltip(if active {
                    "Cancel annotation (Esc)"
                } else {
                    "Annotate elements, regions, and drawings"
                })
                .disabled(!usable)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_annotation(window, cx))),
        )
    }

    /// Starts a session, or cancels the one running.
    fn toggle_annotation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.annotating.is_some() {
            return self.end_annotation(cx);
        }
        // Also ends an element pick: the page takes one of the two at a time.
        self.reset_element_pick(cx);
        let Some(page) = self.annotatable_page(cx) else {
            return;
        };
        self.start_annotation(page, window, cx);
        self.annotation_script("start", [""; 4], cx, |_| {});
        self.await_annotation(cx);
        // For the tool keys and Escape.
        if let Some(native) = &self.page {
            let _ = native.read(cx).raw().focus();
        }
    }

    /// The panel's side of a session on `page`.
    fn start_annotation(&mut self, page: url::Url, window: &mut Window, cx: &mut Context<Self>) {
        let comment = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .submit_on_enter(true)
                .placeholder("Describe the change…")
        });
        let mut subscriptions =
            vec![
                cx.subscribe_in(&comment, window, |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                        this.attach_annotation(cx);
                    }
                }),
            ];
        let mut fields = Vec::new();
        for style in AnnotationStyle::ALL {
            if style.choices().is_some() {
                continue;
            }
            let input = cx.new(|cx| InputState::new(window, cx));
            subscriptions.push(cx.subscribe_in(
                &input,
                window,
                move |this, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        let typed = input.read(cx).value().to_string();
                        this.apply_style(style, &typed, window, cx);
                    }
                },
            ));
            fields.push((style, input));
        }
        self.annotating = Some(Annotating {
            session: AnnotationSession::default(),
            page,
            comment,
            fields,
            filled: BTreeMap::new(),
            refill: false,
            styles_open: false,
            locked: true,
            collecting: false,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    /// Asks the page to answer when something of the session changes.
    fn await_annotation(&self, cx: &gpui_kit::App) {
        let Some(annotating) = &self.annotating else {
            return;
        };
        let (messages, token) = (self.messages.clone(), annotating.session.token().to_owned());
        let seen = annotating.session.revision().to_string();
        self.annotation_script("wait", [&seen, "", "", ""], cx, move |reply| {
            let token = token.clone();
            let _ = messages.try_send(PageMessage::Annotation { token, reply });
        });
    }

    /// The page answered a wait of the session `token`.
    pub(super) fn annotation_changed(
        &mut self,
        token: &str,
        reply: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(annotating) = (self.annotating.as_mut()).filter(|a| a.session.token() == token)
        else {
            return;
        };
        let session = &mut annotating.session;
        let (started, styles) = (session.revision() > 0, session.status().styles.clone());
        if !session.accept(reply.as_deref()) {
            if !started && reply.is_none() {
                cx.emit(BrowserEvent::Failed(START_FAILED));
            }
            return self.end_annotation(cx);
        }
        annotating.refill |= annotating.session.status().styles != styles;
        cx.notify();
        self.await_annotation(cx);
    }

    fn set_annotation_tool(&mut self, tool: AnnotationTool, cx: &mut Context<Self>) {
        self.annotation_script("tool", ["", tool.name(), "", ""], cx, |_| {});
    }

    fn apply_style(
        &mut self,
        style: AnnotationStyle,
        typed: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(annotating) = &mut self.annotating else {
            return;
        };
        if annotating.filled.get(&style).map(String::as_str) == Some(typed) {
            return;
        }
        let Some(value) = style.value(typed) else {
            return;
        };
        let beside = locked_side(&annotating.filled, style, typed).filter(|_| annotating.locked);
        annotating.filled.insert(style, typed.to_owned());
        let mut changes = vec![(style, value)];
        if let Some((other, typed)) = beside
            && let Some(value) = other.value(&typed)
        {
            if let Some((_, input)) = annotating.fields.iter().find(|(style, _)| *style == other) {
                input.update(cx, |input, cx| input.set_value(typed.clone(), window, cx));
            }
            annotating.filled.insert(other, typed);
            changes.push((other, value));
        }
        for (style, value) in changes {
            self.annotation_script("style", ["", "", style.css(), &value], cx, |_| {});
        }
    }

    /// "Attach": now, or once the words still being dictated are in.
    fn attach_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(annotating) = &self.annotating else {
            return;
        };
        if annotating.collecting || !annotating.session.status().marked() {
            return;
        }
        let of = annotating.comment.entity_id();
        let session = |this: &Self, _: &gpui_kit::App| {
            let annotating = this.annotating.as_ref()?;
            Some(annotating.session.token().to_owned())
        };
        dictate_box::send(of, self, cx, session, Self::collect_annotation);
    }

    /// Asks the page for what is marked.
    fn collect_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(annotating) = &mut self.annotating else {
            return;
        };
        if annotating.collecting || !annotating.session.status().marked() {
            return;
        }
        annotating.collecting = true;
        let (messages, token) = (self.messages.clone(), annotating.session.token().to_owned());
        self.annotation_script("collect", [""; 4], cx, move |reply| {
            let token = token.clone();
            let _ = messages.try_send(PageMessage::AnnotationCollected { token, reply });
        });
        cx.notify();
    }

    /// Pictures what the page handed over and gives both to the workspace.
    pub(super) fn annotation_collected(
        &mut self,
        token: &str,
        reply: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let page = self.annotatable_page(cx);
        let Some(annotating) = (self.annotating.as_ref()).filter(|a| a.session.token() == token)
        else {
            return;
        };
        let collected = page
            .filter(|page| *page == annotating.page)
            .and_then(|page| annotating.session.collected(reply.as_deref(), &page));
        let Some((annotation, area)) = collected else {
            return self.capture_failed(cx);
        };
        let comment = annotating.comment.read(cx).value().trim().to_owned();
        let page = annotating.page.clone();
        // Password and card fields are hidden in the picture, as in a recording.
        let (dressed, ready) = async_channel::bounded(1);
        if !self.dress(true, false, cx, move |ok| {
            let _ = dressed.try_send(ok);
        }) {
            return self.capture_failed(cx);
        }
        self.annotation_task = cx.spawn(async move |this, cx| {
            let timer = cx.background_executor().timer(CAPTURE_LIMIT);
            let pictured = async {
                if !ready.recv().await.unwrap_or(false) {
                    return None;
                }
                let (reply, data) = async_channel::bounded(1);
                this.update(cx, |this, cx| {
                    if let Some(native) = &this.page {
                        super::visual_review::capture(native.read(cx).raw(), page, area, reply);
                    }
                })
                .ok()?;
                data.recv().await.ok()?.ok()
            };
            let tiff = futures_lite::future::race(pictured, async {
                timer.await;
                None
            })
            .await;
            let png = match tiff {
                Some(tiff) => cx.background_spawn(async move { png(&tiff) }).await,
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                let Some(png) = png else {
                    return this.capture_failed(cx);
                };
                cx.emit(BrowserEvent::Annotation {
                    png,
                    annotation: Box::new(annotation),
                    comment,
                });
                this.end_annotation(cx);
            });
        });
    }

    /// Says so, and keeps what is marked and written for another try.
    fn capture_failed(&mut self, cx: &mut Context<Self>) {
        cx.emit(BrowserEvent::Failed(if self.shown {
            CAPTURE_FAILED
        } else {
            PAGE_HIDDEN
        }));
        if let Some(annotating) = &mut self.annotating {
            annotating.collecting = false;
        }
        self.redress(cx);
        cx.notify();
    }

    /// The session's tools, style fields and comment, above the page.
    pub(super) fn render_annotation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let annotating = self.annotating.as_mut()?;
        let status = annotating.session.status().clone();
        if std::mem::take(&mut annotating.refill) {
            annotating.filled = status.styles.clone().unwrap_or_default();
            for (style, input) in &annotating.fields {
                let value = annotating.filled.get(style).cloned().unwrap_or_default();
                input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
        }
        let annotating = self.annotating.as_ref()?;
        let tools = AnnotationTool::ALL.map(|tool| {
            Button::new(("annotation-tool", tool as usize))
                .ghost()
                .xsmall()
                .label(tool.label())
                .toggled(status.tool == tool)
                .tooltip(tool.hint())
                .on_click(cx.listener(move |this, _, _, cx| this.set_annotation_tool(tool, cx)))
        });
        let said = match status.marked() {
            true => annotation_counts(status.elements, status.regions, status.drawings),
            false => "Mark something on the page. Nothing is sent by itself.".into(),
        };
        let muted = cx.theme().muted_foreground;
        let styles_open = annotating.styles_open && status.styles.is_some();
        let top = h_flex()
            .flex_wrap()
            .gap_1()
            .items_center()
            .children(tools)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(said),
            )
            .child(
                Button::new("annotation-styles")
                    .ghost()
                    .xsmall()
                    .label("Styles")
                    .toggled(styles_open)
                    .disabled(status.styles.is_none())
                    .tooltip("Try styles on the picked elements")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(annotating) = &mut this.annotating {
                            annotating.styles_open = !annotating.styles_open;
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("annotation-undo")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Undo2)
                    .accessibility_label("Undo")
                    .tooltip("Undo (⌘Z on the page)")
                    .disabled(!status.can_undo)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.annotation_script("undo", [""; 4], cx, |_| {});
                    })),
            )
            .child(
                Button::new("annotation-cancel")
                    .ghost()
                    .xsmall()
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| this.end_annotation(cx))),
            );
        let bottom = h_flex()
            .gap_2()
            .items_end()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Textarea::new(&annotating.comment).aria_label("Comment")),
            )
            .child(dictate_box::mic(&annotating.comment))
            .child(
                Button::new("annotation-attach")
                    .primary()
                    .xsmall()
                    .label(if annotating.collecting {
                        "Capturing…"
                    } else {
                        "Attach"
                    })
                    .tooltip("Attach annotation and screenshot (Enter)")
                    .disabled(annotating.collecting || !status.marked())
                    .on_click(cx.listener(|this, _, _, cx| this.attach_annotation(cx))),
            );
        Some(
            v_flex()
                .min_w_0()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .on_action(cx.listener(|this, _: &edit::Escape, _, cx| this.end_annotation(cx)))
                .child(top)
                .when(styles_open, |this| this.child(self.style_fields(cx)))
                .child(bottom)
                .into_any_element(),
        )
    }

    fn style_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(annotating) = &self.annotating else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let view = cx.weak_entity();
        let fields = AnnotationStyle::ALL.map(|style| {
            let control = match style.choices() {
                Some(choices) => {
                    let view = view.clone();
                    let held = annotating.filled.get(&style).cloned().unwrap_or_default();
                    Button::new(("annotation-style", style as usize))
                        .outline()
                        .xsmall()
                        .label(held)
                        .accessibility_label(style.label())
                        .dropdown_menu(move |mut menu, _, _| {
                            for &choice in choices {
                                let view = view.clone();
                                menu = menu.item(PopupMenuItem::new(choice).on_click(
                                    move |_, window, cx| {
                                        let _ = view.update(cx, |view, cx| {
                                            view.apply_style(style, choice, window, cx)
                                        });
                                    },
                                ));
                            }
                            menu
                        })
                        .into_any_element()
                }
                None => match annotating.fields.iter().find(|(held, _)| *held == style) {
                    Some((_, input)) => Input::new(input)
                        .xsmall()
                        .aria_label(style.label())
                        .into_any_element(),
                    None => div().into_any_element(),
                },
            };
            h_flex()
                .w(px(190.))
                .gap_2()
                .items_center()
                .child(
                    div()
                        .w(px(76.))
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(style.label()),
                )
                .child(div().flex_1().min_w_0().child(control))
        });
        let locked = annotating.locked;
        h_flex()
            .id("annotation-style-fields")
            .max_h(px(176.))
            .overflow_y_scroll()
            .flex_wrap()
            .gap_1()
            .children(fields)
            .child(
                Button::new("annotation-lock")
                    .ghost()
                    .xsmall()
                    .label("Lock aspect ratio")
                    .toggled(locked)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(annotating) = &mut this.annotating {
                            annotating.locked = !annotating.locked;
                            cx.notify();
                        }
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size};
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn a_snapshot_becomes_a_png() {
        let mut tiff = Vec::new();
        image::DynamicImage::new_rgba8(3, 2)
            .write_to(&mut Cursor::new(&mut tiff), image::ImageFormat::Tiff)
            .unwrap();
        assert_eq!(&png(&tiff).unwrap()[..4], b"\x89PNG");
        assert!(png(b"not an image").is_none());
    }

    #[test]
    fn a_locked_side_follows_the_ratio() {
        use AnnotationStyle::{Height, Width};
        let filled = BTreeMap::from([(Width, "200".to_owned()), (Height, "50".to_owned())]);
        assert_eq!(
            locked_side(&filled, Width, "100"),
            Some((Height, "25".into()))
        );
        assert_eq!(
            locked_side(&filled, Height, "100px"),
            Some((Width, "400".into()))
        );
        assert_eq!(locked_side(&filled, AnnotationStyle::Radius, "4"), None);
        assert_eq!(locked_side(&BTreeMap::new(), Width, "100"), None);
    }

    #[gpui_kit::test]
    fn attach_waits_for_the_words_still_being_dictated(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(600.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let failed: Rc<RefCell<Vec<&str>>> = Rc::default();
        let seen = failed.clone();
        let _events = cx.update(|app| {
            app.subscribe(&view, move |_, event: &BrowserEvent, _| {
                if let BrowserEvent::Failed(message) = event {
                    seen.borrow_mut().push(message);
                }
            })
        });
        cx.update_window(frame.into(), |_, window, app| {
            let (token, comment) = view.update(app, |view, cx| {
                view.start_annotation(url::Url::parse("about:blank").unwrap(), window, cx);
                let annotating = view.annotating.as_ref().unwrap();
                let token = annotating.session.token().to_owned();
                (token, annotating.comment.entity_id())
            });
            let held = dictate_box::held_send(comment, app);
            let collecting =
                |app: &gpui_kit::App| view.read(app).annotating.as_ref().unwrap().collecting;
            // With nothing marked there is nothing to attach, now or later.
            view.update(app, |view, cx| view.attach_annotation(cx));
            assert!(held.borrow().is_none());
            let marked = format!(r#"{{"token":"{token}","revision":1,"elements":1}}"#);
            view.update(app, |view, cx| {
                view.annotation_changed(&token, Some(marked), cx);
                view.attach_annotation(cx);
            });
            assert!(!collecting(app));
            let then = held.borrow_mut().take().unwrap();
            then(window, app);
            assert!(collecting(app));
            // No page to picture, as when a menu hides it: all stays for another try.
            view.update(app, |view, cx| {
                let annotating = view.annotating.as_ref().unwrap();
                let comment = annotating.comment.clone();
                comment.update(cx, |input, cx| input.set_value("Make it blue", window, cx));
                view.annotation_collected(&token, None, cx);
            });
            assert!(!collecting(app));
            view.update(app, |view, cx| {
                let annotating = view.annotating.as_ref().unwrap();
                assert!(annotating.session.status().marked());
                assert_eq!(annotating.comment.read(cx).value(), "Make it blue");
                view.attach_annotation(cx);
            });
            let then = held.borrow_mut().take().unwrap();
            then(window, app);
            assert!(collecting(app));
        })
        .unwrap();
        assert_eq!(*failed.borrow(), [PAGE_HIDDEN]);
    }

    #[gpui_kit::test]
    fn a_session_lives_until_its_page_or_chat_is_left(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(600.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let failed: Rc<RefCell<Vec<&str>>> = Rc::default();
        let seen = failed.clone();
        let _events = cx.update(|app| {
            app.subscribe(&view, move |_, event: &BrowserEvent, _| {
                if let BrowserEvent::Failed(message) = event {
                    seen.borrow_mut().push(message);
                }
            })
        });
        let start = |cx: &mut TestAppContext| {
            cx.update_window(frame.into(), |_, window, app| {
                view.update(app, |view, cx| {
                    let page = url::Url::parse("about:blank").unwrap();
                    view.start_annotation(page, window, cx);
                    view.annotating.as_ref().unwrap().session.token().to_owned()
                })
            })
            .unwrap()
        };
        let running = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.annotating.is_some());
        let answer = |token: &str, revision: u64| {
            Some(format!(
                r#"{{"token":"{token}","revision":{revision},"elements":1}}"#
            ))
        };
        let say = |cx: &mut TestAppContext, token: &str, reply: Option<String>| {
            cx.update(|app| view.update(app, |v, cx| v.annotation_changed(token, reply, cx)));
        };

        let first = start(cx);
        say(cx, &first, answer(&first, 1));
        assert!(running(cx));
        // A new session: the old one's answers change nothing.
        cx.update(|app| view.update(app, |v, cx| v.end_annotation(cx)));
        let second = start(cx);
        assert_ne!(first, second);
        say(cx, &first, None);
        assert!(running(cx));
        // An answer of the running session that carries another token ends it.
        say(cx, &second, answer(&first, 2));
        assert!(!running(cx));
        assert!(failed.borrow().is_empty());
        // A page that never started one says why.
        let third = start(cx);
        say(cx, &third, None);
        assert!(!running(cx));
        assert_eq!(*failed.borrow(), [START_FAILED]);

        // A menu over the page hides it and keeps the session; another chat ends it.
        start(cx);
        cx.update(|app| {
            view.update(app, |v, cx| {
                v.follow_screen(None, cx);
                v.set_shown(true, cx);
                v.set_shown(false, cx);
            })
        });
        assert!(running(cx));
        let chat = perihelion_core::ThreadId::from("a".to_owned());
        cx.update(|app| view.update(app, |v, cx| v.follow_screen(Some(chat), cx)));
        assert!(!running(cx));
        // So does going elsewhere.
        start(cx);
        cx.update(|app| view.update(app, |v, cx| v.navigate("https://a.invalid/".into(), cx)));
        assert!(!running(cx));
        start(cx);
        cx.update(|app| {
            view.update(app, |v, cx| {
                v.on_message(PageMessage::Started("https://a.invalid/".into()), cx)
            })
        });
        assert!(!running(cx));
        // An agent's tab takes none.
        cx.update(|app| {
            view.update(app, |v, cx| {
                v.for_agent();
                assert!(v.annotatable_page(cx).is_none());
            })
        });
    }
}
