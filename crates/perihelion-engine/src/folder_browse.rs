//! A folder's path typed in the command palette: what it names, the folders
//! below it, and adding the one it ends at, after T3 Code's folder browser.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use perihelion_core::Project;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::projects::expand_home;

/// Entries read from one folder at most.
const MOST_ENTRIES: usize = 10_000;
/// A link into a share that no longer answers must not hide the folders beside
/// it: how long its target may take, as in T3 Code.
const LINK_WAIT: Duration = Duration::from_secs(1);
/// A lookup that timed out can't be stopped and keeps its thread, so only so
/// many may wait; further links are left out meanwhile.
const MOST_PENDING_LINKS: usize = 2;
/// How long a whole folder may take to be listed.
const LISTING_WAIT: Duration = Duration::from_secs(5);

/// What listing a folder found.
#[derive(Debug, PartialEq, Eq)]
pub enum FolderListing {
    /// The names of its folders.
    Folders(Vec<String>),
    /// It is not there.
    Missing,
    /// It did not answer in time, as a share that is gone.
    NoAnswer,
}

/// How a listing asks the disk, and how long it waits.
#[derive(Clone, Copy)]
struct Lookup {
    /// Whether a link ends at a folder.
    is_folder: fn(&Path) -> bool,
    pending: &'static AtomicUsize,
    link_wait: Duration,
    listing_wait: Duration,
}

/// One of the lookups that may wait, free again when dropped.
struct Pending(&'static AtomicUsize);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What `work` answers on a thread of its own; `None` when it takes longer than
/// `wait`. The thread is left to end by itself.
fn within<T: Send + 'static>(
    wait: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (answer, answered) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("folder-lookup".into())
        .spawn(move || {
            let _ = answer.send(work());
        })
        .ok()?;
    answered.recv_timeout(wait).ok()
}

/// Whether what is typed is a path.
pub fn is_folder_path(typed: &str) -> bool {
    ["/", "~/", "./", "../"]
        .iter()
        .any(|start| typed.starts_with(start))
}

/// The folder part of a typed path, with its last `/`, and the name after it.
pub fn split_folder_path(typed: &str) -> (&str, &str) {
    typed.split_at(typed.rfind('/').map_or(0, |slash| slash + 1))
}

/// `directory` one folder up; `None` at a root and where the typed text starts.
pub fn parent_folder_path(directory: &str) -> Option<String> {
    let (parent, name) = split_folder_path(directory.strip_suffix('/')?);
    (!parent.is_empty() && name != "..").then(|| parent.to_string())
}

/// The folder `typed` names: `~/` is the home folder, `./` and `../` start at
/// `base`, the open project's folder. Network paths are refused.
pub fn resolve_folder_path(typed: &str, base: Option<&Path>) -> Result<PathBuf> {
    let path = if typed.starts_with("./") || typed.starts_with("../") {
        let base =
            base.ok_or_else(|| Error::Invalid("Relative paths require an active project.".into()))?;
        base.join(typed)
    } else {
        expand_home(typed)
    };
    let mut folder = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                folder.pop();
            }
            part => folder.push(part),
        }
    }
    let network =
        typed.starts_with("//") || folder.starts_with("/net") || folder.starts_with("/Network");
    if network || !folder.is_absolute() {
        return Err(Error::Invalid(
            "Network folders can't be added here.".into(),
        ));
    }
    Ok(folder)
}

/// The folders in `folder`, links to folders too. One that may not be read
/// lists nothing. Blocks, for [`LISTING_WAIT`] at most.
pub fn list_folders(folder: &Path) -> FolderListing {
    static PENDING: AtomicUsize = AtomicUsize::new(0);
    let lookup = Lookup {
        is_folder: Path::is_dir,
        pending: &PENDING,
        link_wait: LINK_WAIT,
        listing_wait: LISTING_WAIT,
    };
    list_with(folder.to_path_buf(), lookup)
}

/// Whether something is at `path`, which the disk may spell in another case;
/// `None` when it does not say in time. Blocks.
pub fn path_is_taken(path: &Path) -> Option<bool> {
    let path = path.to_path_buf();
    within(LISTING_WAIT, move || path.try_exists().unwrap_or(true))
}

fn list_with(folder: PathBuf, lookup: Lookup) -> FolderListing {
    within(lookup.listing_wait, move || read_folders(&folder, lookup))
        .unwrap_or(FolderListing::NoAnswer)
}

fn read_folders(folder: &Path, lookup: Lookup) -> FolderListing {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return FolderListing::Missing;
        }
        Err(_) => return FolderListing::Folders(Vec::new()),
    };
    let mut names: Vec<String> = entries
        .take(MOST_ENTRIES)
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| {
                kind.is_dir() || (kind.is_symlink() && links_to_folder(entry.path(), lookup))
            })
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.trim_end() == name)
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    FolderListing::Folders(names)
}

fn links_to_folder(path: PathBuf, lookup: Lookup) -> bool {
    let waiting = lookup.pending.fetch_add(1, Ordering::SeqCst);
    let pending = Pending(lookup.pending);
    if waiting >= MOST_PENDING_LINKS {
        return false;
    }
    let is_folder = lookup.is_folder;
    within(lookup.link_wait, move || {
        let found = is_folder(&path);
        // Free before the answer is read, so the next link finds room.
        drop(pending);
        found
    })
    .unwrap_or(false)
}

