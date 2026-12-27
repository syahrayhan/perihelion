//! What a worktree that stays for its local changes can still give back, by T3
//! Code's rules: Git-ignored `node_modules` folders and Git-ignored folders
//! their tool tagged as a cache with `CACHEDIR.TAG`. Every other file stays.

use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use crate::cleanup::KeepWhen;

/// Below this the space is not worth a reinstall. Packages that pnpm hard
/// links or clones from its store count nothing, so those installs stay.
pub(crate) const MIN_BYTES: u64 = 50 * 1024 * 1024;
/// <https://bford.info/cachedir/>: how Cargo, uv and others mark a folder they
/// can fill again.
const CACHE_TAG: &str = "CACHEDIR.TAG";
const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
const TAG_MAX: u64 = 4096;
/// The folder inside a folder being deleted that its files move to first.
const ASIDE: &str = ".removing-";
/// Far above any `.modules.yaml`.
const MANIFEST_MAX: u64 = 16 * 1024 * 1024;

/// The disk a path is on. A parameter, so that tests need no real mount.
type Device<'a> = &'a dyn Fn(&Path) -> io::Result<u64>;

fn device_of(path: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(fs::symlink_metadata(path)?.dev())
    }
    #[cfg(not(unix))]
    {
        fs::symlink_metadata(path).map(|_| 0)
    }
}

/// Whether `folder` is on the disk of its parent and of the worktree at `root`.
/// A disk mounted at it, or on the way to it, holds files of its own.
fn on_its_disk(root: &Path, folder: &Path, device: Device) -> bool {
    let Ok(disk) = device(folder) else {
        return false;
    };
    let same = |path: &Path| device(path).is_ok_and(|other| other == disk);
    same(root) && folder.parent().is_some_and(same)
}

/// The folders of the worktree at `dir` that may go, grouped by what has to go
/// together: every `node_modules`, and each cache alone. With "Any local files"
/// only `node_modules`.
pub(crate) fn folders(dir: &Path, keep: KeepWhen) -> Vec<Vec<PathBuf>> {
    folders_on(dir, keep, &device_of)
}

fn folders_on(dir: &Path, keep: KeepWhen, device: Device) -> Vec<Vec<PathBuf>> {
    let (Ok(root), Ok(ignored)) = (dir.canonicalize(), perihelion_git::ignored_folders(dir)) else {
        return Vec::new();
    };
    let (mut packages, mut caches) = (Vec::new(), Vec::new());
    for name in ignored {
        let folder = root.join(name);
        // No link anywhere on the way, so it is inside the worktree.
        let real = folder.canonicalize().is_ok_and(|real| real == folder)
            && folder != root
            && folder.starts_with(&root);
        // What another repository holds is nowhere else; unreadable counts too.
        if !real
            || !on_its_disk(&root, &folder, device)
            || perihelion_git::holds_repository(&folder).unwrap_or(true)
        {
            continue;
        }
        if folder
            .file_name()
            .is_some_and(|name| name == "node_modules")
        {
            packages.push(folder);
        } else if keep != KeepWhen::AnyLocalFiles && tagged(&folder) {
            caches.push(vec![folder]);
        }
    }
    if !packages.is_empty() {
        caches.insert(0, packages);
    }
    caches
}

fn tagged(folder: &Path) -> bool {
    let tag = folder.join(CACHE_TAG);
    let plain =
        fs::symlink_metadata(&tag).is_ok_and(|meta| meta.is_file() && meta.len() <= TAG_MAX);
    let mut start = [0; SIGNATURE.len()];
    plain
        && fs::File::open(tag).is_ok_and(|mut file| file.read_exact(&mut start).is_ok())
        && start == SIGNATURE
}

/// The groups of `dir` worth deleting: those that free at least `least`, or
/// hold what is left of a delete that was cut short. With the bytes they free.
pub(crate) fn worth(dir: &Path, keep: KeepWhen, least: u64) -> (Vec<PathBuf>, u64) {
    let (mut chosen, mut total) = (Vec::new(), 0);
    for group in folders(dir, keep) {
        let bytes: u64 = group.iter().map(|folder| freed(folder)).sum();
        if bytes >= least || group.iter().any(|folder| cut_short(folder)) {
            chosen.extend(group);
            total += bytes;
        }
    }
    (chosen, total)
}

/// What deleting `dir` gives back: a file linked from elsewhere gives nothing,
/// and neither does what pnpm cloned from its store.
pub(crate) fn freed(dir: &Path) -> u64 {
    size_without(dir, shared_store(dir, &device_of).as_deref())
}

