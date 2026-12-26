//! The options the composer offers for a model the user added, after T3 Code's
//! custom models. Without any, it offers the agent's own.

use serde::{Deserialize, Serialize};

use crate::delegation::may_be_tuning;
use crate::provider_instance::scope_provider;
use crate::settings::AppSettings;

/// One option of a model, sent as the agent's option `id`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub choices: Vec<ModelChoice>,
    /// The value picked until the user picks one.
    pub default: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelChoice {
    pub value: String,
    pub label: String,
}

/// The agents T3 Code declares options for.
pub fn takes_model_options(provider: &str) -> bool {
    matches!(
        provider,
        "codex" | "claude-code" | "cursor" | "opencode" | "pi"
    )
}

/// Why `options` can't be saved, mostly in T3 Code's words. `known` are the
/// options the agent is known to have, whatever their ids look like.
pub fn model_options_problem(options: &[ModelOption], known: &[ModelOption]) -> Option<String> {
    let mut ids = Vec::new();
    for (position, option) in (1..).zip(options) {
        let id = option.id.trim();
        if id.is_empty() {
            return Some(format!("Option {position} needs an id."));
        }
        // These have pickers of their own.
        if ["mode", "model", "provider"].contains(&id) {
            return Some(format!(
                "Option {position}: \"{id}\" can't be a model option."
            ));
        }
        if !may_be_tuning(id) && !known.iter().any(|k| k.id == id) {
            return Some(format!(
                "Option {position}: the composer does not offer \"{id}\", so it would never be sent."
            ));
        }
        if ids.contains(&id) {
            return Some(format!("Option {position}: id \"{id}\" is used twice."));
        }
        ids.push(id);
        if option.label.trim().is_empty() {
            return Some(format!("Option {position} needs a label."));
        }
        if option.choices.is_empty() {
            return Some(format!("Option {position} needs at least one choice."));
        }
        let mut values = Vec::new();
        for choice in &option.choices {
            let value = choice.value.trim();
            if value.is_empty() {
                return Some(format!("Option {position} has a choice without a value."));
            }
            if values.contains(&value) {
                return Some(format!(
                    "Option {position}: choice \"{value}\" is used twice."
                ));
            }
            values.push(value);
        }
    }
    None
}

impl AppSettings {
    /// The options of `model` as `scope` lists it; none unless the user gave some.
    pub fn model_options_of(&self, scope: &str, model: &str) -> &[ModelOption] {
        [scope, scope_provider(scope)]
            .into_iter()
            .find_map(|scope| self.instances.get(scope)?.model_options.get(model))
            .map_or(&[], Vec::as_slice)
    }

    /// Fits `picks` to the options declared for `model`: a pick that is none of
    /// the choices gives way to the default. Returns every declared pair, which
    /// a session sends although the agent doesn't list the value.
    pub fn fit_model_options(
        &self,
        scope: &str,
        model: Option<&str>,
        picks: &mut Vec<(String, String)>,
    ) -> Vec<(String, String)> {
        let mut declared = Vec::new();
        for option in model.map_or(&[][..], |model| self.model_options_of(scope, model)) {
            let has = |value: &str| option.choices.iter().any(|c| c.value == value);
            picks.retain(|(id, value)| *id != option.id || has(value));
            if let Some(default) = &option.default
                && !picks.iter().any(|(id, _)| *id == option.id)
            {
                picks.push((option.id.clone(), default.clone()));
            }
            declared.extend(
                option
                    .choices
                    .iter()
                    .map(|c| (option.id.clone(), c.value.clone())),
            );
        }
        declared
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;

    fn effort() -> ModelOption {
        let choice = |value: &str| ModelChoice {
            value: value.into(),
            label: value.into(),
        };
        ModelOption {
            id: "effort".into(),
            label: "Reasoning".into(),
            choices: vec![choice("low"), choice("ultra")],
            default: Some("low".into()),
        }
    }

    #[test]
    fn a_declared_option_is_fitted_and_goes_with_its_model() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .set_custom_models("codex", vec!["own".into()])
            .unwrap();
        engine
            .set_instance("codex", |i| {
                i.model_options.insert("own".into(), vec![effort()]);
            })
            .unwrap();
        let settings = engine.settings().unwrap();
        let fit = |model, mut picks: Vec<(String, String)>| {
            let declared = settings.fit_model_options("codex@work", model, &mut picks);
            (picks, declared.len())
        };
        let pick = |value: &str| vec![("effort".to_owned(), value.to_owned())];
        assert_eq!(fit(Some("own"), pick("max")), (pick("low"), 2));
        assert_eq!(fit(Some("own"), pick("ultra")), (pick("ultra"), 2));
        assert_eq!(fit(Some("other"), pick("max")), (pick("max"), 0));

        // It goes with its model.
        let settings = engine.set_custom_models("codex", Vec::new()).unwrap();
        assert!(settings.model_options_of("codex", "own").is_empty());
    }

    #[test]
    fn options_that_cannot_work_are_named() {
        let problem = |change: fn(&mut ModelOption)| {
            let mut option = effort();
            change(&mut option);
            model_options_problem(&[option], &[]).unwrap()
        };
        assert_eq!(problem(|o| o.id.clear()), "Option 1 needs an id.");
        assert_eq!(
            problem(|o| o.id = "mode".into()),
            "Option 1: \"mode\" can't be a model option."
        );
        assert_eq!(problem(|o| o.label.clear()), "Option 1 needs a label.");
        assert_eq!(
            problem(|o| o.choices[1].value = "low".into()),
            "Option 1: choice \"low\" is used twice."
        );
        assert_eq!(
            model_options_problem(&[effort(), effort()], &[]).unwrap(),
            "Option 2: id \"effort\" is used twice."
        );
        assert_eq!(model_options_problem(&[effort()], &[]), None);

        let sandbox = ModelOption {
            id: "sandbox".into(),
            ..effort()
        };
        assert_eq!(
            model_options_problem(std::slice::from_ref(&sandbox), &[]).unwrap(),
            "Option 1: the composer does not offer \"sandbox\", so it would never be sent."
        );
        // An id the agent reported is one the composer offers.
        assert_eq!(
            model_options_problem(
                std::slice::from_ref(&sandbox),
                std::slice::from_ref(&sandbox)
            ),
            None
        );
    }
}
