//! Settings kept out of sight until their phrase is typed into the search box,
//! as T3 Code keeps its own. Names and wording follow T3 Code's.

use gpui_kit::component::{Sizable as _, button::ButtonVariants as _};
use gpui_kit::{AnyElement, Context, IntoElement as _, Window};

use super::{Group, Look, SettingsView, card, section_with_action};
use crate::motion::Button;

/// The search box opens the hidden section when all it holds is this.
pub(super) fn is_hidden_phrase(query: &str) -> bool {
    let words: Vec<_> = query.split_whitespace().collect();
    words.join(" ").eq_ignore_ascii_case("i love slop")
}

impl SettingsView {
    /// Opened with the phrase, or holding a setting that is on, so that there
    /// is always a way to turn it off.
    pub(super) fn hidden_settings_visible(&self) -> bool {
        self.settings.hidden_settings_unlocked || self.settings.fold_background_updates
    }

    pub(super) fn open_hidden_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set(cx, |s| s.hidden_settings_unlocked = true);
        if let Some(&found) = Group::search(Group::Hidden.title()).first() {
            self.open_found(found, window, cx);
        }
    }

    /// The section under Labs.
    pub(super) fn hidden_section(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> (Group, AnyElement) {
        let rows = vec![self.switch_row(
            look,
            "fold-background-updates",
            "Fold background updates",
            "Fold short subagent and pull request updates once a newer reply replaces them. Expand the work duration to see them again.",
            self.settings.fold_background_updates,
            |s, v| s.fold_background_updates = v,
            cx,
        )];
        let hide = (!self.settings.fold_background_updates).then(|| {
            Button::new("hide-hidden-settings")
                .ghost()
                .xsmall()
                .label("Hide again")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set(cx, |s| s.hidden_settings_unlocked = false);
                }))
                .into_any_element()
        });
        let body = section_with_action(look, Group::Hidden.title(), hide, card(look, rows));
        (Group::Hidden, body)
    }
}
