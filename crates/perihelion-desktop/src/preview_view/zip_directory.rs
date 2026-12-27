//! Read ZIP central-directory metadata. The archive listing never expands entries;
//! the Office previews expand the parts they name, within a limit, with [`member`].

use super::decrypt::{self, Refused, Sealed};
use std::io::{Read, Seek, SeekFrom};

const END: &[u8] = b"PK\x05\x06";
const CENTRAL_FILE: &[u8] = b"PK\x01\x02";
const END_LEN: usize = 22;
const CENTRAL_FILE_LEN: usize = 46;
const MAX_END_SEARCH: u64 = END_LEN as u64 + u16::MAX as u64;
const MAX_DIRECTORY_BYTES: usize = 1024 * 1024;
const MAX_NAMES: usize = 10_000;
const MAX_NAME_CHARS: usize = 240;
type ZipResult<T> = Result<T, &'static str>;
const INVALID: &str = "Invalid or incomplete ZIP directory.";
pub(super) const EXPANDED_TOO_LARGE: &str = "The expanded document is too large to preview safely.";
pub(super) const UNREADABLE_COMPRESSION: &str =
    "This file uses a compression the preview cannot read.";
const UNSUPPORTED: &str = "ZIP64 and split archives are not supported by this preview.";
const TOO_LARGE: &str = "ZIP central directory exceeds the 1 MiB preview limit.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Archive {
    pub total: usize,
    pub entries: Vec<Entry>,
    /// Says what kind of listing this is.
    pub label: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub name: String,
    /// Unknown where the whole archive is compressed as one.
    pub packed: Option<u64>,
    pub unpacked: u64,
    pub directory: bool,
    pub encrypted: bool,
    /// How the bytes are stored, and where their local header starts.
    pub method: u16,
    pub offset: u32,
    pub crc: u32,
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

pub(super) fn load(mut file: impl Read + Seek) -> Result<Archive, String> {
    read_archive(&mut file).map_err(str::to_owned)
}

fn read_archive(input: &mut (impl Read + Seek)) -> ZipResult<Archive> {
    let size = input.seek(SeekFrom::End(0)).map_err(|_| INVALID)?;
    let search_len = size.min(MAX_END_SEARCH);
    let start = size - search_len;
    let mut tail: Vec<u8> = vec![0; search_len as usize];
    input.seek(SeekFrom::Start(start)).map_err(|_| INVALID)?;
    input.read_exact(&mut tail).map_err(|_| INVALID)?;
    // Footer must end at the file boundary including its optional comment.
    let pos = tail
        .windows(END_LEN)
        .enumerate()
        .rev()
        .find_map(|(ix, header)| {
            (header.starts_with(END)
                && ix + END_LEN + usize::from(u16_at(header, 20)) == tail.len())
            .then_some(ix)
        })
        .ok_or(INVALID)?;
    let end = &tail[pos..pos + END_LEN];
    let count = u16_at(end, 10);
    let length = u32_at(end, 12);
    let offset = u32_at(end, 16);
    if u16_at(end, 4) != 0
        || u16_at(end, 6) != 0
        || u16_at(end, 8) != count
        || count == u16::MAX
        || length == u32::MAX
        || offset == u32::MAX
    {
        return Err(UNSUPPORTED);
    }
    if length as usize > MAX_DIRECTORY_BYTES {
        return Err(TOO_LARGE);
    }
    if u64::from(offset) + u64::from(length) != start + pos as u64
        || usize::from(count) * CENTRAL_FILE_LEN > length as usize
    {
        return Err(INVALID);
    }
    let mut bytes = vec![0; length as usize];
    input
        .seek(SeekFrom::Start(offset.into()))
        .map_err(|_| INVALID)?;
    input.read_exact(&mut bytes).map_err(|_| INVALID)?;
    directory(&bytes, count.into(), offset)
}

