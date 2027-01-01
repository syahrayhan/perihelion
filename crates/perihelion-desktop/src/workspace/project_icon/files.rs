//! The pictures among a project's own files, searched by name, as in T3 Code's
//! icon picker.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::input::InputEvent;
use gpui_kit::{Subscription, Task};

use super::super::rank_paths_by_words;
use super::*;

/// T3's `PROJECT_FILE_PICKER_RESULT_LIMIT`.
const ROWS: usize = 200;

pub(super) struct ImageFiles {
    search: Entity<InputState>,
    root: PathBuf,
    /// `None` until the folder is listed.
    files: Option<Arc<Vec<String>>>,
    error: Option<SharedString>,
    shown: Vec<String>,
    /// Stops the listing when the dialog goes.
    cancel: Arc<AtomicBool>,
    _listing: Task<()>,
    _ranking: Task<()>,
    _typed: Subscription,
}

impl Drop for ImageFiles {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl ImageFiles {
    /// Starts listing `root` off the UI thread; without one there is nothing to list.
    pub(super) fn new(
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<IconEditor>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search image files…"));
        let typed = cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.files.rank(cx);
                cx.notify();
            }
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let listed = root.is_some();
        let root = root.unwrap_or_default();
        let (folder, stop) = (root.clone(), cancel.clone());
        let listing = cx.spawn(async move |this, cx| {
            if !listed {
                return;
            }
            let listed = cx
                .background_spawn(async move {
                    perihelion_git::cancellable(stop, || perihelion_git::list_files(&folder)).map(
                        |(mut files, _)| {
                            files.retain(|file| image_format(Path::new(file)).is_some());
                            files
                        },
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match listed {
                    Ok(files) => this.files.files = Some(Arc::new(files)),
                    Err(error) => this.files.error = Some(error.to_string().into()),
                }
                this.files.rank(cx);
                cx.notify();
            });
        });
        Self {
            search,
            root,
            files: None,
            error: None,
            shown: Vec::new(),
            cancel,
            _listing: listing,
            _ranking: Task::ready(()),
            _typed: typed,
        }
    }

    fn rank(&mut self, cx: &mut Context<IconEditor>) {
        let Some(files) = self.files.clone() else {
            return;
        };
        let typed = self.search.read(cx).value().to_string();
        self._ranking = cx.spawn(async move |this, cx| {
            let shown = cx
                .background_spawn(async move {
                    if typed.trim().is_empty() {
                        files.iter().take(ROWS).cloned().collect()
                    } else {
                        rank_paths_by_words(&files, &typed, ROWS)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.files.shown = shown;
                cx.notify();
            });
        });
    }

    /// Why no file is listed, in T3's words.
    fn empty_message(&self, typed: bool) -> SharedString {
        if let Some(error) = &self.error {
            return error.clone();
        }
        match (&self.files, typed) {
            (None, true) => "Searching project files…",
            (None, false) => "Indexing project files…",
            (Some(_), true) => "No matching image files.",
            (Some(_), false) => "No image files found.",
        }
        .into()
    }

    pub(super) fn render(&self, cx: &mut Context<IconEditor>) -> gpui_kit::Div {
        let muted = cx.theme().muted_foreground;
        let typed = !self.search.read(cx).value().trim().is_empty();
        let rows: Vec<Button> = self
            .shown
            .iter()
            .map(|path| {
                let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
                let file = self.root.join(path);
                Button::new(SharedString::from(format!("icon-file-{path}")))
                    .ghost()
                    .small()
                    .w_full()
                    .accessibility_label(path.clone())
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(div().flex_none().child(name.to_string()))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(folder.to_string()),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.use_image(file.clone(), window, cx)
                    }))
            })
            .collect();
        let list = if rows.is_empty() {
            div()
                .py_2()
                .text_sm()
                .text_color(muted)
                .child(self.empty_message(typed))
                .into_any_element()
        } else {
            v_flex()
                .id("icon-files")
                .max_h(px(224.))
                .overflow_y_scroll()
                .children(rows)
                .into_any_element()
        };
        v_flex()
            .w_full()
            .gap_1()
            .child(Input::new(&self.search).id("icon-file-search"))
            .child(list)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_picture_of_the_project_becomes_its_icon(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let (project, root) = owner.read_with(cx, |owner, _| {
            let project = &owner.projects[0].project;
            (project.id.clone(), PathBuf::from(&project.root_path))
        });
        std::fs::create_dir_all(root.join("art")).unwrap();
        image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
            .save(root.join("art/logo.png"))
            .unwrap();
        std::fs::write(root.join("art/logo.txt"), "no picture").unwrap();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_project_icon(&project, window, cx)
            });
            window.render_frame(app);
            window.click("icon-tab-image", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("icon-file-art/logo.txt").is_none());
            window.click("icon-file-art/logo.png", app);
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            assert!(matches!(
                owner.project_icon(&project),
                Some(ProjectIcon::Image(_))
            ));
        });
    }
}
