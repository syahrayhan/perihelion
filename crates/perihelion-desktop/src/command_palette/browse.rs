//! A folder's path typed in the palette: the folders below it to walk through,
//! and Enter to add the one typed, as T3 Code browses.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::{AppContext as _, Context, SharedString, Task, Window};
use perihelion_engine::{
    FolderListing, complete_folder_name, is_folder_path, list_folders, matching_folders,
    parent_folder_path, path_is_taken, resolve_folder_path, split_folder_path,
};

use super::catalog::{List, Row, Run};
use super::{AddSource, CommandPaletteView, Group, PaletteEvent};

/// The highlight when no row is: Enter then adds the typed folder.
pub(super) const NONE: usize = usize::MAX;
/// Folders listed at once; typing more of the name finds the others.
const MOST_ROWS: usize = 100;
const NOT_ANSWERING: &str = "This folder is not answering.";

const CHOOSE: &str = if cfg!(target_os = "macos") {
    "Choose in Finder"
} else if cfg!(target_os = "windows") {
    "Choose in File Explorer"
} else {
    "Choose in Files"
};

/// The folder being listed.
pub(super) struct Browse {
    /// The folder part of what is typed.
    directory: String,
    /// Its folders; `None` while it is not there.
    names: Option<Vec<String>>,
    loading: bool,
    /// Why it can't be listed.
    refused: Option<SharedString>,
    _listing: Task<()>,
    /// A name the list does not have, and whether something is there all the
    /// same, on a disk that ignores case; `None` while asked.
    asked: Option<(String, Option<bool>)>,
    _asking: Task<()>,
}

impl CommandPaletteView {
    /// What is typed, when the palette is browsing folders.
    pub(super) fn folder_path(&self, cx: &gpui_kit::App) -> Option<String> {
        let typed = self.query.read(cx).value();
        let browses = self.search.is_none() && matches!(self.list, None | Some(List::AddProject));
        (browses && is_folder_path(&typed)).then(|| typed.to_string())
    }

    /// Where a relative path starts: the current project's folder.
    fn browse_base(&self) -> Option<PathBuf> {
        let current = self.context.project.as_ref()?;
        let project = self
            .engine
            .projects()
            .ok()?
            .into_iter()
            .find(|project| project.id == *current)?;
        (!self.engine.is_scratch_project(&project)).then(|| project.root_path.into())
    }

    /// Reads the folders of `directory` in the background.
    fn read_folder(&mut self, directory: String, cx: &mut Context<Self>) {
        let (folder, refused) = match resolve_folder_path(&directory, self.browse_base().as_deref())
        {
            Ok(folder) => (Some(folder), None),
            Err(error) => (None, Some(error.to_string().into())),
        };
        let loading = folder.is_some();
        let listing = match folder {
            None => Task::ready(()),
            Some(folder) => cx.spawn(async move |this, cx| {
                let names = cx
                    .background_spawn(async move { list_folders(&folder) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(browse) = &mut this.browse {
                        match names {
                            FolderListing::Folders(names) => browse.names = Some(names),
                            FolderListing::Missing => {}
                            FolderListing::NoAnswer => browse.refused = Some(NOT_ANSWERING.into()),
                        }
                        browse.loading = false;
                    }
                    this.rebuild(cx);
                    cx.notify();
                });
            }),
        };
        // Replacing it drops the listing of the former folder.
        self.browse = Some(Browse {
            directory,
            names: None,
            loading,
            refused,
            _listing: listing,
            asked: None,
            _asking: Task::ready(()),
        });
    }