fn directory(mut data: &[u8], total: usize, offset: u32) -> ZipResult<Archive> {
    let mut entries = Vec::with_capacity(total.min(MAX_NAMES));
    for ix in 0..total {
        let header = data.get(..CENTRAL_FILE_LEN).ok_or(INVALID)?;
        if !header.starts_with(CENTRAL_FILE) {
            return Err(INVALID);
        }
        let packed = u32_at(header, 20);
        let unpacked = u32_at(header, 24);
        let start = u32_at(header, 42);
        if packed == u32::MAX
            || unpacked == u32::MAX
            || start == u32::MAX
            || u16_at(header, 34) != 0
        {
            return Err(UNSUPPORTED);
        }
        if start >= offset {
            return Err(INVALID);
        }
        let name_end = CENTRAL_FILE_LEN + usize::from(u16_at(header, 28));
        let name = data.get(CENTRAL_FILE_LEN..name_end).ok_or(INVALID)?;
        if name.is_empty() {
            return Err(INVALID);
        }
        let next = name_end + usize::from(u16_at(header, 30)) + usize::from(u16_at(header, 32));
        if ix < MAX_NAMES {
            entries.push(Entry {
                name: display_name(name),
                packed: Some(packed.into()),
                unpacked: unpacked.into(),
                directory: name.ends_with(b"/"),
                encrypted: u16_at(header, 8) & 1 != 0,
                method: u16_at(header, 10),
                offset: start,
                crc: u32_at(header, 16),
            });
        }
        data = data.get(next..).ok_or(INVALID)?;
    }
    if !data.is_empty() {
        return Err(INVALID);
    }
    Ok(Archive {
        total,
        entries,
        label: "ZIP directory · select a file to open it",
    })
}

/// The bytes of `entry`, at most `cap` of them, whatever sizes the file claims.
pub(super) fn member(
    input: &mut (impl Read + Seek),
    entry: &Entry,
    cap: usize,
) -> Result<Vec<u8>, &'static str> {
    if entry.encrypted {
        return Err("This file is encrypted.");
    }
    open(input, entry, cap, "").map_err(Refused::why)
}

/// [`member`], opened with `password` if it is encrypted.
pub(super) fn open(
    input: &mut (impl Read + Seek),
    entry: &Entry,
    cap: usize,
    password: &str,
) -> Result<Vec<u8>, Refused> {
    let invalid = || Refused::Why(INVALID);
    let too_large = Refused::Why(EXPANDED_TOO_LARGE);
    let size = entry.packed.ok_or_else(invalid)?;
    // Encryption adds a header and a check to the data.
    let added = if entry.encrypted { 28 } else { 0 };
    if size > cap as u64 + added {
        return Err(too_large);
    }
    let mut header = [0; 30];
    input
        .seek(SeekFrom::Start(entry.offset.into()))
        .map_err(|_| invalid())?;
    input.read_exact(&mut header).map_err(|_| invalid())?;
    if !header.starts_with(b"PK\x03\x04") {
        return Err(invalid());
    }
    input
        .seek(SeekFrom::Current(u16_at(&header, 26).into()))
        .map_err(|_| invalid())?;
    let mut extra = vec![0; u16_at(&header, 28).into()];
    input.read_exact(&mut extra).map_err(|_| invalid())?;
    let mut data = Vec::new();
    input
        .take(size)
        .read_to_end(&mut data)
        .map_err(|_| invalid())?;
    let mut method = entry.method;
    let mut checked = false;
    // PKWARE's strong encryption, which no password here opens.
    if entry.encrypted && header[6] & 0x40 != 0 {
        return Err(decrypt::UNSUPPORTED);
    }
    if entry.encrypted {
        // Sizes written after the data leave the time to check against.
        let check = if header[6] & 8 != 0 {
            header[11]
        } else {
            (entry.crc >> 24) as u8
        };
        let sealed = Sealed {
            method,
            extra: &extra,
            check,
        };
        (data, method, checked) = decrypt::member(&sealed, data, password)?;
    }
    // ZipCrypto's one check byte lets one wrong password in 256 through, to
    // fail here instead.
    let wrong = if entry.encrypted && entry.method != 99 {
        Refused::Password
    } else {
        invalid()
    };
    let mut bytes = Vec::new();
    match method {
        0 => bytes = data,
        8 => {
            flate2::read::DeflateDecoder::new(&data[..])
                .take(cap as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| wrong)?;
        }
        _ => {
            return Err(Refused::Why(UNREADABLE_COMPRESSION));
        }
    }
    if bytes.len() > cap {
        return Err(too_large);
    }
    if checked {
        let mut crc = flate2::Crc::new();
        crc.update(&bytes);
        if crc.sum() != entry.crc {
            return Err(wrong);
        }
    }
    Ok(bytes)
}