/// The folders shown for the name typed so far: hidden ones only when it
/// starts with a dot, names that start with it before names that hold it.
pub fn matching_folders<'a>(names: &'a [String], typed: &str) -> Vec<&'a str> {
    let wanted = typed.to_lowercase();
    let (mut starting, mut holding) = (Vec::new(), Vec::new());
    for name in names {
        if name.starts_with('.') && !typed.starts_with('.') {
            continue;
        }
        let lower = name.to_lowercase();
        if lower.starts_with(&wanted) {
            starting.push(name.as_str());
        } else if lower.contains(&wanted) {
            holding.push(name.as_str());
        }
    }
    starting.append(&mut holding);
    starting
}

/// What Tab makes of the name typed: the one folder that starts with it, with
/// its `/`, or as far as those that do agree. `None` when it can't go further.
pub fn complete_folder_name(names: &[String], typed: &str) -> Option<String> {
    let wanted = typed.to_lowercase();
    let starting: Vec<&str> = matching_folders(names, typed)
        .into_iter()
        .filter(|name| name.to_lowercase().starts_with(&wanted))
        .collect();
    let (first, rest) = starting.split_first()?;
    if rest.is_empty() {
        return Some(format!("{first}/"));
    }
    let shared = rest.iter().fold(first.chars().count(), |shared, name| {
        first
            .chars()
            .zip(name.chars())
            .take(shared)
            .take_while(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
            .count()
    });
    (shared > typed.chars().count()).then(|| first.chars().take(shared).collect())
}

impl Engine {
    /// Adds the folder at `path`, made first when it is not there yet.
    pub fn add_project_creating(&self, path: &Path) -> Result<Project> {
        std::fs::create_dir_all(path)
            .map_err(|e| Error::io(format!("creating {}", path.display()), e))?;
        self.add_project(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(of: &[&str]) -> Vec<String> {
        of.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_typed_path_splits_goes_up_and_resolves() {
        assert!(is_folder_path("~/code") && is_folder_path("/") && is_folder_path("./a"));
        assert!(!is_folder_path("~") && !is_folder_path("code/"));
        assert_eq!(split_folder_path("~/code/pe"), ("~/code/", "pe"));
        assert_eq!(parent_folder_path("~/code/").as_deref(), Some("~/"));
        assert_eq!(parent_folder_path("/a/").as_deref(), Some("/"));
        for top in ["~/", "/", "./", "../"] {
            assert_eq!(parent_folder_path(top), None, "{top}");
        }
        let base = Path::new("/work/app");
        let resolved = resolve_folder_path("../lib/./x/", Some(base)).unwrap();
        assert_eq!(resolved, Path::new("/work/lib/x"));
        assert!(resolve_folder_path("./x", None).is_err());
        for network in ["//server/share", "/net/host", "/Network/Servers"] {
            assert!(resolve_folder_path(network, None).is_err(), "{network}");
        }
    }

    /// A share that is gone: asking about it never comes back in time.
    #[cfg(unix)]
    fn gone_share(path: &Path) -> bool {
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("dead"))
        {
            std::thread::sleep(Duration::from_secs(60));
        }
        true
    }

    #[cfg(unix)]
    #[test]
    fn links_that_never_answer_are_left_out_and_bounded() {
        static PENDING: AtomicUsize = AtomicUsize::new(0);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("real")).unwrap();
        std::os::unix::fs::symlink("real", dir.path().join("live")).unwrap();
        std::os::unix::fs::symlink("real", dir.path().join("dead1")).unwrap();
        let lookup = Lookup {
            is_folder: gone_share,
            pending: &PENDING,
            link_wait: Duration::from_millis(200),
            listing_wait: Duration::from_secs(20),
        };
        let listed = list_with(dir.path().to_path_buf(), lookup);
        assert_eq!(listed, FolderListing::Folders(names(&["live", "real"])));
        for name in ["dead2", "dead3", "dead4"] {
            std::os::unix::fs::symlink("real", dir.path().join(name)).unwrap();
        }
        list_with(dir.path().to_path_buf(), lookup);
        assert_eq!(PENDING.load(Ordering::SeqCst), MOST_PENDING_LINKS);
        // The whole listing has its own limit.
        static OTHERS: AtomicUsize = AtomicUsize::new(0);
        let slow = Lookup {
            pending: &OTHERS,
            link_wait: Duration::from_secs(20),
            listing_wait: Duration::from_millis(200),
            ..lookup
        };
        let listed = list_with(dir.path().to_path_buf(), slow);
        assert_eq!(listed, FolderListing::NoAnswer);
    }

    #[test]
    fn folders_are_listed_matched_and_completed() {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["Beta", "alpha", ".hidden"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        std::fs::write(dir.path().join("file"), "").unwrap();
        assert_eq!(
            list_folders(dir.path()),
            FolderListing::Folders(names(&[".hidden", "alpha", "Beta"]))
        );
        assert_eq!(
            list_folders(&dir.path().join("none")),
            FolderListing::Missing
        );
        let listed = names(&[".hidden", "alpha", "Beta"]);
        assert_eq!(matching_folders(&listed, ""), ["alpha", "Beta"]);
        assert_eq!(matching_folders(&listed, ".h"), [".hidden"]);
        assert_eq!(matching_folders(&listed, "a"), ["alpha", "Beta"]);
        assert_eq!(complete_folder_name(&listed, "b").as_deref(), Some("Beta/"));
        let close = names(&["proj-api", "proj-app", "other"]);
        assert_eq!(
            complete_folder_name(&close, "p").as_deref(),
            Some("proj-ap")
        );
        assert_eq!(complete_folder_name(&close, "proj-ap"), None);
        assert_eq!(complete_folder_name(&close, "zz"), None);
    }
}
