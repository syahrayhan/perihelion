//! Folders dropped on the sidebar become projects, as T3 Code's
//! `SidebarFolderDrop`.

use gpui_kit::ExternalPaths;

use super::*;

/// Names the sidebar, so its hint shows while files are dragged over it.
pub(super) const DROP_GROUP: &str = "sidebar-folder-drop";

impl Workspace {
    /// What the sidebar shows while files are over it. It covers no row, and
    /// takes no click.
    pub(super) fn folder_drop_hint(&self, cx: &App) -> AnyElement {
        let palette = theme::palette(cx);
        div()
            .absolute()
            .left_2()
            .right_2()
            .bottom_2()
            .px_3()
            .py_2()
            .flex()
            .justify_center()
            .gap_2()
            .items_center()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().primary)
            .bg(cx.theme().popover)
            .text_xs()
            .text_color(palette.text_secondary)
            // Opacity, not `display`: a child hidden until painted makes gpui abort.
            .opacity(0.)
            .group_drag_over::<ExternalPaths>(DROP_GROUP, |this| this.opacity(1.))
            .child(Icon::new(IconName::FolderPlus).size(px(14.)))
            .child("Drop folders to add projects")
            .into_any_element()
    }

    /// Adds the folders among `paths` as projects and opens a chat in the last.
    pub(super) fn add_dropped_folders(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (added, failed, files) = cx
                .background_spawn(async move {
                    let (mut added, mut failed, mut files) = (None, Vec::new(), false);
                    // One at a time, so the last folder is the one left open.
                    for path in paths {
                        if path.is_file() {
                            files = true;
                            continue;
                        }
                        match engine.add_project(&path) {
                            Ok(project) => added = Some(project.id),
                            Err(error) => {
                                let name = path.file_name().unwrap_or(path.as_os_str());
                                failed.push((name.to_string_lossy().into_owned(), error));
                            }
                        }
                    }
                    (added, failed, files)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if files {
                    this.notice = Some(
                        "Only folders can be added as projects. Drop files on a thread to \
                         attach them."
                            .into(),
                    );
                }
                for (name, error) in failed {
                    this.fail(&format!("Could not add \"{name}\""), error);
                }
                if let Some(id) = added {
                    this.reload_projects();
                    this.create_chat("Couldn't open the folder", move |_| Ok(id), window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn a_dropped_folder_becomes_a_project_and_a_file_does_not(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dropped = tempfile::tempdir().unwrap();
        let file = dropped.path().join("notes.txt");
        std::fs::write(&file, "x").unwrap();
        let folder = dropped.path().join("app");
        std::fs::create_dir(&folder).unwrap();
        cx.executor().allow_parking();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.add_dropped_folders(vec![file.clone(), folder.clone()], window, cx)
            })
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |this, _| {
            let names: Vec<_> = this
                .projects
                .iter()
                .map(|entry| entry.project.name.as_str())
                .collect();
            assert!(names.contains(&"app"), "{names:?}");
            assert_eq!(names.len(), 2);
            assert!(
                this.notice
                    .as_deref()
                    .is_some_and(|said| said.starts_with("Only folders"))
            );
        });
    }
}
