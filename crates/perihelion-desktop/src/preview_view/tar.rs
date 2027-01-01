//! The names in a TAR archive, plain or gzipped, read from its headers. Entries'
//! contents are passed over, and nothing is written out.

use std::collections::HashMap;
use std::io::{Read, Seek};
use std::time::{Duration, Instant};

use flate2::read::MultiGzDecoder;

use super::zip_directory::{Archive, Entry, display_name};

const BLOCK: usize = 512;
/// As many names as a ZIP listing keeps.
const NAMES: usize = 10_000;
/// What is read at most once decompressed, and for how long.
const EXPANDED: u64 = 1024 * 1024 * 1024;
const TIME: Duration = Duration::from_secs(5);
/// A header's long name, and a metadata record.
const NAME_BYTES: usize = 1024;
const METADATA_BYTES: u64 = 64 * 1024;
const TOO_SLOW: &str = "This file took too long to preview.";
const LABEL: &str = "TAR directory · contents aren’t opened or extracted";

const HEADER: &str = "The TAR header is damaged.";
const ENTRY: &str = "An archive entry is too large or damaged.";
const METADATA: &str = "The TAR metadata is damaged.";

pub(super) fn load(file: impl Read + Seek) -> Result<Archive, String> {
    load_until(file, Instant::now() + TIME)
}

fn load_until(mut file: impl Read + Seek, until: Instant) -> Result<Archive, String> {
    let mut magic = Vec::new();
    (&mut file)
        .take(2)
        .read_to_end(&mut magic)
        .and_then(|_| file.rewind())
        .map_err(|error| error.to_string())?;
    if magic == [0x1f, 0x8b] {
        list(MultiGzDecoder::new(Timed(file, until)), EXPANDED, until)
    } else {
        list(file, EXPANDED, until)
    }
    .map_err(str::to_owned)
}

/// The compressed file, which is not read past the deadline: one read of the
/// decoder goes through any number of members that hold nothing.
struct Timed<R>(R, Instant);

impl<R: Read> Read for Timed<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if Instant::now() > self.1 {
            return Err(std::io::Error::other(TOO_SLOW));
        }
        self.0.read(buffer)
    }
}

struct Tar<R> {
    input: R,
    left: u64,
    until: Instant,
}

impl<R: Read> Tar<R> {
    /// Fills `buffer`, or says that the archive ends here.
    fn fill(&mut self, buffer: &mut [u8]) -> Result<bool, &'static str> {
        if buffer.len() as u64 > self.left {
            return Err("This archive expands to more than the preview reads.");
        }
        if Instant::now() > self.until {
            return Err(TOO_SLOW);
        }
        self.left -= buffer.len() as u64;
        let mut read = 0;
        while read < buffer.len() {
            match self.input.read(&mut buffer[read..]) {
                Ok(0) if read == 0 => return Ok(false),
                Ok(0) => return Err(ENTRY),
                Ok(count) => read += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) if Instant::now() > self.until => return Err(TOO_SLOW),
                Err(_) => return Err("Could not decompress this archive."),
            }
        }
        Ok(true)
    }

    /// The content of an entry of `size` bytes, or nothing of it, and the rest
    /// of its last block.
    fn content(&mut self, size: u64, keep: bool) -> Result<Vec<u8>, &'static str> {
        let mut kept = Vec::new();
        let mut left = size.checked_next_multiple_of(BLOCK as u64).ok_or(ENTRY)?;
        let mut buffer = [0; 32 * BLOCK];
        while left > 0 {
            let part = &mut buffer[..left.min(32 * BLOCK as u64) as usize];
            if !self.fill(part)? {
                return Err(ENTRY);
            }
            if keep {
                kept.extend_from_slice(part);
            }
            left -= part.len() as u64;
        }
        kept.truncate(size as usize);
        Ok(kept)
    }
}

