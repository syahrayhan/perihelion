//! The zipped XML of an Office or OpenDocument file, read within limits. Nothing
//! is written out, no link is followed and no entity is defined: a document with
//! a DTD is refused.

use std::borrow::Cow;
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};

use super::zip_directory::{self, Archive};

/// T3 Code's limit on an Office file.
const FILE_CAP: u64 = 50 * 1024 * 1024;
/// One part, and all the parts read from one file, once expanded.
const PART_CAP: usize = 16 * 1024 * 1024;
const TOTAL_CAP: usize = 64 * 1024 * 1024;
/// The same for a spreadsheet, whose sheets are far larger than other parts.
const SHEET_PART_CAP: usize = 64 * 1024 * 1024;
const SHEET_TOTAL_CAP: usize = 128 * 1024 * 1024;
/// How long reading the parts of a file may take, and going through one of them.
const TIME: Duration = Duration::from_secs(5);
const TOO_SLOW: &str = "This file took too long to preview.";

pub(super) const INVALID: &str = "This file is damaged or is not a valid Office document.";
const BAD_XML: &str = "This document contains invalid or unsupported XML.";

/// Whether `why` says that a limit came, rather than that the file is wrong.
pub(super) fn is_limit(why: &str) -> bool {
    why == TOO_SLOW || why == zip_directory::EXPANDED_TOO_LARGE
}

pub(super) trait Source: Read + Seek {}
impl<T: Read + Seek> Source for T {}

pub(super) struct Package<'a> {
    input: &'a mut dyn Source,
    archive: Archive,
    read: usize,
    part_cap: usize,
    total_cap: usize,
    until: Instant,
}

impl<'a> Package<'a> {
    pub(super) fn open(input: &'a mut dyn Source) -> Result<Self, String> {
        let size = input.seek(SeekFrom::End(0)).map_err(|_| INVALID)?;
        if size > FILE_CAP {
            return Err("This file is too large to preview.".into());
        }
        let archive = zip_directory::load(&mut *input).map_err(|_| INVALID)?;
        if archive.total > archive.entries.len() {
            return Err("This file contains too many archive entries to preview.".into());
        }
        Ok(Self {
            input,
            archive,
            read: 0,
            part_cap: PART_CAP,
            total_cap: TOTAL_CAP,
            until: Instant::now() + TIME,
        })
    }

    /// With the limits of a spreadsheet.
    pub(super) fn spreadsheet(mut self) -> Self {
        (self.part_cap, self.total_cap) = (SHEET_PART_CAP, SHEET_TOTAL_CAP);
        self
    }

    /// The part called `name`, or `None` when the file has no such part.
    pub(super) fn part(&mut self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(entry) = self.archive.entries.iter().find(|entry| entry.name == name) else {
            return Ok(None);
        };
        if Instant::now() > self.until {
            return Err(TOO_SLOW.into());
        }
        let cap = self.part_cap.min(self.total_cap - self.read);
        let bytes = zip_directory::member(&mut self.input, entry, cap)?;
        self.read += bytes.len();
        Ok(Some(bytes))
    }

    /// [`Self::part`] that has to be there.
    pub(super) fn required(&mut self, name: &str) -> Result<Vec<u8>, String> {
        self.part(name)?.ok_or_else(|| INVALID.into())
    }

    /// The relationships of the part `name`, as ids and the parts they name.
    /// Links that leave the file are left out.
    pub(super) fn relations(&mut self, name: &str) -> Result<Vec<(String, String)>, String> {
        let (folder, file) = name.rsplit_once('/').unwrap_or(("", name));
        let mut relations = Vec::new();
        let Some(xml) = self.part(&resolve(folder, &format!("_rels/{file}.rels")))? else {
            return Ok(relations);
        };
        walk(&xml, |node| {
            if let Node::Open(tag) = node
                && tag.name() == "Relationship"
                && tag.attr("TargetMode").as_deref() != Some("External")
                && let (Some(id), Some(target)) = (tag.attr("Id"), tag.attr("Target"))
            {
                relations.push((id.into_owned(), resolve(folder, &target)));
            }
            Ok(())
        })?;
        Ok(relations)
    }
}

/// The part `target` names, seen from `folder`. It is only ever looked up in the
/// archive's own list, never on disk.
pub(super) fn resolve(folder: &str, target: &str) -> String {
    let (folder, target) = match target.strip_prefix('/') {
        Some(rooted) => ("", rooted),
        None => (folder, target),
    };
    let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// An element as it starts, with names taken without their prefix.
pub(super) struct Tag<'a>(BytesStart<'a>);

