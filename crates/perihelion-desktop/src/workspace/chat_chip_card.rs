//! The card over a chat's chip: its title, project, branch, model and pull
//! requests, as T3 Code's `ThreadChipHoverCard` shows them.

use gpui_kit::component::tooltip::Tooltip;
use perihelion_engine::Engine;

use super::*;

/// The lines under the title of the chat `id`, each with its icon; none when
/// the chat is not here any more.
fn card_lines(engine: &Engine, id: &ThreadId) -> Vec<(IconName, String)> {
    let store = engine.store();
    let Ok(Some(thread)) = store.get_thread(id) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if let Ok(Some(project)) = store.get_project(&thread.project_id) {
        lines.push((IconName::Folder, project.name));
    }
    lines.extend(thread.branch.map(|branch| (IconName::GitBranch, branch)));
    let model = store
        .latest_run(id)
        .ok()
        .flatten()
        .and_then(|run| store.get_session(&run.session_id).ok().flatten())
        .map(|session| session.model)
        .filter(|model| !model.is_empty());
    lines.extend(model.map(|model| (IconName::Bot, model_label(&model))));
    let linked = engine.linked_items(id).unwrap_or_default();
    lines.extend(linked.into_iter().filter(|item| !item.issue).map(|item| {
        let pull = format!("#{} {}", item.number, item.title);
        (IconName::GitPullRequest, pull.trim_end().to_owned())
    }));
    lines
}

/// The tooltip of the chip of the chat `id`, read when the pointer comes to it.
pub(super) fn chat_card(
    workspace: gpui_kit::WeakEntity<Workspace>,
    id: ThreadId,
    title: String,
) -> impl Fn(&mut Window, &mut App) -> gpui_kit::AnyView + 'static {
    move |window, cx| {
        let lines = workspace
            .read_with(cx, |view, _| card_lines(&view.engine, &id))
            .unwrap_or_default();
        let title = title.clone();
        Tooltip::element(move |_, cx| {
            v_flex()
                .max_w(px(320.))
                .gap_1()
                .child(div().font_medium().child(title.clone()))
                .children(lines.clone().into_iter().map(|(icon, text)| {
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .text_color(cx.theme().muted_foreground)
                        .child(Icon::new(icon).xsmall())
                        .child(div().min_w_0().truncate().child(text))
                }))
        })
        .build(window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn a_chat_s_card_names_its_project_and_links(cx: &mut TestAppContext) {
        let (owner, _, ids, _dirs) = memory_window(cx, &["One"]);
        let engine = owner.read_with(cx, |view, _| view.engine.clone());
        let project = engine.store().list_projects().unwrap().remove(0);
        let lines = card_lines(&engine, &ids[0]);
        assert_eq!(lines[0].1, project.name);
        assert_eq!(lines.len(), 1, "no branch, model or pull request yet");
        assert!(card_lines(&engine, &ThreadId::generate()).is_empty());
    }
}