/// A numeric field: octal digits, or GNU's binary form for large values.
fn number(field: &[u8]) -> Result<u64, &'static str> {
    if field.first().is_some_and(|first| first & 0x80 != 0) {
        if field[0] & 0x40 != 0 {
            return Err(HEADER);
        }
        return field
            .iter()
            .enumerate()
            .try_fold(0u64, |value, (at, byte)| {
                let byte = if at == 0 { byte & 0x3f } else { *byte };
                value
                    .checked_mul(256)
                    .map(|value| value + u64::from(byte))
                    .ok_or(HEADER)
            });
    }
    let text = std::str::from_utf8(field.split(|byte| *byte == 0).next().unwrap_or_default())
        .map_err(|_| HEADER)?
        .trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| HEADER)
}

/// Historic tars summed the header's bytes as signed, so either sum does.
fn checksum_holds(header: &[u8; BLOCK], stored: u64) -> bool {
    let (mut unsigned, mut signed) = (0i64, 0i64);
    for (at, byte) in header.iter().enumerate() {
        let byte = if (148..156).contains(&at) {
            b' '
        } else {
            *byte
        };
        unsigned += i64::from(byte);
        signed += i64::from(byte as i8);
    }
    let stored = i64::try_from(stored).unwrap_or(-1);
    stored == unsigned || (stored != 0 && stored == signed)
}

fn string(field: &[u8]) -> &[u8] {
    field.split(|byte| *byte == 0).next().unwrap_or_default()
}

/// The `path` and `size` of pax records, each `length key=value\n`.
fn pax(mut records: &[u8]) -> Result<(Option<Vec<u8>>, Option<u64>), &'static str> {
    let (mut path, mut size) = (None, None);
    while !records.is_empty() {
        let space = records.iter().position(|b| *b == b' ').ok_or(METADATA)?;
        let length: usize = std::str::from_utf8(&records[..space])
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or(METADATA)?;
        if length <= space + 1 || length > records.len() || records[length - 1] != b'\n' {
            return Err(METADATA);
        }
        let record = &records[space + 1..length - 1];
        let equals = record.iter().position(|b| *b == b'=').ok_or(METADATA)?;
        let value = &record[equals + 1..];
        match &record[..equals] {
            b"path" => path = Some(value.to_vec()),
            b"size" => {
                size = Some(
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|value| value.parse().ok())
                        .ok_or(METADATA)?,
                );
            }
            _ => {}
        }
        records = &records[length..];
    }
    Ok((path, size))
}