/// pnpm clones packages from its store when both are on one disk. Those files
/// have one link but share their blocks with the store, so deleting them frees
/// almost nothing. The folder of the `node_modules` at `modules` that holds
/// them; a manifest that is missing or broken names none.
fn shared_store(modules: &Path, device: Device) -> Option<PathBuf> {
    let manifest = modules.join(".modules.yaml");
    // A pipe by that name would never end.
    if !fs::metadata(&manifest).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    let file = fs::File::open(manifest).ok()?;
    file.take(MANIFEST_MAX).read_to_string(&mut text).ok()?;
    // pnpm 11 writes JSON, older ones YAML. A key that is there but cannot be
    // read says `Some(None)`.
    let json: Option<serde_json::Value> = serde_json::from_str(&text).ok();
    let value = |key: &str| match &json {
        Some(json) => Some(json.get(key)?.as_str().map(str::to_owned)),
        None => {
            let mut lines = text.lines();
            let value = lines
                .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))?
                .trim();
            // Only a value all on its line is read, not a folded or block one.
            let more = lines
                .next()
                .is_some_and(|next| next.starts_with([' ', '\t']));
            let whole = !more && !value.is_empty() && !value.starts_with(['>', '|']);
            Some(whole.then(|| value.trim_matches(['"', '\'']).to_owned()))
        }
    };
    let store = value("storeDir")?;
    let held = (value("virtualStoreDir").flatten()).unwrap_or_else(|| ".pnpm".to_owned());
    // An agent can write the manifest, and looking at a network path makes
    // Windows sign in to its host with the user's credentials.
    let network = |path: &str| path.starts_with("\\\\") || path.starts_with("//");
    if network(&held) || store.as_deref().is_some_and(network) {
        return None;
    }
    let held = modules.join(held).canonicalize().ok()?;
    // A store that cannot be read may well be on this disk, so nothing counts.
    let Some(store) = store else {
        return Some(held);
    };
    (!store.is_empty() && device(&modules.join(store)).ok()? == device(&held).ok()?).then_some(held)
}

/// The bytes of `dir` that are its own, leaving out the folder `skip`.
fn size_without(dir: &Path, skip: Option<&Path>) -> u64 {
    if skip.is_some_and(|skip| dir == skip) {
        return 0;
    }
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        // Of the entry itself: a link is not followed.
        .filter_map(|entry| Some((entry.path(), entry.metadata().ok()?)))
        .map(|(path, meta)| {
            if meta.is_dir() {
                return size_without(&path, skip);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if meta.nlink() > 1 {
                    0
                } else {
                    meta.blocks() * 512
                }
            }
            #[cfg(not(unix))]
            meta.len()
        })
        .sum()
}

fn cut_short(folder: &Path) -> bool {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().starts_with(ASIDE))
}

/// What a delete got through.
#[derive(Debug)]
pub(crate) struct Removal {
    /// The folders that lost what was installed or built in them.
    pub emptied: Vec<PathBuf>,
    /// The first thing that stood in the way.
    pub failed: Option<io::Error>,
}

/// Deletes `folders`. What each holds first moves into a folder inside it, so
/// that no installer takes a half-deleted folder for a finished install, and a
/// delete cut short stays inside the ignored folder, where the next cleanup
/// finds it. No link is followed. `roots` are the worktrees the folders lie in.
///
/// A folder that is not what was looked at, or holds a repository by now, stops
/// all of it before anything goes. One that cannot be moved or deleted is left,
/// and the others still go. Nothing is made writable to get at it.
pub(crate) fn remove(roots: &[PathBuf], folders: &[PathBuf]) -> Removal {
    remove_on(roots, folders, &device_of)
}

/// A folder being deleted.
struct Taken<'a> {
    folder: &'a Path,
    /// The new folder, and any left by a delete cut short.
    asides: Vec<PathBuf>,
    moved: Vec<(PathBuf, PathBuf)>,
    /// What marks a folder as deletable stays until everything else is gone.
    tags: Vec<(PathBuf, std::time::SystemTime)>,
}

impl Taken<'_> {
    fn put_back(&self) -> io::Result<()> {
        for (from, to) in self.moved.iter().rev() {
            // A file written again under the name is newer: the old one stays aside.
            if fs::symlink_metadata(from).is_err() {
                fs::rename(to, from)?;
            }
        }
        for aside in &self.asides {
            let _ = fs::remove_dir(aside);
        }
        Ok(())
    }
}

