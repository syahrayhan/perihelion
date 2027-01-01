//! The password form of a locked preview, and the files of a ZIP archive,
//! opened one at a time, as T3 Code has them.

use std::fs::File;
use std::io::{Cursor, Read, Seek, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use gpui_kit::base::TestSupportExt as _;

use super::decrypt::{self, Refused};
use super::native::Password;
use super::zip_directory::{self, Archive};
use super::*;

/// T3 Code's limit on a file opened inside an archive.
const MEMBER_CAP: usize = 10 * 1024 * 1024;
const ONLY_TEXT_AND_IMAGES: &str = "Only UTF-8 text and images can be opened inside an archive.";

/// What a password opens.
#[derive(Clone, Debug)]
pub(super) enum Lock {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Pdf(Arc<Vec<u8>>),
    /// An Office or OpenDocument file and its extension.
    Package(Arc<Vec<u8>>, String),
    Zip(Zip, Arc<Archive>),
}

/// The ZIP archive on show, to open its files from. The password is kept while
/// it is on show and nowhere else.
#[derive(Clone, Debug)]
pub(super) struct Zip {
    file: Arc<Mutex<File>>,
    password: Password,
}

/// A file opened inside an archive.
pub(super) enum Member {
    Loading,
    Text(TextBody),
    Image(Arc<Image>),
    Failed(&'static str),
}

/// The listing of a ZIP file; locked when a file in it needs a password.
pub(super) fn zip(file: File) -> Result<Content, String> {
    let archive = zip_directory::load(&file)?;
    let zip = Zip {
        file: Arc::new(Mutex::new(file)),
        password: Password::default(),
    };
    Ok(if archive.entries.iter().any(|entry| entry.encrypted) {
        Content::Locked {
            lock: Lock::Zip(zip, Arc::new(archive)),
            wrong: false,
        }
    } else {
        Content::Archive(archive, Some(zip))
    })
}

/// The password form, if `file` is an Office or OpenDocument file that needs one.
pub(super) fn package(mut file: &File, name: &Path) -> Option<Content> {
    let extension = extension(name);
    let office = matches!(extension.as_str(), "docx" | "xlsx" | "pptx");
    if !office && !matches!(extension.as_str(), "odt" | "ods" | "odp") {
        return None;
    }
    let mut bytes = Vec::new();
    let read = file
        .take(decrypt::FILE_CAP as u64 + 1)
        .read_to_end(&mut bytes);
    file.rewind().ok()?;
    let locked = read.is_ok()
        && bytes.len() <= decrypt::FILE_CAP
        && if office {
            decrypt::is_locked_office(&bytes)
        } else {
            decrypt::is_locked_document(&bytes)
        };
    locked.then(|| Content::Locked {
        lock: Lock::Package(Arc::new(bytes), extension),
        wrong: false,
    })
}

/// Opens a locked package or archive. Run off the UI thread: hashing a
/// password takes a while.
fn unlock(bytes: Option<&[u8]>, extension: &str, password: &str) -> Result<Content, Refused> {
    let bytes = bytes.unwrap_or_default();
    let plain = if matches!(extension, "docx" | "xlsx" | "pptx") {
        decrypt::office(bytes, password)?
    } else {
        decrypt::document(bytes, password)?
    };
    Ok(match extension {
        "xlsx" | "ods" => {
            on_big_stack(|| spreadsheet::load(Cursor::new(plain), extension == "ods"))
                .map_or_else(Content::Failed, Content::Sheets)
        }
        "pptx" | "odp" => on_big_stack(|| slides::load(Cursor::new(plain), extension == "odp"))
            .map_or_else(Content::Failed, Content::Slides),
        _ => {
            let text = text_of(plain, extension);
            Content::Document {
                note: (text.as_ref().err()).map(|error| format!("Couldn't extract text: {error}")),
                body: text.ok().map(|(text, cut)| text_body(&text, cut)),
                meta: Vec::new(),
            }
        }
    })
}

/// `textutil` plain text of a document in memory, so that none is written out.
fn text_of(bytes: Vec<u8>, extension: &str) -> Result<(String, bool), String> {
    let mut child = Command::new("textutil")
        .args(["-stdin", "-format", extension, "-convert", "txt", "-stdout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("textutil unavailable ({error})"))?;
    let mut input = child.stdin.take().ok_or("textutil took no input")?;
    let writer = std::thread::spawn(move || input.write_all(&bytes));
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    // Why it could not be written is in what textutil says.
    let _ = writer.join();
    cut_text(output)
}

/// Whether `password` opens the archive: tried on its smallest locked file,
/// of those whose compression can be read.
fn check(zip: &Zip, archive: &Archive, password: &str) -> Result<(), Refused> {
    let Some(entry) = (archive.entries.iter())
        .filter(|entry| entry.encrypted && !entry.directory)
        // An AES file hides its compression behind 99.
        .min_by_key(|entry| (!matches!(entry.method, 0 | 8 | 99), entry.packed))
    else {
        return Ok(());
    };
    match read_member(zip, entry, password) {
        // Both are told after the password, when that file is opened.
        Err(Refused::Why(why))
            if why == zip_directory::EXPANDED_TOO_LARGE
                || why == zip_directory::UNREADABLE_COMPRESSION =>
        {
            Ok(())
        }
        other => other.map(|_| ()),
    }
}

fn read_member(
    zip: &Zip,
    entry: &zip_directory::Entry,
    password: &str,
) -> Result<Vec<u8>, Refused> {
    let mut file = zip
        .file
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    zip_directory::open(&mut *file, entry, MEMBER_CAP, password)
}

/// A file of an archive as it shows: an image, or UTF-8 text.
fn member_of(name: &str, bytes: Vec<u8>) -> Member {
    if let Some((format, _)) = image_format(&extension(Path::new(name))) {
        return Member::Image(Arc::new(Image::from_bytes(format, bytes)));
    }
    match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => {
            let mut end = text.len().min(TEXT_BYTES as usize);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            Member::Text(text_body(&text[..end], end < text.len()))
        }
        _ => Member::Failed(ONLY_TEXT_AND_IMAGES),
    }
}

impl PreviewView {
    /// Tries the typed password on the locked file on show.
    pub(super) fn unlock(&mut self, typed: &str, cx: &mut Context<Self>) {
        let Content::Locked { lock, .. } = &self.content else {
            return;
        };
        let typed = typed.to_owned();
        match lock {
            Lock::Pdf(_) => self.unlock_pdf(&typed, cx),
            Lock::Package(bytes, extension) => {
                let (bytes, extension) = (bytes.clone(), extension.clone());
                self.unlocking(move || unlock(Some(&bytes), &extension, &typed), cx);
            }
            Lock::Zip(zip, archive) => {
                let (mut zip, archive) = (zip.clone(), archive.clone());
                self.unlocking(
                    move || {
                        check(&zip, &archive, &typed)?;
                        zip.password = Password::new(&typed);
                        Ok(Content::Archive((*archive).clone(), Some(zip)))
                    },
                    cx,
                );
            }
        }
    }

    fn unlocking(
        &mut self,
        open: impl FnOnce() -> Result<Content, Refused> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let revision = self.revision;
        self._load_task = cx.spawn(async move |this, cx| {
            let opened = cx.background_spawn(async move { open() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.revision != revision {
                    return;
                }
                match opened {
                    Ok(content) => this.content = content,
                    Err(Refused::Password) => {
                        if let Content::Locked { wrong, .. } = &mut this.content {
                            *wrong = true;
                        }
                    }
                    Err(Refused::Why(why)) => this.content = Content::Failed(why.to_owned()),
                }
                cx.notify();
            });
        });
    }

    pub(super) fn open_member(&mut self, at: usize, cx: &mut Context<Self>) {
        let Content::Archive(archive, Some(zip)) = &self.content else {
            return;
        };
        let Some(entry) = archive.entries.get(at).cloned() else {
            return;
        };
        let zip = zip.clone();
        let name = entry.name.clone();
        self.member = Some((name.clone(), Member::Loading));
        let revision = self.revision;
        self._load_task = cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move {
                    match read_member(&zip, &entry, zip.password.as_str()) {
                        Ok(bytes) => member_of(&entry.name, bytes),
                        Err(refused) => Member::Failed(refused.why()),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision
                    && let Some((shown, member)) = &mut this.member
                    && *shown == name
                {
                    *member = opened;
                    cx.notify();
                }
            });
        });
        cx.notify();
    }

    pub(super) fn render_member(
        &self,
        name: &str,
        member: &Member,
        palette: Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let note = |text: &'static str| div().px_3().py_2().child(text).into_any_element();
        let body = match member {
            Member::Loading => note("Loading…"),
            Member::Failed(why) => note(why),
            Member::Text(body) => render_lines(body, palette, mono),
            Member::Image(image) => div()
                .p_6()
                .child(img(image.clone()).max_w_full())
                .into_any_element(),
        };
        v_flex()
            .id("preview-archive-member")
            .test_support()
            .size_full()
            .text_xs()
            .child(
                h_flex()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(
                        Button::new("preview-archive-back")
                            .ghost()
                            .small()
                            .icon(IconName::ChevronLeft)
                            .accessibility_label("Back to archive")
                            .tooltip("Back to archive")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.member = None;
                                cx.notify();
                            })),
                    )
                    .child(div().min_w_0().truncate().child(name.to_owned())),
            )
            .child(body)
            .into_any_element()
    }

    pub(super) fn render_locked(
        &self,
        wrong: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("preview-locked")
            .test_support()
            .items_center()
            .p_6()
            .gap_2()
            .text_sm()
            .map(|form| {
                if wrong {
                    form.child(
                        div()
                            .text_color(palette.warning)
                            .child("Incorrect password. Try again."),
                    )
                } else {
                    form.child("This file requires a password.")
                }
            })
            .children(self.password.as_ref().map(|(input, _)| {
                let typed = input.clone();
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .w(px(220.))
                            .child(Input::new(input).small().aria_label("File password")),
                    )
                    .child(
                        Button::new("preview-unlock")
                            .primary()
                            .small()
                            .label("Unlock")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let typed = typed.read(cx).value().to_string();
                                this.unlock(&typed, cx)
                            })),
                    )
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compression_that_cannot_be_read_does_not_keep_the_list_hidden() {
        let mut bytes = include_bytes!("testdata/aes.zip").to_vec();
        // The AES field's real method, in both headers: bzip2.
        for at in 0..bytes.len() - 11 {
            if bytes[at..].starts_with(&[0x01, 0x99, 7, 0]) {
                bytes[at + 9] = 12;
            }
        }
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        file.rewind().unwrap();
        let Ok(Content::Locked {
            lock: Lock::Zip(zip, archive),
            ..
        }) = super::zip(file)
        else {
            panic!("asks for the password");
        };
        assert!(matches!(
            check(&zip, &archive, "nope"),
            Err(Refused::Password)
        ));
        assert!(check(&zip, &archive, "open me").is_ok());
        let opened = read_member(&zip, &archive.entries[0], "open me");
        assert!(matches!(
            opened,
            Err(Refused::Why(zip_directory::UNREADABLE_COMPRESSION))
        ));
    }
}
