//! Told once after the update: a Binary path saved for Claude Code or Codex
//! names the agent now, where it named the adapter.

use super::*;

/// How the line ends, which the toast knows it by.
pub(super) const TAIL: &str =
    "now names the agent itself, not its adapter. Check it in Settings → Providers.";

/// The line about `scopes`, and the instance its button opens.
pub(super) fn line(scopes: &[String]) -> (Option<SharedString>, Option<String>) {
    let mut names: Vec<&str> = scopes
        .iter()
        .map(|scope| match perihelion_engine::scope_provider(scope) {
            "codex" => "Codex",
            _ => "Claude Code",
        })
        .collect();
    names.dedup();
    let line = (!names.is_empty())
        .then(|| format!("Binary path of {} {TAIL}", names.join(" and ")).into());
    (line, scopes.first().cloned())
}

impl Workspace {
    pub(super) fn command_setting_button(
        &self,
        notice: &str,
        toast: u64,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scope = self.old_command.clone().filter(|_| notice.contains(TAIL))?;
        let button = Button::new("open-command-setting")
            .outline()
            .xsmall()
            .label("Open setting")
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dismiss_toast(toast, cx);
                this.show_settings(true, window, cx);
                if let Some((view, _)) = &this.settings_view {
                    view.update(cx, |view, cx| view.show_provider(&scope, cx));
                }
            }));
        Some(button.into_any_element())
    }
}