    /// Asks the disk about a typed name the list does not have.
    fn ask_whether_taken(&mut self, typed: &str, cx: &mut Context<Self>) {
        let (_, name) = split_folder_path(typed);
        let Ok(path) = resolve_folder_path(typed, self.browse_base().as_deref()) else {
            return;
        };
        let Some(browse) = &mut self.browse else {
            return;
        };
        let unlisted = !matches!(name, "" | "." | "..")
            && browse
                .names
                .as_ref()
                .is_some_and(|names| !names.iter().any(|n| n == name));
        if !unlisted || browse.asked.as_ref().is_some_and(|(n, _)| n == name) {
            return;
        }
        let name = name.to_owned();
        browse.asked = Some((name.clone(), None));
        browse._asking = cx.spawn(async move |this, cx| {
            let taken = cx
                .background_spawn(async move { path_is_taken(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(browse) = &mut this.browse {
                    match taken {
                        Some(taken) => browse.asked = Some((name, Some(taken))),
                        None => browse.refused = Some(NOT_ANSWERING.into()),
                    }
                }
                this.rebuild(cx);
                cx.notify();
            });
        });
    }

    pub(super) fn rebuild_browse(&mut self, typed: &str, cx: &mut Context<Self>) {
        let (directory, name) = split_folder_path(typed);
        if self
            .browse
            .as_ref()
            .is_none_or(|browse| browse.directory != directory)
        {
            self.read_folder(directory.to_string(), cx);
        }
        self.ask_whether_taken(typed, cx);
        let Some(browse) = &self.browse else {
            return;
        };
        let mut rows = Vec::new();
        if let Some(parent) = parent_folder_path(directory) {
            rows.push(Row::new("..", IconName::CornerLeftUp, Run::Browse(parent)));
        }
        let names = browse.names.as_deref().unwrap_or_default();
        rows.extend(
            matching_folders(names, name)
                .into_iter()
                .take(MOST_ROWS)
                .map(|folder| {
                    let into = Run::Browse(format!("{directory}{folder}/"));
                    Row::new(folder.to_string(), IconName::Folder, into)
                }),
        );
        let choose = Run::Emit(PaletteEvent::AddProjectFrom(AddSource::Folder));
        rows.push(Row::new(CHOOSE, IconName::FolderOpen, choose));
        self.groups = vec![Group {
            heading: "Directories".into(),
            rows,
        }];
    }

    /// Whether Enter would make the typed folder.
    pub(super) fn makes_folder(&self, typed: &str) -> bool {
        let (_, name) = split_folder_path(typed);
        self.browse.as_ref().is_some_and(|browse| {
            !browse.loading
                && browse.refused.is_none()
                && match &browse.names {
                    None => true,
                    Some(_) => browse
                        .asked
                        .as_ref()
                        .is_some_and(|(asked, taken)| asked == name && *taken == Some(false)),
                }
        })
    }

    /// What is said below the folders.
    pub(super) fn browse_status(&self, cx: &gpui_kit::App) -> Option<SharedString> {
        let typed = self.folder_path(cx)?;
        let browse = self.browse.as_ref()?;
        Some(if let Some(why) = &browse.refused {
            why.clone()
        } else if browse.loading {
            "Loading folders...".into()
        } else if self.makes_folder(&typed) {
            "Press Enter to create this folder and add it as a project.".into()
        } else {
            SharedString::default()
        })
    }

    /// Puts `path` in the field, to list what is below it.
    pub(super) fn browse_to(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |query, cx| {
            query.set_value(path, window, cx);
            query.focus(window, cx);
        });
        self.run_search(cx);
    }

    /// Tab: into the highlighted folder, else as far as the typed name goes.
    pub(super) fn complete_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Run::Browse(path)) = self.row(self.selected).map(|row| row.run.clone()) {
            return self.browse_to(path, window, cx);
        }
        let Some(typed) = self.folder_path(cx) else {
            return;
        };
        let (directory, name) = split_folder_path(&typed);
        let names = self.browse.as_ref().and_then(|b| b.names.as_deref());
        if let Some(leaf) = complete_folder_name(names.unwrap_or_default(), name) {
            self.browse_to(format!("{directory}{leaf}"), window, cx);
        }
    }

    /// Whether the disk has yet to answer, or did not: Enter then adds nothing,
    /// as it could make a folder without saying so.
    fn holds_enter(&self, typed: &str) -> bool {
        let (_, name) = split_folder_path(typed);
        self.browse.as_ref().is_none_or(|browse| {
            browse.loading
                || browse.refused.is_some()
                || browse
                    .asked
                    .as_ref()
                    .is_some_and(|(asked, taken)| asked == name && taken.is_none())
        })
    }

    /// Adds the typed folder as a project, made first when it is not there.
    pub(super) fn submit_folder(&mut self, cx: &mut Context<Self>) {
        let Some(typed) = self.folder_path(cx) else {
            return;
        };
        // A path that is refused already says why.
        if self.holds_enter(&typed) {
            return;
        }
        if let Ok(folder) = resolve_folder_path(&typed, self.browse_base().as_deref()) {
            self.finish(PaletteEvent::AddFolder(folder), cx);
        }
    }
}