fn list(input: impl Read, expanded: u64, until: Instant) -> Result<Archive, &'static str> {
    let mut tar = Tar {
        input,
        left: expanded,
        until,
    };
    let mut entries: Vec<Entry> = Vec::new();
    // Where each name is: one appended again replaces the earlier.
    let mut places: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut total = 0;
    // What the metadata before a member says about it.
    let (mut long, mut size_said) = (None::<Vec<u8>>, None::<u64>);
    let mut header = [0; BLOCK];
    let mut first = true;
    loop {
        if !tar.fill(&mut header)? {
            // Without even one header this is no archive.
            if first {
                return Err(HEADER);
            }
            break;
        }
        first = false;
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        if !checksum_holds(&header, number(&header[148..156])?) {
            return Err(HEADER);
        }
        let kind = header[156];
        let metadata = matches!(kind, b'L' | b'K' | b'x' | b'g');
        let size = match size_said.filter(|_| !metadata) {
            Some(size) => size,
            None => number(&header[124..136])?,
        };
        if metadata {
            if size > METADATA_BYTES {
                return Err("Archive metadata is too large.");
            }
            let content = tar.content(size, true)?;
            match kind {
                b'L' => long = Some(string(&content).to_vec()),
                b'x' => {
                    let (path, size) = pax(&content)?;
                    long = path.or(long);
                    size_said = size;
                }
                _ => {}
            }
            continue;
        }
        let mut name = long.take().unwrap_or_else(|| {
            let name = string(&header[..100]);
            let prefix = string(&header[345..500]);
            if &header[257..265] == b"ustar\x0000" && !prefix.is_empty() {
                [prefix, b"/", name].concat()
            } else {
                name.to_vec()
            }
        });
        size_said = None;
        if name.len() > NAME_BYTES {
            return Err(ENTRY);
        }
        // Symbolic links and devices are not listed, as T3 Code does not.
        let directory = kind == b'5' || (matches!(kind, 0 | b'0') && name.ends_with(b"/"));
        let listed = directory || matches!(kind, 0 | b'0' | b'7' | b'1');
        tar.content(if kind == b'1' { 0 } else { size }, false)?;
        while name.starts_with(b"./") {
            name.drain(..2);
        }
        if !listed || name.is_empty() || name == b"." {
            continue;
        }
        if directory && !name.ends_with(b"/") {
            name.push(b'/');
        }
        let entry = Entry {
            name: display_name(&name),
            packed: None,
            unpacked: if directory || kind == b'1' { 0 } else { size },
            directory,
            encrypted: false,
            method: 0,
            offset: 0,
            crc: 0,
        };
        match places.get(&name) {
            Some(&at) => entries[at] = entry,
            None if entries.len() < NAMES => {
                places.insert(name, entries.len());
                entries.push(entry);
                total += 1;
            }
            None => total += 1,
        }
    }
    Ok(Archive {
        total,
        entries,
        label: LABEL,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write as _};

    fn member(name: &str, kind: u8, content: &[u8]) -> Vec<u8> {
        let mut header = [0; BLOCK];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
        header[156] = kind;
        header[257..265].copy_from_slice(b"ustar\x0000");
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(content);
        bytes.resize(bytes.len().next_multiple_of(BLOCK), 0);
        bytes
    }

    fn archive() -> Vec<u8> {
        let long = "folder/".to_owned() + &"n".repeat(150);
        let record = format!("path={long}\n");
        let record = format!("{} {record}", record.len() + 4);
        [
            member("./", b'5', b""),
            member("./folder/", b'5', b""),
            member("./folder/a.txt", b'0', b"first"),
            member("x", b'x', record.as_bytes()),
            member("cut", b'0', &[b'z'; 700]),
            member("link", b'2', b""),
            member("./folder/a.txt", b'0', b"second!"),
            vec![0; 2 * BLOCK],
        ]
        .concat()
    }

    fn names(archive: &Archive) -> Vec<(&str, u64)> {
        archive
            .entries
            .iter()
            .map(|entry| (&entry.name[..], entry.unpacked))
            .collect()
    }

    #[test]
    fn a_tar_and_a_tar_gz_are_listed_alike() {
        let bytes = archive();
        let listed = load(Cursor::new(&bytes[..])).unwrap();
        let long = "folder/".to_owned() + &"n".repeat(150);
        assert_eq!(
            names(&listed),
            [("folder/", 0), ("folder/a.txt", 7), (&long[..], 700)]
        );
        assert_eq!(listed.total, 3);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&bytes).unwrap();
        assert_eq!(load(Cursor::new(gz.finish().unwrap())).unwrap(), listed);
    }

    #[test]
    fn a_cut_lying_or_endless_archive_says_why() {
        let bytes = archive();
        let until = Instant::now() + TIME;
        assert_eq!(load(Cursor::new(&bytes[..1200])).unwrap_err(), ENTRY);
        assert_eq!(load(Cursor::new(b"words")).unwrap_err(), ENTRY);
        assert_eq!(load(Cursor::new([1; 600])).unwrap_err(), HEADER);
        // A size far past what follows.
        let mut lying = member("big", b'0', b"");
        lying[124..136].copy_from_slice(b"77777777777\0");
        lying[148..156].fill(b' ');
        let sum: u32 = lying.iter().take(BLOCK).map(|byte| u32::from(*byte)).sum();
        lying[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert!(list(&lying[..], EXPANDED, until).is_err());
        assert!(
            list(&bytes[..], 1024, until)
                .unwrap_err()
                .contains("expands")
        );
        assert!(
            list(&bytes[..], EXPANDED, Instant::now() - TIME)
                .unwrap_err()
                .contains("too long")
        );
        assert_eq!(number(b"\x80\0\0\x01\0\0").unwrap(), 65_536);
    }

    #[test]
    fn members_that_hold_nothing_end_at_the_deadline() {
        let empty = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default())
            .finish()
            .unwrap();
        let mut file = Cursor::new(empty.repeat(1_000_000));
        let until = Instant::now() + Duration::from_millis(20);
        assert_eq!(load_until(&mut file, until).unwrap_err(), TOO_SLOW);
        // Not only once the decoder gave something back.
        assert!(file.position() < file.get_ref().len() as u64);
    }
}
