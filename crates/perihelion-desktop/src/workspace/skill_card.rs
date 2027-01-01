//! A `$name` skill in the message shows what it is under the pointer, as T3 Code's chip
//! does: its name, its description and "View instructions".

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{Anchor, MouseMoveEvent, anchored, deferred};

/// The card shown, while the message is still as it was.
pub(super) struct SkillCard {
    text: SharedString,
    word: std::ops::Range<usize>,
    skill: agent_commands::OfferedSkill,
}

/// The `$name` that byte `at` of `text` is in or right after.
fn skill_word(text: &str, at: usize) -> Option<(std::ops::Range<usize>, &str)> {
    let (before, after) = (text.get(..at)?, &text[at..]);
    let start = before
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(ix, c)| ix + c.len_utf8());
    let end = at + after.find(char::is_whitespace).unwrap_or(after.len());
    let name = text[start..end]
        .strip_prefix('$')?
        .trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
    if name.is_empty() {
        return None;
    }
    // In code, or in a quote, `$name` is a variable or someone else's words: it calls nothing.
    let skip = perihelion_engine::code_and_quotes(text)?;
    (!skip.iter().any(|span| span.contains(&start))).then(|| (start..start + 1 + name.len(), name))
}

impl Workspace {
    /// Watches the pointer over the composer, and draws the card.
    pub(super) fn with_skill_card(
        &self,
        composer: gpui_kit::Div,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        composer
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.point_at_skill(event.position, cx)
            }))
            .children(self.render_skill_card(cx))
    }

    fn point_at_skill(
        &mut self,
        pointer: gpui_kit::Point<gpui_kit::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let composer = self.composer.read(cx);
        let text = composer.value();
        let (at, _) = composer.index_for_mouse_position(pointer);
        let under = skill_word(&text, at).filter(|(word, _)| {
            composer
                .range_to_bounds(word)
                .is_some_and(|bounds| bounds.contains(&pointer))
        });
        let Some((word, name)) = under else {
            return self.close_skill_card(cx);
        };
        if (self.skill_card.as_ref()).is_some_and(|card| card.word == word && card.text == text) {
            return;
        }
        if !self.skills_are_current(None) {
            // Read off the UI thread; the next move finds them.
            self.load_skills(None, cx);
        }
        let name = name.to_owned();
        let (_, skills) = self.offered_by_agent(None);
        let Some(skill) = skills.into_iter().find(|skill| skill.name == name) else {
            return self.close_skill_card(cx);
        };
        self.skill_card = Some(SkillCard { text, word, skill });
        cx.notify();
    }

    fn close_skill_card(&mut self, cx: &mut Context<Self>) {
        if self.skill_card.take().is_some() {
            cx.notify();
        }
    }

    fn render_skill_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let card = self.skill_card.as_ref()?;
        let composer = self.composer.read(cx);
        if composer.value() != card.text {
            return None;
        }
        let at = composer.range_to_bounds(&card.word)?.origin;
        let palette = theme::palette(cx);
        let title = card.skill.name.clone();
        let label = SharedString::from(format!("Skill {title}"));
        let description = match card.skill.description.trim() {
            "" => "No description is available for this skill.".to_owned(),
            said => said.to_owned(),
        };
        let view = card.skill.file.clone().map(|file| {
            Button::new("skill-instructions")
                .outline()
                .small()
                .label("View instructions")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_skill_card(cx);
                    this.open_file_tab(&file, false, window, cx);
                    this.focus_file(window, cx);
                }))
        });
        let body = v_flex()
            .id("skill-card")
            .test_support()
            .role(gpui_kit::Role::Group)
            .aria_label(label)
            .occlude()
            .w(px(320.))
            .p_3()
            .gap_2()
            .items_start()
            .text_sm()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(palette.outline)
            .bg(palette.surface)
            .shadow_md()
            .font_family(cx.theme().font_family.clone())
            .child(div().font_medium().child(title))
            .child(
                div()
                    .max_h(px(160.))
                    .id("skill-description")
                    .overflow_y_scroll()
                    .text_color(palette.text_secondary)
                    .child(description),
            )
            .children(view)
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if !over {
                    this.close_skill_card(cx);
                }
            }))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_skill_card(cx)));
        Some(
            deferred(
                anchored()
                    .anchor(Anchor::BottomLeft)
                    .position(at)
                    .snap_to_window_with_margin(px(8.))
                    .child(body),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{PlatformInput, TestAppContext, test::TestWindowExt as _};

    #[test]
    fn the_skill_under_a_byte_is_its_whole_dollar_word() {
        let text = "é $ship, then $5";
        assert_eq!(skill_word(text, 5), Some((3..8, "ship")));
        assert_eq!(skill_word(text, 3), Some((3..8, "ship")));
        assert_eq!(skill_word(text, 9), Some((3..8, "ship")));
        assert_eq!(skill_word(text, 0), None);
        assert_eq!(skill_word("a $ b", 3), None);
    }

    #[test]
    fn a_variable_in_code_is_no_skill() {
        assert_eq!(skill_word("run `echo $ship now`", 12), None);
        assert_eq!(skill_word("```sh\necho $ship\n```", 13), None);
        assert_eq!(skill_word("`a` $ship", 6), Some((4..9, "ship")));
    }

    #[gpui_kit::test]
    fn pointing_at_a_skill_in_the_message_shows_it(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.executor().allow_parking();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |this, cx| this.open_thread(&ids[0], w, cx));
        })
        .unwrap();
        let folder = cx.update(|cx| owner.read(cx).open.as_ref().unwrap().workdir.clone());
        let skill = folder.join(".agents/skills/ship");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: ship\ndescription: Ships it.\n---\nDo it.\n",
        )
        .unwrap();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |this, cx| {
                for agent in &mut this.agents {
                    agent.available = true;
                }
                let codex = this.agents.iter().position(|a| a.provider == "codex");
                this.agent_ix = codex.unwrap();
                this.blocked_named_scope = None;
                this.composer
                    .update(cx, |state, cx| state.set_value("run $ship now", w, cx));
                this.load_skills(None, cx);
            });
        })
        .unwrap();
        for _ in 0..600 {
            cx.run_until_parked();
            if cx.update(|cx| !owner.read(cx).skills_loading(None)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let point = |x: usize, w: &mut Window, app: &mut App| {
            w.render_frame(app);
            let bounds = owner
                .read(app)
                .composer
                .read(app)
                .range_to_bounds(&(x..x + 1));
            w.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: bounds.unwrap().center(),
                    ..Default::default()
                }),
                app,
            );
            w.render_frame(app);
        };
        cx.update_window(window, |_, w, app| {
            point(6, w, app);
            assert!(w.find("skill-card").visible());
            assert!(w.find("skill-instructions").visible());
            point(1, w, app);
            assert!(w.try_find("skill-card").is_none());
        })
        .unwrap();
    }
}
