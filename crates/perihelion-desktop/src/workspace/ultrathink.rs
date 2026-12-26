//! "ultrathink" in a message to Claude raises its effort for that message, so
//! the effort control shows it, as T3 Code does.

use super::*;
use perihelion_engine::ComposerEdit;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Ultrathink {
    /// Only as the `Ultrathink:` the message starts with; picking a level
    /// removes it.
    Prefix,
    /// Elsewhere in the text, so the levels cannot change it.
    Body,
}

pub(super) const IN_BODY_NOTE: &str =
    "Your prompt contains \"ultrathink\" in the text. Remove it to change this option.";
const PREFIX: &str = "ultrathink:";

fn mentions(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|word| word.eq_ignore_ascii_case("ultrathink"))
}

/// The bytes the leading `Ultrathink:` and the space after it take.
fn prefix_len(text: &str) -> usize {
    match text.get(..PREFIX.len()) {
        Some(head) if head.eq_ignore_ascii_case(PREFIX) => {
            text.len() - text[PREFIX.len()..].trim_start().len()
        }
        _ => 0,
    }
}

fn read(text: &str) -> Option<Ultrathink> {
    mentions(text).then(|| {
        if mentions(&text[prefix_len(text)..]) {
            Ultrathink::Body
        } else {
            Ultrathink::Prefix
        }
    })
}

impl Workspace {
    /// How the message steers Claude's effort; nothing for other agents.
    pub(super) fn ultrathink(&self, cx: &App) -> Option<Ultrathink> {
        self.picked_agent()
            .filter(|agent| agent.provider == "claude-code")?;
        read(&self.composer.read(cx).value())
    }

    /// Takes the leading `Ultrathink:` away when a level is picked over it.
    pub(super) fn drop_ultrathink_prefix(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ultrathink(cx) != Some(Ultrathink::Prefix) {
            return;
        }
        let composer = self.composer.read(cx);
        let length = prefix_len(&composer.value());
        let selection = composer.selected_range();
        self.apply_composer_edit(
            ComposerEdit {
                range: 0..length,
                text: String::new(),
                selection: selection.start.saturating_sub(length)
                    ..selection.end.saturating_sub(length),
            },
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[test]
    fn ultrathink_is_read_as_a_whole_word_at_the_start_or_in_the_text() {
        for text in [
            "",
            "think hard",
            "ultrathinking",
            "ultra_think_",
            "ultrathink_x",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
        assert_eq!(read("Ultrathink: fix it"), Some(Ultrathink::Prefix));
        assert_eq!(read("ULTRATHINK:\nfix it"), Some(Ultrathink::Prefix));
        assert_eq!(read("please ultrathink"), Some(Ultrathink::Body));
        assert_eq!(
            read("Ultrathink: then ultrathink again"),
            Some(Ultrathink::Body)
        );
        assert_eq!(prefix_len("Ultrathink:\n\n go"), "Ultrathink:\n\n ".len());
        assert_eq!(prefix_len("ültrathink: go"), 0);
    }

    #[gpui_kit::test]
    fn the_effort_control_shows_ultrathink_and_only_a_prefix_gives_way(cx: &mut TestAppContext) {
        let (ws, window, _, _dirs) = memory_window(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            app.set_reduce_motion(true);
            ws.update(app, |ws, cx| {
                let claude = ws.agents.iter().position(|a| a.provider == "claude-code");
                ws.agent_ix = claude.unwrap();
                ws.agents[ws.agent_ix].available = true;
                ws.blocked_named_scope = None;
                ws.composer_scopes = [ws.agents[ws.agent_ix].provider_scope()]
                    .into_iter()
                    .collect();
                cx.notify();
            });
            let set = |text: &str, w: &mut Window, app: &mut App| {
                ws.update(app, |ws, cx| {
                    ws.composer
                        .update(cx, |input, cx| input.set_value(text, w, cx));
                });
            };
            let effort = |app: &mut App| ws.read(app).selected_options.get("effort").cloned();

            // In the text: the levels are shown but cannot be changed.
            set("please ultrathink", w, app);
            ws.update(app, |ws, cx| ws.step_effort(false, w, cx));
            assert_eq!(effort(app), None);
            ws.update(app, |ws, cx| ws.open_model_menu(cx));
            w.render_frame(app);
            assert!(w.try_find("effort-ultrathink-note").is_some());
            w.click("option-effort-low", app);
            assert_eq!(effort(app), None);

            // As the start of the message: picking a level takes it away.
            set("Ultrathink: fix it", w, app);
            w.render_frame(app);
            assert!(w.try_find("effort-ultrathink-note").is_none());
            w.click("option-effort-low", app);
            assert_eq!(effort(app).as_deref(), Some("low"));
            assert_eq!(ws.read(app).composer.read(app).value(), "fix it");

            set("Ultrathink: fix it", w, app);
            ws.update(app, |ws, cx| ws.step_effort(true, w, cx));
            assert_eq!(effort(app).as_deref(), Some("medium"));
            assert_eq!(ws.read(app).composer.read(app).value(), "fix it");
        })
        .unwrap();
    }
}
