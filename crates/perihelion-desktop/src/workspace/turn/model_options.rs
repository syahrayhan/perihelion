//! The composer's options of a model the user added, see
//! [`perihelion_engine::ModelOption`].

use super::*;

/// What an option without a default shows until one is picked. Nothing is sent.
const UNPICKED: &str = "default";

impl Workspace {
    /// The options declared for the picked model, which stand in for the
    /// agent's. `None` when the model has none.
    pub(in crate::workspace) fn declared_specs(&self) -> Option<Vec<OptionSpec>> {
        let choice = self.agents.get(self.agent_ix)?;
        let model = self.active_model()?;
        let scope = choice.provider_scope();
        let declared = self.settings.model_options_of(&scope, &model);
        if declared.is_empty() {
            return None;
        }
        // Once the running agent has said what it takes, only that is offered.
        let live = self
            .active_live()
            .and_then(|live| live.session_config.as_ref());
        let takes = |id: &str| {
            live.is_none_or(|config| {
                config
                    .config_options
                    .iter()
                    .any(|o| o.id == id && is_tuning_option(&o.id, o.category.as_deref()))
            })
        };
        let specs = declared.iter().filter(|option| takes(&option.id));
        Some(
            specs
                .map(|option| OptionSpec {
                    id: option.id.clone(),
                    label: option.label.clone(),
                    current: self
                        .selected_options
                        .get(&option.id)
                        .filter(|value| option.choices.iter().any(|c| c.value == **value))
                        .or(option.default.as_ref())
                        .map_or(UNPICKED, String::as_str)
                        .to_owned(),
                    values: option
                        .choices
                        .iter()
                        .map(|c| (c.value.clone(), c.label.clone()))
                        .collect(),
                })
                .collect(),
        )
    }
}
