//! OpenRouter's part of the dictation service form: signing in instead of
//! pasting a key, and picking the model from its list.

use gpui_kit::component::button::Button;
use gpui_kit::component::input::InputState;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, ParentElement as _,
    Styled as _, Window, div,
};
use perihelion_engine::{CloudKind, OpenRouterSignIn, SpeechRequest, openrouter_sign_in};

use super::super::{Look, SettingsView, labeled_field, read_text};
use crate::voice;

pub(super) struct Panel {
    code: Entity<InputState>,
    /// The sign-in whose code is waited for.
    sign_in: Option<std::sync::Arc<OpenRouterSignIn>>,
    finishing: bool,
    error: Option<String>,
    /// As `(id, name)`.
    models: Option<Result<Vec<(String, String)>, String>>,
}

impl Panel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Self {
            code: cx.new(|cx| InputState::new(window, cx)),
            sign_in: None,
            finishing: false,
            error: None,
            models: None,
        }
    }
}

impl SettingsView {
    /// The form was opened: any earlier sign-in is dropped and the list asked for.
    pub(super) fn open_openrouter_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &mut self.voice.openrouter;
        panel.sign_in = None;
        panel.error = None;
        panel
            .code
            .update(cx, |code, cx| code.set_value("", window, cx));
        if matches!(panel.models, Some(Ok(_))) {
            return;
        }
        panel.models = None;
        let (engine, devices) = (self.engine.clone(), voice::devices(cx));
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_spawn(async move {
                    let send = |request: &SpeechRequest| devices.send_speech(&engine, request);
                    engine.openrouter_transcription_models(&send)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.voice.openrouter.models = Some(got);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_openrouter_sign_in(&mut self, cx: &mut Context<Self>) {
        let sign_in = openrouter_sign_in();
        let panel = &mut self.voice.openrouter;
        match crate::links::open_url(&sign_in.url, cx) {
            Ok(()) => {
                panel.sign_in = Some(sign_in.into());
                panel.error = None;
            }
            Err(error) => panel.error = Some(error),
        }
        cx.notify();
    }

    fn finish_openrouter_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = read_text(&self.voice.openrouter.code, cx);
        let Some(sign_in) = self.voice.openrouter.sign_in.clone() else {
            return;
        };
        if code.is_empty() || self.voice.openrouter.finishing {
            return;
        }
        self.voice.openrouter.finishing = true;
        self.voice.openrouter.error = None;
        let (engine, devices) = (self.engine.clone(), voice::devices(cx));
        cx.spawn_in(window, async move |this, cx| {
            let done = cx
                .background_spawn(async move {
                    let send = |request: &SpeechRequest| devices.send_speech(&engine, request);
                    engine.finish_openrouter_sign_in(&sign_in, &code, &send)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.voice.openrouter.finishing = false;
                match done {
                    Ok(()) => {
                        this.voice.openrouter.sign_in = None;
                        this.voice.editing = None;
                        this.voice_changed(cx);
                        this.reader_key_saved(CloudKind::OpenRouter, false, window, cx);
                    }
                    Err(error) => this.voice.openrouter.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Above the key field of the OpenRouter form.
    pub(super) fn openrouter_sign_in_fields(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = &self.voice.openrouter;
        let waiting = panel.sign_in.is_some();
        let note = |text: String| div().text_xs().text_color(look.muted).child(text);
        v_flex()
            .gap_2()
            .child(
                h_flex().child(
                    Button::new("openrouter-sign-in")
                        .outline()
                        .small()
                        .label(if waiting {
                            "Sign in again"
                        } else {
                            "Sign in with OpenRouter"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.start_openrouter_sign_in(cx))),
                ),
            )
            .children(waiting.then(|| {
                h_flex()
                    .items_end()
                    .gap_2()
                    .child(labeled_field(look, "Code from OpenRouter", &panel.code))
                    .child(
                        Button::new("openrouter-finish")
                            .outline()
                            .small()
                            .label("Finish")
                            .disabled(panel.finishing)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.finish_openrouter_sign_in(window, cx)
                            })),
                    )
            }))
            .children(
                panel
                    .error
                    .clone()
                    .map(|error| div().text_xs().child(error)),
            )
            .child(note("Or paste an API key.".into()))
            .into_any_element()
    }

    /// OpenRouter's "Model": picked from its list, which writes into the form's
    /// model field.
    pub(super) fn openrouter_model_picker(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let field = self.voice.model.clone();
        let current = read_text(&field, cx);
        let models = match &self.voice.openrouter.models {
            Some(Ok(models)) => models.clone(),
            // Still loading, or unreachable: the id can be typed.
            other => {
                return v_flex()
                    .gap_1()
                    .child(labeled_field(look, "Model", &field))
                    .children(
                        other
                            .as_ref()
                            .and_then(|found| found.as_ref().err())
                            .map(|error| div().text_xs().child(error.clone())),
                    )
                    .into_any_element();
            }
        };
        let listed = models.iter().find(|(id, _)| *id == current);
        let label = listed.map_or(current.clone(), |(_, name)| name.clone());
        let gone = (listed.is_none() && !current.is_empty()).then(|| {
            format!(
                "OpenRouter no longer lists {current}. Dictation stays off until you choose \
                 another model."
            )
        });
        let picker = Button::new("openrouter-model")
            .outline()
            .small()
            .label(label.clone())
            .dropdown_caret(true)
            .accessibility_label(format!("OpenRouter model: {label}"))
            .dropdown_menu(move |mut menu, _, _| {
                for (id, name) in &models {
                    let (field, id) = (field.clone(), id.clone());
                    let checked = id == current;
                    menu = menu.item(PopupMenuItem::new(name.clone()).checked(checked).on_click(
                        move |_, window, cx| {
                            let id = id.clone();
                            field.update(cx, |field, cx| field.set_value(id, window, cx));
                        },
                    ));
                }
                menu.scrollable(true)
            });
        v_flex()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child("OpenRouter model"),
            )
            .child(h_flex().child(picker))
            .children(gone.map(|gone| div().text_xs().child(gone)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{TestAppContext, test::TestWindowExt as _};
    use perihelion_engine::Engine;

    use super::*;

    #[gpui_kit::test]
    fn the_openrouter_form_offers_sign_in_and_asks_for_its_models(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let fake = crate::voice::fake::Fake::default();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::voice::install(Arc::new(fake.clone()), app);
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.show_voice(window, cx);
                view.edit_service(CloudKind::OpenRouter, window, cx);
            });
            window.render_frame(app);
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            window.render_frame(app);
            assert!(view.read(app).voice.openrouter.models.is_some());
        });
    }
}
