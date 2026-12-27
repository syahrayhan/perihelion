//! Settings → Projects: pinning and archiving, as T3 Code has them. A picked
//! project has its own two rows; with all of them, the archived ones are listed.

use super::*;

/// What the Projects page asks of the picked or listed project.
#[derive(Clone, Copy)]
enum Organize {
    Pin(bool),
    Archive(bool),
}

impl SettingsView {
    pub(super) fn organize_section(&self, cx: &mut Context<Self>) -> Option<(Group, AnyElement)> {
        // The project's own facts, not settings it overrides: no marks.
        let look = Look {
            target: self.target.clone(),
            ..Look::new(cx)
        };
        let (title, rows) = match self.scoped() {
            Some(id) => {
                self.scope_name()?;
                ("Organize", self.organize_rows(&look, id.clone(), cx))
            }
            None => ("Archived projects", self.archived_project_rows(&look, cx)),
        };
        (!rows.is_empty()).then(|| {
            let body = section_with_action(&look, title, None, card(&look, rows));
            (Group::Organize, body)
        })
    }

    fn organize_rows(&self, look: &Look, id: ProjectId, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let meta = self.engine.project_meta(&id).unwrap_or_default();
        let pin = {
            let id = id.clone();
            Switch::new("project-pin")
                .accessibility_label("Pin project")
                .checked(meta.pinned)
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    this.organize(&id, Organize::Pin(*on), cx);
                }))
        };
        let (label, about) = if meta.archived {
            (
                "Unarchive",
                "Hidden from project pickers. Threads and files are kept.",
            )
        } else {
            (
                "Archive",
                "Hides the project from project pickers. Threads and files are kept.",
            )
        };
        let archive = Button::new("project-archive")
            .outline()
            .small()
            .label(label)
            .accessibility_label(format!("{label} project"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.organize(&id, Organize::Archive(!meta.archived), cx);
            }));
        vec![
            setting_row(
                look,
                "Pin",
                Some("Pinned projects come first in project pickers.".into()),
                pin,
            ),
            setting_row(look, "Archive", Some(about.into()), archive),
        ]
    }

    fn archived_project_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        (self.engine.projects().unwrap_or_default().into_iter())
            .filter(|project| {
                (self.engine.project_meta(&project.id)).is_ok_and(|meta| meta.archived)
            })
            .map(|project| {
                let id = project.id.clone();
                let unarchive =
                    Button::new(SharedString::from(format!("project-unarchive-{}", id.0)))
                        .outline()
                        .small()
                        .label("Unarchive")
                        .accessibility_label(format!("Unarchive {}", project.name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.organize(&id, Organize::Archive(false), cx);
                        }));
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_x_8()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(div().text_sm().font_medium().child(project.name))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(look.muted)
                                    .child(project.root_path),
                            ),
                    )
                    .child(unarchive)
                    .into_any_element()
            })
            .collect()
    }

    fn organize(&mut self, id: &ProjectId, what: Organize, cx: &mut Context<Self>) {
        let done = match what {
            Organize::Pin(on) => self.engine.set_project_pinned(id, on),
            Organize::Archive(on) => self.engine.set_project_archived(id, on),
        };
        match done {
            Ok(()) => cx.emit(SettingsEvent::ProjectsChanged),
            Err(error) => self.notice = Some(error.to_string().into()),
        }
        // The pickers' order and members changed.
        self.scope.stale = true;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, size, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_project_is_pinned_archived_and_brought_back(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&data.path().join("data")).unwrap();
        let dir = data.path().join("a");
        std::fs::create_dir(&dir).unwrap();
        let id = engine.add_project(&dir).unwrap().id;
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(900.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Projects, window, cx);
                view.set_scope(Some(id.clone()), window, cx);
            });
            window.render_frame(app);
            window.click("project-pin", app);
            window.render_frame(app);
            assert!(engine.project_meta(&id).unwrap().pinned);
            window.click("project-archive", app);
            window.render_frame(app);
            assert!(engine.project_meta(&id).unwrap().archived);
            // Still picked, under its own name.
            assert!(view.read(app).scope_name().is_some());
            view.update(app, |view, cx| view.set_scope(None, window, cx));
            window.render_frame(app);
            let unarchive = SharedString::from(format!("project-unarchive-{}", id.0));
            window.click(unarchive, app);
            window.render_frame(app);
            assert!(!engine.project_meta(&id).unwrap().archived);
            assert!(window.try_find("project-pin").is_none(), "All projects");
        })
        .unwrap();
    }
}