impl Tag<'_> {
    pub(super) fn name(&self) -> &str {
        let name = std::str::from_utf8(self.0.name().into_inner()).unwrap_or_default();
        name.rsplit_once(':').map_or(name, |(_, local)| local)
    }

    fn find(&self, wanted: impl Fn(&str) -> bool) -> Option<Cow<'_, str>> {
        // Without the duplicate check, which is quadratic in the attributes.
        self.0
            .attributes()
            .with_checks(false)
            .flatten()
            .find(|attribute| std::str::from_utf8(attribute.key.into_inner()).is_ok_and(&wanted))?
            .normalized_value(XmlVersion::Implicit1_0)
            .ok()
    }

    /// The attribute called `name`, whatever its prefix.
    pub(super) fn attr(&self, name: &str) -> Option<Cow<'_, str>> {
        self.find(|key| key.rsplit_once(':').map_or(key, |(_, local)| local) == name)
    }

    /// The attribute called `name` that has a prefix, such as `r:id` beside `id`.
    pub(super) fn prefixed(&self, name: &str) -> Option<Cow<'_, str>> {
        self.find(|key| {
            key.rsplit_once(':')
                .is_some_and(|(prefix, local)| local == name && prefix != "xmlns")
        })
    }
}

pub(super) enum Node<'a> {
    Open(Tag<'a>),
    /// An element ends; one without content ends right after it starts.
    Close(&'a str),
    Text(&'a str),
}

/// Calls `visit` for each element and run of text of `xml`, in order.
pub(super) fn walk(
    xml: &[u8],
    visit: impl FnMut(Node<'_>) -> Result<(), String>,
) -> Result<(), String> {
    walk_until(xml, Instant::now() + TIME, visit)
}

fn walk_until(
    xml: &[u8],
    until: Instant,
    mut visit: impl FnMut(Node<'_>) -> Result<(), String>,
) -> Result<(), String> {
    let text = std::str::from_utf8(xml).map_err(|_| BAD_XML)?;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut depth = 0usize;
    for event in 1usize.. {
        if event % 1024 == 0 && Instant::now() > until {
            return Err(TOO_SLOW.into());
        }
        match reader.read_event().map_err(|_| BAD_XML)? {
            Event::Start(start) => {
                depth += 1;
                visit(Node::Open(Tag(start)))?;
            }
            Event::Empty(start) => {
                let name = start.name();
                let name = std::str::from_utf8(name.into_inner()).map_err(|_| BAD_XML)?;
                let name = name.rsplit_once(':').map_or(name, |(_, local)| local);
                visit(Node::Open(Tag(start.borrow())))?;
                visit(Node::Close(name))?;
            }
            Event::End(end) => {
                depth = depth.checked_sub(1).ok_or(BAD_XML)?;
                let name = end.name();
                let name = std::str::from_utf8(name.into_inner()).map_err(|_| BAD_XML)?;
                visit(Node::Close(
                    name.rsplit_once(':').map_or(name, |(_, local)| local),
                ))?;
            }
            Event::Text(part) => visit(Node::Text(&part.decode().map_err(|_| BAD_XML)?))?,
            Event::CData(part) => visit(Node::Text(&part.decode().map_err(|_| BAD_XML)?))?,
            Event::GeneralRef(reference) => {
                let character = match reference.resolve_char_ref().map_err(|_| BAD_XML)? {
                    Some(character) => character,
                    None => match &*reference.decode().map_err(|_| BAD_XML)? {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        "apos" => '\'',
                        _ => return Err(BAD_XML.into()),
                    },
                };
                visit(Node::Text(character.encode_utf8(&mut [0; 4])))?;
            }
            Event::DocType(_) => return Err(BAD_XML.into()),
            Event::Decl(_) | Event::PI(_) | Event::Comment(_) => {}
            // A part that stops in the middle of an element is not the document.
            Event::Eof if depth == 0 => return Ok(()),
            Event::Eof => return Err(BAD_XML.into()),
        }
    }
    unreachable!("the events of a part end")
}

/// A zip of `parts` for the tests of the previews, deflated.
#[cfg(test)]
pub(super) fn zipped(parts: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write as _;
    let (mut bytes, mut directory) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let mut deflate =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        deflate.write_all(data).unwrap();
        let packed = deflate.finish().unwrap();
        let offset = bytes.len() as u32;
        let sizes = [packed.len() as u32, data.len() as u32];
        bytes.extend(b"PK\x03\x04\x14\0\0\0\x08\0\0\0\0\0\0\0\0\0");
        bytes.extend(sizes.iter().flat_map(|size| size.to_le_bytes()));
        bytes.extend((name.len() as u16).to_le_bytes());
        bytes.extend([0; 2]);
        bytes.extend(name.as_bytes());
        bytes.extend(&packed);
        directory.extend(b"PK\x01\x02\x14\0\x14\0\0\0\x08\0\0\0\0\0\0\0\0\0");
        directory.extend(sizes.iter().flat_map(|size| size.to_le_bytes()));
        directory.extend((name.len() as u16).to_le_bytes());
        directory.extend([0; 12]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let start = bytes.len() as u32;
    bytes.extend(&directory);
    bytes.extend(b"PK\x05\x06\0\0\0\0");
    bytes.extend((parts.len() as u16).to_le_bytes());
    bytes.extend((parts.len() as u16).to_le_bytes());
    bytes.extend((directory.len() as u32).to_le_bytes());
    bytes.extend(start.to_le_bytes());
    bytes.extend([0; 2]);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn text(xml: &[u8]) -> Result<String, String> {
        let mut out = String::new();
        walk(xml, |node| {
            if let Node::Text(part) = node {
                out.push_str(part);
            }
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn references_are_read_and_a_dtd_is_refused() {
        assert_eq!(
            text(b"<a>x &amp; &#65;<![CDATA[<]]></a>").unwrap(),
            "x & A<"
        );
        let bomb = br#"<?xml version="1.0"?><!DOCTYPE a [<!ENTITY b "bbbbbbbbbb"><!ENTITY c "&b;&b;&b;&b;&b;&b;&b;&b;">]><a>&c;</a>"#;
        assert_eq!(text(bomb), Err(BAD_XML.into()));
        assert_eq!(text(b"<a>&c;</a>"), Err(BAD_XML.into()));
        assert_eq!(text(b"<a><b>cut"), Err(BAD_XML.into()));
    }

    #[test]
    fn a_part_is_read_within_its_limit_whatever_the_file_says() {
        let file = zipped(&[("a/b.xml", &[b'x'; 4096])]);
        let mut input = Cursor::new(file.clone());
        let mut package = Package::open(&mut input).unwrap();
        assert_eq!(package.required("a/b.xml").unwrap().len(), 4096);
        assert_eq!(package.part("missing").unwrap(), None);

        // A directory that claims one byte: the limit holds against what comes out.
        let mut lying = file.clone();
        let at = lying.windows(4).position(|w| w == b"PK\x01\x02").unwrap() + 24;
        lying[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
        let mut input = Cursor::new(lying);
        let archive = zip_directory::load(&mut input).unwrap();
        let out = zip_directory::member(&mut input, &archive.entries[0], 1000);
        assert_eq!(
            out,
            Err("The expanded document is too large to preview safely.")
        );

        let mut input = Cursor::new(&file[..file.len() - 9]);
        assert_eq!(Package::open(&mut input).err(), Some(INVALID.to_owned()));
    }

    #[test]
    fn reading_ends_at_its_deadline() {
        let xml = format!("<a>{}</a>", "<b/>".repeat(2000));
        let past = Instant::now() - Duration::from_secs(1);
        let ignore = |_: Node<'_>| Ok(());
        assert_eq!(
            walk_until(xml.as_bytes(), past, ignore),
            Err(TOO_SLOW.into())
        );
        assert_eq!(walk(xml.as_bytes(), ignore), Ok(()));
        let file = zipped(&[("a.xml", b"<a/>")]);
        let mut input = Cursor::new(file);
        let mut package = Package::open(&mut input).unwrap();
        package.until = past;
        assert_eq!(package.required("a.xml"), Err(TOO_SLOW.into()));
    }

    #[test]
    fn a_target_stays_inside_the_archive() {
        assert_eq!(resolve("ppt/slides", "../media/a.png"), "ppt/media/a.png");
        assert_eq!(resolve("xl", "/xl/sheet1.xml"), "xl/sheet1.xml");
        assert_eq!(resolve("xl", "../../../etc/passwd"), "etc/passwd");
    }
}