fn remove_on(roots: &[PathBuf], folders: &[PathBuf], device: Device) -> Removal {
    let mut removal = Removal {
        emptied: Vec::new(),
        failed: None,
    };
    let at = |folder: &Path, error: io::Error| {
        io::Error::other(format!("{}: {error}", folder.display()))
    };
    // Looked at again, all of them, before anything moves.
    let roots: Vec<PathBuf> = (roots.iter())
        .filter_map(|root| root.canonicalize().ok())
        .collect();
    for folder in folders {
        // Swapped for a link since it was looked at, it leads elsewhere.
        let real = fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir())
            && folder.canonicalize().is_ok_and(|real| real == *folder);
        let root = roots.iter().find(|root| folder.starts_with(root));
        if !real || !root.is_some_and(|root| on_its_disk(root, folder, device)) {
            removal.failed = Some(io::Error::other(format!(
                "{} is not a folder of this worktree",
                folder.display()
            )));
            return removal;
        }
    }

    let mut taken = Vec::new();
    for folder in folders {
        let mut one = Taken {
            folder,
            asides: Vec::new(),
            moved: Vec::new(),
            tags: Vec::new(),
        };
        match move_aside(&mut one) {
            Ok(()) => taken.push(one),
            Err(error) => {
                let error = one.put_back().err().unwrap_or(error);
                removal.failed.get_or_insert(at(folder, error));
            }
        }
    }

    // The last look before anything goes: a clone made meanwhile.
    let unsafe_now = (taken.iter())
        .flat_map(|one| &one.asides)
        .find_map(|aside| {
            let held = || -> io::Result<bool> {
                Ok(
                    perihelion_git::holds_repository(aside).map_err(io::Error::other)?
                        || crosses_disks(aside)?,
                )
            };
            match held() {
                Ok(false) => None,
                Ok(true) => Some(io::Error::other(format!(
                    "{} now holds a repository or another disk",
                    aside.display()
                ))),
                Err(error) => Some(at(aside, error)),
            }
        });
    if let Some(error) = unsafe_now {
        for one in &taken {
            if let Err(error) = one.put_back() {
                removal.failed.get_or_insert(at(one.folder, error));
            }
        }
        removal.failed.get_or_insert(error);
        return removal;
    }

    for one in taken {
        match delete(&one) {
            Ok(()) => removal.emptied.push(one.folder.to_path_buf()),
            Err(error) => {
                // What was only left over from before was not lost just now.
                if !one.moved.is_empty() {
                    removal.emptied.push(one.folder.to_path_buf());
                }
                removal.failed.get_or_insert(at(one.folder, error));
            }
        }
    }
    removal
}

fn move_aside(one: &mut Taken) -> io::Result<()> {
    let entries = fs::read_dir(one.folder)?.collect::<io::Result<Vec<_>>>()?;
    let aside = one
        .folder
        .join(format!("{ASIDE}{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&aside)?;
    one.asides.push(aside.clone());
    for entry in entries {
        let (from, name) = (entry.path(), entry.file_name());
        let meta = fs::symlink_metadata(&from)?;
        if name == CACHE_TAG && meta.is_file() {
            one.tags.push((from, meta.modified()?));
            continue;
        }
        // Left by a delete cut short: deleted where it is, or every try would
        // bury it one folder deeper.
        if name.to_string_lossy().starts_with(ASIDE) && meta.is_dir() {
            one.asides.push(from);
            continue;
        }
        let to = aside.join(name);
        fs::rename(&from, &to)?;
        one.moved.push((from, to));
    }
    Ok(())
}

fn delete(one: &Taken) -> io::Result<()> {
    let mut failed = None;
    for aside in &one.asides {
        // Removes links as links.
        if let Err(error) = fs::remove_dir_all(aside) {
            failed.get_or_insert(error);
        }
    }
    if let Some(error) = failed {
        return Err(error);
    }
    // Anything written since the move was not looked at, so it stays with its
    // folder.
    let rest = fs::read_dir(one.folder)?.collect::<io::Result<Vec<_>>>()?;
    let only_tags = rest.iter().all(|entry| {
        let now = entry.metadata().and_then(|meta| meta.modified()).ok();
        (one.tags.iter()).any(|(tag, then)| *tag == entry.path() && now == Some(*then))
    });
    if only_tags {
        for entry in rest {
            fs::remove_file(entry.path())?;
        }
        fs::remove_dir(one.folder)?;
    }
    Ok(())
}

/// Whether something below `dir` is mounted from another disk.
fn crosses_disks(dir: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let disk = fs::symlink_metadata(dir)?.dev();
        let mut folders = vec![dir.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                let meta = entry.metadata()?;
                if meta.dev() != disk {
                    return Ok(true);
                }
                if meta.is_dir() {
                    folders.push(entry.path());
                }
            }
        }
    }
    let _ = dir;
    Ok(false)
}

#[cfg(test)]
mod tests;
