//! What an HTML file on show may load, by T3 Code's rule for its file previews:
//! files of its own folder, of the types a page is made of, with no hidden name
//! and no link that leads out of the folder. A folder outside the workspace
//! gives its page nothing but itself.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The address a page's own files are served at. The hyphen keeps it out of
/// [`super::content_rules`], which are about the network.
pub const PAGE_SCHEME: &str = "perihelion-file";
/// The largest page or file of it that is served.
pub const PAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// T3 Code's `PREVIEW_ASSET_EXTENSIONS`, with the type each is served as.
const TYPES: &[(&str, &str)] = &[
    ("htm", HTML),
    ("html", HTML),
    ("pdf", "application/pdf"),
    ("avif", "image/avif"),
    ("gif", "image/gif"),
    ("ico", "image/x-icon"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("png", "image/png"),
    ("svg", "image/svg+xml"),
    ("webp", "image/webp"),
    ("m4v", "video/mp4"),
    ("mp4", "video/mp4"),
    ("ogv", "video/ogg"),
    ("webm", "video/webm"),
    ("aac", "audio/aac"),
    ("flac", "audio/flac"),
    ("m4a", "audio/mp4"),
    ("mp3", "audio/mpeg"),
    ("oga", "audio/ogg"),
    ("ogg", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("wav", "audio/wav"),
    ("css", "text/css; charset=utf-8"),
    ("js", "text/javascript; charset=utf-8"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("otf", "font/otf"),
    ("ttf", "font/ttf"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
];
const HTML: &str = "text/html; charset=utf-8";

/// One HTML file and the folder it may read.
#[derive(Clone, Debug)]
pub struct PageFolder {
    entry: String,
    source: Arc<Vec<u8>>,
    /// Canonical; `None` when the file's folder is outside the workspace.
    folder: Option<PathBuf>,
}

/// What a request of the page gets.
pub struct PageFile {
    pub mime: &'static str,
    /// The `Content-Security-Policy` it is served with.
    pub policy: Option<&'static str>,
    pub body: Vec<u8>,
}

impl PageFolder {
    /// The page `file` of the workspace `root`. Reads the disk.
    pub fn open(root: &Path, file: &Path) -> Result<Self, String> {
        let entry = file
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("The file has no usable name")?
            .to_owned();
        let source = read(file).ok_or("The file is too large or can't be read")?;
        let folder = file.parent().and_then(|folder| {
            let folder = folder.canonicalize().ok()?;
            folder
                .starts_with(root.canonicalize().ok()?)
                .then_some(folder)
        });
        Ok(Self {
            entry,
            source: Arc::new(source),
            folder,
        })
    }

    /// Where the web view loads the page from.
    pub fn url(&self) -> String {
        let mut url =
            url::Url::parse(&format!("{PAGE_SCHEME}://folder.page/")).expect("a fixed address");
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().push(&self.entry);
        }
        url.into()
    }

    /// What `path` of an address of this page names. Reads the disk.
    pub fn file(&self, path: &str) -> Option<PageFile> {
        // `url` decodes the escapes of a `file:` address into the name they mean.
        let path = url::Url::parse(&format!("file://{path}"))
            .ok()?
            .to_file_path()
            .ok()?;
        let below = path.to_str()?.strip_prefix('/')?;
        if below == self.entry {
            return Some(served(HTML, self.source.to_vec()));
        }
        let folder = self.folder.as_ref()?;
        if below
            .split('/')
            .any(|segment| segment.is_empty() || segment.starts_with('.') || segment.contains('\0'))
        {
            return None;
        }
        let file = folder.join(below).canonicalize().ok()?;
        // A link may not lead out of the folder, nor to a hidden name or another type.
        let real = file.strip_prefix(folder).ok()?;
        if real
            .components()
            .any(|part| part.as_os_str().to_string_lossy().starts_with('.'))
        {
            return None;
        }
        let extension = real.extension()?.to_str()?.to_ascii_lowercase();
        let (_, mime) = TYPES.iter().find(|(known, _)| *known == extension)?;
        Some(served(mime, read(&file)?))
    }
}

/// T3 Code's policies: a page runs its scripts with no origin of its own, so it
/// has no storage and opens no dialog, window or download.
fn served(mime: &'static str, body: Vec<u8>) -> PageFile {
    let policy = match mime {
        HTML => Some("sandbox allow-scripts allow-forms"),
        "image/svg+xml" => Some("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        _ => None,
    };
    PageFile { mime, policy, body }
}

/// A regular file of no more than [`PAGE_FILE_BYTES`].
fn read(file: &Path) -> Option<Vec<u8>> {
    // Asked before opening: opening a pipe would wait for a writer.
    let meta = std::fs::metadata(file).ok()?;
    if !meta.is_file() || meta.len() > PAGE_FILE_BYTES {
        return None;
    }
    let mut body = Vec::new();
    File::open(file)
        .ok()?
        .take(PAGE_FILE_BYTES + 1)
        .read_to_end(&mut body)
        .ok()?;
    (body.len() as u64 <= PAGE_FILE_BYTES).then_some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_page_reads_its_own_folder_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("work");
        write(&root.join("site/my page.html"), "<p>entry</p>");
        write(&root.join("site/style.css"), "p{}");
        write(&root.join("site/img/a b.png"), "png");
        write(&root.join("site/notes.json"), "{}");
        write(&root.join("site/.env"), "secret");
        write(&root.join("site/.git/x.js"), "x");
        write(&root.join("above.js"), "above");
        write(&dir.path().join("outside.js"), "outside");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(root.join("above.js"), root.join("site/up.js")).unwrap();
            symlink(dir.path().join("outside.js"), root.join("site/out.js")).unwrap();
            symlink(root.join("site/.env"), root.join("site/env.js")).unwrap();
        }

        let page = PageFolder::open(&root, &root.join("site/my page.html")).unwrap();
        assert_eq!(page.url(), "perihelion-file://folder.page/my%20page.html");
        let entry = page.file("/my%20page.html").unwrap();
        assert_eq!(entry.body, b"<p>entry</p>");
        assert_eq!(entry.policy, Some("sandbox allow-scripts allow-forms"));
        assert_eq!(
            page.file("/style.css").unwrap().mime,
            "text/css; charset=utf-8"
        );
        assert_eq!(page.file("/img/a%20b.png").unwrap().body, b"png");
        for refused in [
            "/notes.json",
            "/.env",
            "/.git/x.js",
            "/up.js",
            "/out.js",
            "/env.js",
            "/../above.js",
            "/%2e%2e/above.js",
            "/..%2Fabove.js",
            "/%2Fetc%2Fhosts",
            "//etc/hosts",
            "/missing.css",
            "/",
            "",
        ] {
            assert!(page.file(refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn a_folder_outside_the_workspace_gives_only_the_page() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("work");
        std::fs::create_dir_all(&root).unwrap();
        write(&dir.path().join("elsewhere/index.html"), "<p>x</p>");
        write(&dir.path().join("elsewhere/style.css"), "p{}");
        let page = PageFolder::open(&root, &dir.path().join("elsewhere/index.html")).unwrap();
        assert!(page.file("/index.html").is_some());
        assert!(page.file("/style.css").is_none());
    }

    #[test]
    fn a_missing_or_oversized_page_is_no_page() {
        let dir = tempfile::tempdir().unwrap();
        assert!(PageFolder::open(dir.path(), &dir.path().join("no.html")).is_err());
        let big = dir.path().join("big.html");
        File::create(&big)
            .unwrap()
            .set_len(PAGE_FILE_BYTES + 1)
            .unwrap();
        assert!(PageFolder::open(dir.path(), &big).is_err());
    }

    #[test]
    fn the_network_rules_leave_the_pages_own_files_alone() {
        for proxied in [true, false] {
            let rules = super::super::content_rules(proxied);
            // Every rule about an address wants a scheme of letters only, or `file:`.
            let rules: serde_json::Value = serde_json::from_str(&rules).unwrap();
            for rule in rules.as_array().unwrap() {
                let filter = rule["trigger"]["url-filter"].as_str().unwrap();
                assert!(
                    filter.starts_with("^[a-z]+://") || filter == "^file:",
                    "{filter}"
                );
            }
        }
        assert!(!PAGE_SCHEME.chars().all(|c| c.is_ascii_lowercase()));
    }
}
