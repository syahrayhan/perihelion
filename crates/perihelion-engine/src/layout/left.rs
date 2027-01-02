//! What `create` left in a chat's folder beside the checkouts, which `remove`
//! may take with it for as long as it stays as it was. Beside a repository's
//! checkout a folder it made is build output, whatever is in it. The laid-out
//! folder of several repositories is where the agent works: there a folder is
//! known by all that is below it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::beside;
use crate::engine::Engine;
use crate::error::Result;
use crate::folder_worktree::is_boundary;

/// Entries below a folder up to which it is still known.
const MOST: usize = 100_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Made {
    File {
        bytes: usize,
        sha256: String,
    },
    Folder,
    /// A folder and a digest of all below it.
    Tree(String),
    Link(PathBuf),
}

/// By path below the chat's folder.
pub(super) type Left = BTreeMap<String, Made>;

/// What `path` is now. Links are not followed, and a pipe is never opened.
pub(super) fn state(path: &Path) -> Option<Made> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.is_dir() {
        Some(Made::Folder)
    } else if meta.is_symlink() {
        std::fs::read_link(path).ok().map(Made::Link)
    } else if meta.is_file() {
        // shortcut: read whole, so a file of several GB beside the checkouts
        // costs that much memory for a moment; hash it in parts then.
        let data = std::fs::read(path).ok()?;
        Some(Made::File {
            bytes: data.len(),
            sha256: crate::sha256::hex(&data),
        })
    } else {
        None
    }
}

/// [`state`] with a folder known by all that is below it. Nothing for one too
/// large or unreadable, which so counts as changed.
pub(super) fn whole(path: &Path) -> Option<Made> {
    match state(path)? {
        Made::Folder => digest(path, MOST).map(Made::Tree),
        other => Some(other),
    }
}

#[cfg(unix)]
fn mode(meta: &std::fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::mode(meta)
}

#[cfg(not(unix))]
fn mode(meta: &std::fs::Metadata) -> u32 {
    meta.permissions().readonly().into()
}

/// The paths, kinds, modes, sizes, times and link targets below `dir`, links not
/// followed and no file opened. What Finder and Perihelion put there is not
/// counted. `None` past `most` entries or when something can't be read.
fn digest(dir: &Path, most: usize) -> Option<String> {
    let mut seen = BTreeMap::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).ok()? {
            let path = entry.ok()?.path();
            if is_finders(&path) || is_boundary(&path) {
                continue;
            }
            if seen.len() == most {
                return None;
            }
            let meta = std::fs::symlink_metadata(&path).ok()?;
            let name = path.strip_prefix(dir).ok()?.as_os_str().to_owned();
            // Not the change time: a link to the file in another project's
            // packages moves it.
            let mode = mode(&meta);
            let what = if meta.is_dir() {
                folders.push(path);
                format!("folder {mode}")
            } else if meta.is_symlink() {
                format!("link {:?}", std::fs::read_link(&path).ok()?)
            } else {
                let (file, size) = (meta.is_file(), meta.len());
                format!("{file} {mode} {size} {:?}", meta.modified().ok()?)
            };
            seen.insert(name, what);
        }
    }
    Some(crate::sha256::hex(format!("{seen:?}").as_bytes()))
}

pub(super) fn name(root: &Path, path: &Path) -> String {
    let name = path.strip_prefix(root).unwrap_or(path);
    name.to_string_lossy().into_owned()
}

/// What to remember once `create` ended: of `now`, what the run made (it was
/// not `there`), and what an earlier run left that was still as recorded when
/// this one started (`was`). What the user changed since keeps its old record,
/// and what was never recorded stays unrecorded. In a `shared` folder what came
/// or changed during the run may be someone's work, so only links are new there.
pub(super) fn record(
    root: &Path,
    previous: &Left,
    (there, was): (&BTreeSet<PathBuf>, &BTreeMap<PathBuf, Made>),
    now: &BTreeSet<PathBuf>,
    shared: bool,
    read: fn(&Path) -> Option<Made>,
) -> Left {
    now.iter()
        .filter_map(|path| {
            let name = name(root, path);
            let before = previous.get(&name);
            let new = !there.contains(path);
            let ours = match shared {
                true => new && path.is_symlink(),
                false => new || (before.is_some() && was.get(path) == before),
            };
            let made = match ours {
                true => read(path),
                false => before.cloned(),
            };
            Some((name, made?))
        })
        .collect()
}

/// Whether `dir` has nothing in it but what Finder puts anywhere.
pub(super) fn is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| {
        entries.all(|entry| entry.is_ok_and(|entry| is_finders(&entry.path())))
    })
}

pub(super) fn is_finders(path: &Path) -> bool {
    path.file_name() == Some(".DS_Store".as_ref())
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

fn may_go(path: &Path, made: Option<&Made>) -> bool {
    let folder = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    if is_finders(path) || (folder && is_empty(path)) {
        return true;
    }
    match made {
        // Build output, as inside a checkout, unless a repository is in it.
        Some(Made::Folder) => {
            folder && perihelion_git::holds_repository(path).is_ok_and(|holds| !holds)
        }
        Some(Made::Tree(was)) => {
            folder
                && perihelion_git::holds_repository(path).is_ok_and(|holds| !holds)
                && digest(path, MOST).as_ref() == Some(was)
        }
        Some(made) => state(path).as_ref() == Some(made),
        None => false,
    }
}

/// The names in `root`, besides the `checkouts`, that `remove` must not take.
pub(super) fn holding(
    root: &Path,
    checkouts: &[(PathBuf, PathBuf)],
    left: &Left,
) -> Result<Vec<String>> {
    Ok(beside(root, checkouts)?
        .iter()
        .filter(|path| !may_go(path, left.get(&name(root, path))))
        .map(|path| name(root, path))
        .collect())
}

impl Engine {
    fn left_key(root: &Path) -> String {
        let real = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        format!("layout_made:{}", real.display())
    }

    /// Nothing for a folder without a record, so that all in it counts.
    pub(super) fn layout_left(&self, root: &Path) -> Result<Left> {
        let text = self.inner.store.get_setting(&Self::left_key(root))?;
        Ok(text
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    /// Notes the links Perihelion itself put below `dir`, so that they go like
    /// those the command made.
    pub(super) fn note_layout_links(
        &self,
        root: &Path,
        dir: &Path,
        checkouts: &[(PathBuf, PathBuf)],
    ) -> Result<()> {
        let mut left = self.layout_left(root)?;
        for path in beside(root, checkouts)? {
            if path.starts_with(dir)
                && let Some(link @ Made::Link(_)) = state(&path)
            {
                left.insert(name(root, &path), link);
            }
        }
        self.set_layout_left(root, &left)
    }

    pub(super) fn set_layout_left(&self, root: &Path, left: &Left) -> Result<()> {
        let text = serde_json::to_string(left).unwrap_or_default();
        self.inner.store.set_setting(&Self::left_key(root), &text)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_folder_with_more_than_the_bound_is_not_known() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(tmp.path().join(name), name).unwrap();
        }
        assert!(super::digest(tmp.path(), 3).is_some());
        assert!(super::digest(tmp.path(), 2).is_none());
    }
}
