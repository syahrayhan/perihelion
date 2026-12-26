//! "Options shown in the composer" of a custom model, after T3 Code's editor.

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use perihelion_engine::{ModelChoice, ModelOption, scope_provider};

use super::{Look, SettingsView, read_text};

/// An option as it is being edited.
pub(super) struct OptionDraft {
    id: Entity<InputState>,
    label: Entity<InputState>,
    choices: Vec<ChoiceDraft>,
}

struct ChoiceDraft {
    value: Entity<InputState>,
    label: Entity<InputState>,
    default: bool,
}

fn input(
    text: &str,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> Entity<InputState> {
    let text = text.to_owned();
    cx.new(|cx| {
        let mut state = InputState::new(window, cx).placeholder(placeholder);
        state.set_value(text, window, cx);
        state
    })
}

fn choice_draft(
    choice: &ModelChoice,
    default: bool,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> ChoiceDraft {
    ChoiceDraft {
        value: input(&choice.value, "value", window, cx),
        label: input(&choice.label, "Label", window, cx),
        default,
    }
}

fn option_draft(
    option: &ModelOption,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> OptionDraft {
    OptionDraft {
        id: input(&option.id, "optionId", window, cx),
        label: input(&option.label, "Label", window, cx),
        choices: option
            .choices
            .iter()
            .map(|choice| {
                let default = option.default.as_ref() == Some(&choice.value);
                choice_draft(choice, default, window, cx)
            })
            .collect(),
    }
}

impl SettingsView {
    /// Loads the options of `model` into the editor.
    pub(super) fn draft_model_options(
        &mut self,
        model: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.instance.provider.clone() else {
            return;
        };
        let options = self.settings.model_options_of(&scope, model).to_vec();
        self.instance.options = options
            .iter()
            .map(|option| option_draft(option, window, cx))
            .collect();
    }

    /// The options as typed. A choice without a label takes its value.
    pub(super) fn drafted_model_options(&self, cx: &Context<Self>) -> Vec<ModelOption> {
        let text = |input: &Entity<InputState>| read_text(input, cx).trim().to_owned();
        self.instance
            .options
            .iter()
            .map(|option| {
                let choices: Vec<ModelChoice> = option
                    .choices
                    .iter()
                    .map(|choice| {
                        let (value, label) = (text(&choice.value), text(&choice.label));
                        let label = if label.is_empty() {
                            value.clone()
                        } else {
                            label
                        };
                        ModelChoice { value, label }
                    })
                    .collect();
                let default = option.choices.iter().position(|choice| choice.default);
                ModelOption {
                    id: text(&option.id),
                    label: text(&option.label),
                    default: default.map(|at| choices[at].value.clone()),
                    choices,
                }
            })
            .collect()
    }

    /// The options the provider's agent is known to have: what it last reported,
    /// else what Perihelion knows of it.
    pub(super) fn option_presets(&self, scope: &str) -> Vec<ModelOption> {
        let kept = crate::workspace::kept_tuning_options(&self.engine, scope);
        if !kept.is_empty() {
            return kept;
        }
        let provider = scope_provider(scope);
        let presets = perihelion_acp::presets();
        let Some(preset) = presets.into_iter().find(|p| p.id == provider) else {
            return Vec::new();
        };
        preset
            .options
            .into_iter()
            .map(|option| ModelOption {
                id: option.id,
                label: option.label,
                choices: option
                    .values
                    .into_iter()
                    .map(|value| ModelChoice {
                        label: value.clone(),
                        value,
                    })
                    .collect(),
                default: Some(option.default),
            })
            .collect()
    }

    fn add_model_option(
        &mut self,
        preset: &ModelOption,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = option_draft(preset, window, cx);
        self.instance.options.push(draft);
        cx.notify();
    }

    pub(super) fn render_model_options(
        &self,
        scope: &str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = |text: String| div().text_xs().text_color(look.muted).child(text);
        let field = |input: &Entity<InputState>, name: &'static str| {
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).aria_label(name).small())
        };
        let named = |kind: &str, at: usize, choice: usize| {
            SharedString::from(format!("model-option-{kind}-{at}-{choice}"))
        };
        let remove = |id: SharedString, label: String| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .accessibility_label(label)
        };
        let add = |id: SharedString, text: SharedString| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(IconName::Plus)
                .label(text)
        };

        let options = self
            .instance
            .options
            .iter()
            .enumerate()
            .map(|(at, option)| {
                let head = h_flex()
                    .gap_2()
                    .items_center()
                    .child(muted(format!("Option {}", at + 1)))
                    .child(field(&option.id, "Option id"))
                    .child(field(&option.label, "Option label"))
                    .child(
                        remove(named("remove", at, 0), format!("Remove option {}", at + 1))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.instance.options.remove(at);
                                cx.notify();
                            })),
                    );
                let choices = option.choices.iter().enumerate().map(|(ix, choice)| {
                    h_flex()
                        .gap_2()
                        .items_center()
                        .pl_6()
                        .child(field(&choice.value, "Choice value"))
                        .child(field(&choice.label, "Choice label"))
                        .child(
                            Switch::new(named("default", at, ix))
                                .accessibility_label("Default choice")
                                .checked(choice.default)
                                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                    // Only one choice is the default.
                                    let choices = &mut this.instance.options[at].choices;
                                    for (other, choice) in choices.iter_mut().enumerate() {
                                        choice.default = *on && other == ix;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(muted("Default".into()))
                        .child(
                            remove(named("remove-choice", at, ix), "Remove choice".into())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.instance.options[at].choices.remove(ix);
                                    cx.notify();
                                })),
                        )
                });
                v_flex()
                    .gap_1()
                    .child(head)
                    .children(choices)
                    .child(h_flex().pl_6().child(
                        add(named("add-choice", at, 0), "Add choice".into()).on_click(cx.listener(
                            move |this, _, window, cx| {
                                let choice =
                                    choice_draft(&ModelChoice::default(), false, window, cx);
                                this.instance.options[at].choices.push(choice);
                                cx.notify();
                            },
                        )),
                    ))
            });
        let options: Vec<_> = options.collect();

        let used: Vec<String> = self
            .instance
            .options
            .iter()
            .map(|option| read_text(&option.id, cx))
            .collect();
        let presets = self
            .option_presets(scope)
            .into_iter()
            .filter(|preset| !used.contains(&preset.id))
            .map(|preset| {
                let id = SharedString::from(format!("model-option-preset-{}", preset.id));
                add(id, preset.label.clone().into()).on_click(cx.listener(
                    move |this, _, window, cx| this.add_model_option(&preset, window, cx),
                ))
            });
        let presets: Vec<_> = presets.collect();

        v_flex()
            .gap_2()
            .child(muted("Options shown in the composer".into()))
            .when(options.is_empty(), |editor| {
                editor.child(muted(
                    "No custom options. The composer uses the provider's default options.".into(),
                ))
            })
            .children(options)
            .child(h_flex().gap_1().flex_wrap().children(presets).child(
                add("model-option-custom".into(), "Custom option".into()).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.add_model_option(&ModelOption::default(), window, cx)
                    },
                )),
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_view::{Group, SettingsTab};
    use gpui_kit::{base::Root, px, size, test::TestWindowExt as _};
    use perihelion_engine::Engine;

    #[gpui_kit::test]
    fn a_custom_model_takes_the_agents_options(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .set_custom_models("codex", vec!["own".into()])
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1200.), px(4000.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.tab = SettingsTab::Providers;
                this.refresh_agents();
                this.show_provider("codex", cx);
                this.sync_provider_page(window, cx);
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        let window: gpui_kit::AnyWindowHandle = frame.into();
        let frames = |cx: &mut gpui_kit::TestAppContext| {
            for _ in 0..3 {
                cx.update_window(window, |_, window, app| window.render_frame(app))
                    .unwrap();
                cx.run_until_parked();
            }
        };
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| this.open_group(Group::Models, window, cx));
        })
        .unwrap();
        frames(cx);
        let saved = |engine: &Engine| {
            let settings = engine.settings().unwrap();
            settings.model_options_of("codex", "own").to_vec()
        };
        // The page renders the editor; its buttons are below the pane's fold.
        let edit = |cx: &mut gpui_kit::TestAppContext, option: Option<ModelOption>| {
            cx.update_window(window, |_, window, app| {
                view.update(app, |this, cx| {
                    this.start_editing_model("own", "own", window, cx);
                    let presets = this.option_presets("codex");
                    let option = option.unwrap_or_else(|| presets[0].clone());
                    this.add_model_option(&option, window, cx);
                });
            })
            .unwrap();
            frames(cx);
            cx.update_window(window, |_, window, app| {
                view.update(app, |this, cx| this.save_model_edit(window, cx));
            })
            .unwrap();
        };
        edit(cx, None);
        let options = saved(&engine);
        assert_eq!(options[0].id, "effort");
        assert_eq!(options[0].default.as_deref(), Some("high"));

        // One that can't work keeps what was saved.
        edit(cx, Some(ModelOption::default()));
        assert_eq!(saved(&engine).len(), 1);
        cx.update_window(window, |_, _, app| {
            let notice = view.read(app).notice.clone();
            assert_eq!(notice.as_deref(), Some("Option 2 needs an id."));
        })
        .unwrap();

        // An account saves "none" over what its provider declares.
        engine
            .set_instance("codex", |i| {
                i.model_names.insert("own".into(), "Mine".into());
            })
            .unwrap();
        let work = engine.add_provider_account("codex", "Work").unwrap().id;
        let work = perihelion_core::provider_scope("codex", Some(&work));
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.adopt_instances(cx);
                this.instance.provider = Some(work.clone());
                this.start_editing_model("own", "", window, cx);
                this.instance.options.clear();
                this.save_model_edit(window, cx);
            });
        })
        .unwrap();
        let settings = engine.settings().unwrap();
        assert!(settings.model_options_of(&work, "own").is_empty());
        assert_eq!(settings.model_name_of(&work, "own"), Some("own"));
        assert_eq!(settings.model_options_of("codex", "own").len(), 1);
    }
}