/// What `folder` (`""` for the top, else ending in `/`) holds: its folders' names, then
/// its files. Folders exist by the names below them, listed or not.
pub(super) fn children<'a>(entries: &'a [Entry], folder: &str) -> (Vec<&'a str>, Vec<&'a Entry>) {
    let mut folders = std::collections::BTreeSet::new();
    let mut files = Vec::new();
    for entry in entries {
        let Some(rest) = entry
            .name
            .strip_prefix(folder)
            .filter(|rest| !rest.is_empty())
        else {
            continue;
        };
        match rest.split_once('/') {
            Some((name, _)) => {
                folders.insert(name);
            }
            None => files.push(entry),
        }
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    (folders.into_iter().collect(), files)
}

pub(super) fn display_name(name: &[u8]) -> String {
    // Neither path normalization nor interpreting legacy name encodings can
    // make this a filesystem path: only a bounded, inert label leaves here.
    let text = String::from_utf8_lossy(name);
    let mut chars = text.chars();
    let mut label: String = chars
        .by_ref()
        .take(MAX_NAME_CHARS)
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                '�'
            } else {
                ch
            }
        })
        .collect();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn archive(names: &[&[u8]], comment: &[u8]) -> Vec<u8> {
        // Deliberately not a valid local header or payload. The metadata-only
        // directory preview must not parse or decompress any member contents.
        let mut bytes = vec![0xaa; 64];
        let start = bytes.len() as u32;
        for name in names {
            let mut header = [0u8; CENTRAL_FILE_LEN];
            header[..4].copy_from_slice(CENTRAL_FILE);
            header[8] = u8::from(name.starts_with(b"encrypted"));
            header[20..24].copy_from_slice(&123_u32.to_le_bytes());
            header[24..28].copy_from_slice(&500_000_000_u32.to_le_bytes());
            header[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
            bytes.extend(header);
            bytes.extend_from_slice(name);
        }
        let len = bytes.len() as u32 - start;
        let mut end = [0u8; END_LEN];
        end[..4].copy_from_slice(END);
        end[8..10].copy_from_slice(&(names.len() as u16).to_le_bytes());
        end[10..12].copy_from_slice(&(names.len() as u16).to_le_bytes());
        end[12..16].copy_from_slice(&len.to_le_bytes());
        end[16..20].copy_from_slice(&start.to_le_bytes());
        end[20..22].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        bytes.extend(end);
        bytes.extend_from_slice(comment);
        bytes
    }

    #[test]
    fn metadata_is_inert_and_member_payload_is_not_required() {
        let rows: &[&[u8]] = &[b"folder/", b"../unsafe", b"encrypted\n<text>"];
        let zip = read_archive(&mut Cursor::new(archive(rows, b"comment PK\x05\x06"))).unwrap();
        assert_eq!(zip.total, 3);
        assert!(zip.entries[0].directory);
        assert_eq!(zip.entries[1].name, "../unsafe");
        assert_eq!(zip.entries[2].name, "encrypted�<text>");
        assert_eq!(zip.entries[2].unpacked, 500_000_000);
        assert!(zip.entries[2].encrypted);
    }

    #[test]
    fn folders_come_from_the_names_below_them() {
        let names: &[&[u8]] = &[b"a/b/one", b"a/two", b"a/", b"top", b"../up"];
        let zip = read_archive(&mut Cursor::new(archive(names, b""))).unwrap();
        let list = |folder| {
            let (folders, files) = children(&zip.entries, folder);
            let files: Vec<_> = files.iter().map(|entry| entry.name.as_str()).collect();
            (folders, files)
        };
        assert_eq!(list(""), (vec!["..", "a"], vec!["top"]));
        assert_eq!(list("a/"), (vec!["b"], vec!["a/two"]));
        assert_eq!(list("a/b/"), (vec![], vec!["a/b/one"]));
    }

    #[test]
    fn validates_limits_footer_and_directory_offsets() {
        let rows = vec![b"file.txt".as_slice(); MAX_NAMES + 1];
        let file = archive(&rows, b"");
        let p = read_archive(&mut Cursor::new(&file)).unwrap();
        assert_eq!(p.entries.len(), MAX_NAMES);
        assert_eq!(p.total, MAX_NAMES + 1);
        assert!(read_archive(&mut Cursor::new(&file[..file.len() - 1])).is_err());
        let mut malformed = file.clone();
        let end = malformed.len() - END_LEN;
        malformed[end + 16..end + 20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read_archive(&mut Cursor::new(malformed)), Err(UNSUPPORTED));
        let mut oversized = file;
        oversized[end + 12..end + 16]
            .copy_from_slice(&((MAX_DIRECTORY_BYTES + 1) as u32).to_le_bytes());
        assert_eq!(read_archive(&mut Cursor::new(oversized)), Err(TOO_LARGE));
    }
}
