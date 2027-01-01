//! Opening password-protected files, as T3 Code does: ZIP members (ZipCrypto
//! and WinZip AES), Office documents and OpenDocument files. Nothing decrypted
//! is written to disk, and what comes out is held to the preview's limits.

use std::io::{Cursor, Read};
use std::num::NonZeroU32;

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::{digest, hmac, pbkdf2};

use super::package::{Node, walk};
use super::zip_directory::{self, Entry};

/// Why a password-protected file did not open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    Password,
    Why(&'static str),
}

impl Refused {
    pub(super) fn why(self) -> &'static str {
        match self {
            Self::Password => "Incorrect password. Try again.",
            Self::Why(why) => why,
        }
    }
}

pub(super) const UNSUPPORTED: Refused =
    Refused::Why("This file uses an encryption the preview cannot read.");
const DAMAGED: Refused = Refused::Why("This password-protected file is damaged.");
const TOO_LARGE: Refused = Refused::Why(zip_directory::EXPANDED_TOO_LARGE);

/// T3 Code's limit on an Office file, before and after it is opened.
pub(super) const FILE_CAP: usize = 50 * 1024 * 1024;
/// How often a password may be hashed, as in T3 Code.
const MAX_SPINS: u32 = 1_000_000;
/// The same for all parts of one OpenDocument file together.
const MAX_ROUNDS: u64 = 4_000_000;

const COMPOUND: &[u8] = &[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, Refused> {
    let bytes = bytes.get(at..at + 2).ok_or(DAMAGED)?;
    Ok(u16::from_le_bytes(bytes.try_into().unwrap()))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, Refused> {
    let bytes = bytes.get(at..at + 4).ok_or(DAMAGED)?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn blocks(key: &[u8], data: &mut [u8], decrypt: bool) -> Result<(), Refused> {
    fn run<C: BlockEncrypt + BlockDecrypt + KeyInit>(
        key: &[u8],
        data: &mut [u8],
        decrypt: bool,
    ) -> Result<(), Refused> {
        let cipher = <C as KeyInit>::new_from_slice(key).map_err(|_| DAMAGED)?;
        for block in data.as_chunks_mut::<16>().0 {
            let block = GenericArray::from_mut_slice(block);
            if decrypt {
                cipher.decrypt_block(block);
            } else {
                cipher.encrypt_block(block);
            }
        }
        Ok(())
    }
    if !data.len().is_multiple_of(16) {
        return Err(DAMAGED);
    }
    match key.len() {
        16 => run::<aes::Aes128>(key, data, decrypt),
        24 => run::<aes::Aes192>(key, data, decrypt),
        32 => run::<aes::Aes256>(key, data, decrypt),
        _ => Err(UNSUPPORTED),
    }
}

/// AES-CBC without padding.
fn cbc(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, Refused> {
    if iv.len() != 16 {
        return Err(DAMAGED);
    }
    let mut plain = data.to_vec();
    blocks(key, &mut plain, true)?;
    for (byte, before) in plain.iter_mut().zip(iv.iter().chain(data)) {
        *byte ^= before;
    }
    Ok(plain)
}

fn hash(algorithm: &'static digest::Algorithm, parts: &[&[u8]]) -> Vec<u8> {
    let mut context = digest::Context::new(algorithm);
    for part in parts {
        context.update(part);
    }
    context.finish().as_ref().to_vec()
}

// ---- ZIP members ----

const CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut at = 0;
    while at < 256 {
        let mut value = at as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 {
                0xedb8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[at] = value;
        at += 1;
    }
    table
};

/// The stream cipher of the first ZIP encryption, "ZipCrypto".
struct ZipCrypto([u32; 3]);

impl ZipCrypto {
    fn new(password: &[u8]) -> Self {
        let mut keys = Self([0x1234_5678, 0x2345_6789, 0x3456_7890]);
        for &byte in password {
            keys.take(byte);
        }
        keys
    }

    fn take(&mut self, byte: u8) {
        let crc = |crc: u32, byte: u8| CRC[usize::from(crc as u8 ^ byte)] ^ (crc >> 8);
        let [a, b, c] = &mut self.0;
        *a = crc(*a, byte);
        *b = b
            .wrapping_add(*a & 0xff)
            .wrapping_mul(134_775_813)
            .wrapping_add(1);
        *c = crc(*c, (*b >> 24) as u8);
    }

    fn decrypt(&mut self, data: &mut [u8]) {
        for byte in data {
            let low = (self.0[2] | 2) as u16;
            *byte ^= (low.wrapping_mul(low ^ 1) >> 8) as u8;
            self.take(*byte);
        }
    }
}

/// An encrypted member as its local header describes it.
pub(super) struct Sealed<'a> {
    pub method: u16,
    pub extra: &'a [u8],
    /// The byte ZipCrypto's header ends in when the password is right.
    pub check: u8,
}

/// The compressed bytes of an encrypted member, how they are compressed, and
/// whether the member's CRC is to be checked.
pub(super) fn member(
    sealed: &Sealed,
    mut data: Vec<u8>,
    password: &str,
) -> Result<(Vec<u8>, u16, bool), Refused> {
    if sealed.method != 99 {
        if data.len() < 12 {
            return Err(DAMAGED);
        }
        let mut keys = ZipCrypto::new(password.as_bytes());
        keys.decrypt(&mut data);
        if data[11] != sealed.check {
            return Err(Refused::Password);
        }
        data.drain(..12);
        return Ok((data, sealed.method, true));
    }
    // The AES field of WinZip: version, "AE", strength and the real method.
    let mut extra = sealed.extra;
    let field = loop {
        let (id, size) = (u16_at(extra, 0)?, usize::from(u16_at(extra, 2)?));
        let body = extra.get(4..4 + size).ok_or(DAMAGED)?;
        if id == 0x9901 {
            break body;
        }
        extra = &extra[4 + size..];
    };
    let version = u16_at(field, 0)?;
    let strength = usize::from(*field.get(4).ok_or(DAMAGED)?);
    let method = u16_at(field, 5)?;
    if !(1..=3).contains(&strength) {
        return Err(UNSUPPORTED);
    }
    let (salt_len, key_len) = (4 + 4 * strength, 8 + 8 * strength);
    let body = salt_len + 2;
    if data.len() < body + 10 {
        return Err(DAMAGED);
    }
    let mut keys = vec![0; key_len * 2 + 2];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA1,
        NonZeroU32::new(1000).unwrap(),
        &data[..salt_len],
        password.as_bytes(),
        &mut keys,
    );
    if keys[key_len * 2..] != data[salt_len..body] {
        return Err(Refused::Password);
    }
    let end = data.len() - 10;
    let key = hmac::Key::new(
        hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        &keys[key_len..key_len * 2],
    );
    if hmac::sign(&key, &data[body..end]).as_ref()[..10] != data[end..] {
        return Err(DAMAGED);
    }
    let mut plain = data[body..end].to_vec();
    // Counter mode, the counter little-endian from 1.
    let mut counters = vec![0; plain.len().div_ceil(16) * 16];
    for (count, block) in counters.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        *block = (count as u128 + 1).to_le_bytes();
    }
    blocks(&keys[..key_len], &mut counters, false)?;
    for (byte, stream) in plain.iter_mut().zip(counters) {
        *byte ^= stream;
    }
    Ok((plain, method, version == 1))
}

// ---- Office documents: a compound file around the encrypted package ----

/// The streams of a compound file (MS-CFB), read within the file's own size.
struct Compound<'a> {
    data: &'a [u8],
    sector: usize,
    fat: Vec<u32>,
    directory: Vec<u8>,
}

impl<'a> Compound<'a> {
    fn open(data: &'a [u8]) -> Result<Self, Refused> {
        if !data.starts_with(COMPOUND) {
            return Err(DAMAGED);
        }
        let shift = u16_at(data, 30)?;
        if shift != 9 && shift != 12 {
            return Err(DAMAGED);
        }
        let mut file = Self {
            data,
            sector: 1 << shift,
            fat: Vec::new(),
            directory: Vec::new(),
        };
        let most = data.len() / file.sector;
        let count = u32_at(data, 44)? as usize;
        if count > most {
            return Err(DAMAGED);
        }
        // The first 109 sectors of the table are named in the header, the
        // others in a chain of sectors of their own.
        let mut named = Vec::with_capacity(count);
        for at in 0..count.min(109) {
            named.push(u32_at(data, 76 + at * 4)?);
        }
        let mut next = u32_at(data, 68)?;
        while named.len() < count {
            let sector = file.sector(next)?;
            let ids = file.sector / 4 - 1;
            for at in 0..ids.min(count - named.len()) {
                named.push(u32_at(sector, at * 4)?);
            }
            next = u32_at(sector, ids * 4)?;
        }
        for id in named {
            let sector = file.sector(id)?;
            file.fat
                .extend((sector.as_chunks::<4>().0.iter()).map(|id| u32::from_le_bytes(*id)));
        }
        file.directory = file.chain(u32_at(data, 48)?, data.len())?;
        Ok(file)
    }

    fn sector(&self, id: u32) -> Result<&'a [u8], Refused> {
        let start = (id as usize + 1).checked_mul(self.sector).ok_or(DAMAGED)?;
        self.data.get(start..start + self.sector).ok_or(DAMAGED)
    }

    /// The sectors from `first` on, at most `cap` bytes of them.
    fn chain(&self, first: u32, cap: usize) -> Result<Vec<u8>, Refused> {
        let (mut id, mut bytes) = (first, Vec::new());
        // The marker of a chain's end; a loop fills `cap` and stops there.
        while id != 0xffff_fffe {
            if bytes.len() >= cap {
                return Err(DAMAGED);
            }
            bytes.extend_from_slice(self.sector(id)?);
            id = *self.fat.get(id as usize).ok_or(DAMAGED)?;
        }
        Ok(bytes)
    }

    fn stream(&self, name: &str) -> Result<Option<Vec<u8>>, Refused> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let Some(entry) = self.directory.as_chunks::<128>().0.iter().find(|entry| {
            let length = usize::from(u16::from_le_bytes([entry[64], entry[65]]));
            entry[66] == 2 && length == name.len() + 2 && entry.starts_with(&name)
        }) else {
            return Ok(None);
        };
        let (first, size) = (u32_at(entry, 116)?, u32_at(entry, 120)? as usize);
        if size > self.data.len() {
            return Err(DAMAGED);
        }
        // Small streams are in sectors of 64 bytes inside the root's stream.
        let mut bytes = if size >= u32_at(self.data, 56)? as usize {
            self.chain(first, size + self.sector)?
        } else {
            let root = self.directory.get(..128).ok_or(DAMAGED)?;
            let inside = self.chain(u32_at(root, 116)?, self.data.len())?;
            let table = self.chain(u32_at(self.data, 60)?, self.data.len())?;
            let (mut id, mut bytes) = (first, Vec::new());
            while id != 0xffff_fffe && bytes.len() < size {
                let start = (id as usize).checked_mul(64).ok_or(DAMAGED)?;
                bytes.extend_from_slice(inside.get(start..start + 64).ok_or(DAMAGED)?);
                id = u32_at(&table, start / 16)?;
            }
            bytes
        };
        if bytes.len() < size {
            return Err(DAMAGED);
        }
        bytes.truncate(size);
        Ok(Some(bytes))
    }
}

/// Whether `data` is an Office document that needs a password.
pub(super) fn is_locked_office(data: &[u8]) -> bool {
    Compound::open(data).is_ok_and(|file| {
        matches!(file.stream("EncryptionInfo"), Ok(Some(_)))
            && matches!(file.stream("EncryptedPackage"), Ok(Some(_)))
    })
}

/// The package inside an encrypted Office document.
pub(super) fn office(data: &[u8], password: &str) -> Result<Vec<u8>, Refused> {
    let file = Compound::open(data)?;
    let info = file.stream("EncryptionInfo")?.ok_or(DAMAGED)?;
    let package = file.stream("EncryptedPackage")?.ok_or(DAMAGED)?;
    let size = package.get(..8).ok_or(DAMAGED)?;
    let size = u64::from_le_bytes(size.try_into().unwrap());
    let body = &package[8..];
    if size > body.len() as u64 || size.div_ceil(16) * 16 != body.len() as u64 {
        return Err(DAMAGED);
    }
    if size > FILE_CAP as u64 {
        return Err(TOO_LARGE);
    }
    let password: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut plain = match (u16_at(&info, 0)?, u16_at(&info, 2)?) {
        (4, 4) => agile(&info, &package, &password)?,
        (2..=4, 2) => standard(&info, body, &password)?,
        _ => return Err(UNSUPPORTED),
    };
    plain.truncate(size as usize);
    Ok(plain)
}

/// `H(salt + password)`, then hashed `spins` times with the count before it.
fn spun(
    algorithm: &'static digest::Algorithm,
    salt: &[u8],
    password: &[u8],
    spins: u32,
) -> Vec<u8> {
    let mut value = hash(algorithm, &[salt, password]);
    for count in 0..spins {
        value = hash(algorithm, &[&count.to_le_bytes(), &value]);
    }
    value
}

/// Cut or filled to `length` with 0x36, as agile encryption sizes keys and IVs.
fn sized(mut bytes: Vec<u8>, length: usize) -> Vec<u8> {
    bytes.resize(length, 0x36);
    bytes
}

struct Agile {
    hash: &'static digest::Algorithm,
    mac: hmac::Algorithm,
    key: usize,
    salt: Vec<u8>,
}

fn decoded(value: Option<std::borrow::Cow<'_, str>>) -> Result<Vec<u8>, Refused> {
    STANDARD
        .decode(value.ok_or(DAMAGED)?.as_bytes())
        .map_err(|_| DAMAGED)
}

/// Office 2010 and later (MS-OFFCRYPTO 2.3.4.10).
fn agile(info: &[u8], package: &[u8], password: &[u8]) -> Result<Vec<u8>, Refused> {
    let mut data: Option<Result<Agile, Refused>> = None;
    let mut key: Option<Result<Agile, Refused>> = None;
    let (mut spins, mut verifier, mut expected, mut secret) =
        (None, Vec::new(), Vec::new(), Vec::new());
    let (mut mac_key, mut mac_value) = (Vec::new(), Vec::new());
    walk(info.get(8..).ok_or(DAMAGED)?, |node| {
        let Node::Open(tag) = node else {
            return Ok(());
        };
        let parameters = || {
            let (hash, mac) = match tag.attr("hashAlgorithm").as_deref() {
                Some("SHA1") => (
                    &digest::SHA1_FOR_LEGACY_USE_ONLY,
                    hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
                ),
                Some("SHA256") => (&digest::SHA256, hmac::HMAC_SHA256),
                Some("SHA384") => (&digest::SHA384, hmac::HMAC_SHA384),
                Some("SHA512") => (&digest::SHA512, hmac::HMAC_SHA512),
                _ => return Err(UNSUPPORTED),
            };
            let cbc = tag.attr("cipherAlgorithm").as_deref() == Some("AES")
                && tag.attr("cipherChaining").as_deref() == Some("ChainingModeCBC")
                && tag.attr("blockSize").as_deref() == Some("16");
            let key = tag.attr("keyBits").and_then(|bits| bits.parse().ok());
            let key = key.map(|bits: usize| bits / 8);
            match key {
                Some(key @ (16 | 24 | 32)) if cbc => Ok(Agile {
                    hash,
                    mac,
                    key,
                    salt: decoded(tag.attr("saltValue"))?,
                }),
                _ => Err(UNSUPPORTED),
            }
        };
        let value = |name| decoded(tag.attr(name)).unwrap_or_default();
        match tag.name() {
            "keyData" => data = Some(parameters()),
            // Also the name of a certificate's entry, which has no spin count.
            "encryptedKey" if tag.attr("spinCount").is_some() => {
                key = Some(parameters());
                spins = tag.attr("spinCount").and_then(|n| n.parse::<u32>().ok());
                verifier = value("encryptedVerifierHashInput");
                expected = value("encryptedVerifierHashValue");
                secret = value("encryptedKeyValue");
            }
            "dataIntegrity" => {
                mac_key = value("encryptedHmacKey");
                mac_value = value("encryptedHmacValue");
            }
            _ => {}
        }
        Ok(())
    })
    .map_err(|_| DAMAGED)?;
    let data = data.ok_or(DAMAGED)??;
    let key = key.ok_or(UNSUPPORTED)??;
    let spins = spins
        .filter(|&spins| spins <= MAX_SPINS)
        .ok_or(UNSUPPORTED)?;
    let spun = spun(key.hash, &key.salt, password, spins);
    let open = |value: &[u8], block: [u8; 8]| {
        let derived = sized(hash(key.hash, &[&spun, &block]), key.key);
        cbc(&derived, &sized(key.salt.clone(), 16), value)
    };
    let verifier = open(&verifier, [0xfe, 0xa7, 0xd2, 0x76, 0x3b, 0x4b, 0x9e, 0x79])?;
    let expected = open(&expected, [0xd7, 0xaa, 0x0f, 0x6d, 0x30, 0x61, 0x34, 0x4e])?;
    let actual = hash(key.hash, &[verifier.get(..key.salt.len()).ok_or(DAMAGED)?]);
    if expected.get(..actual.len()) != Some(&actual) {
        return Err(Refused::Password);
    }
    let mut opened = open(&secret, [0x14, 0x6e, 0x0b, 0xe7, 0xab, 0xac, 0xd0, 0xd6])?;
    if opened.len() < data.key {
        return Err(DAMAGED);
    }
    opened.truncate(data.key);
    let part = |block: &[u8], value: &[u8]| {
        let iv = sized(hash(data.hash, &[&data.salt, block]), 16);
        cbc(&opened, &iv, value)
    };
    if !mac_key.is_empty() {
        let size = data.hash.output_len();
        let secret = part(&[0x5f, 0xb2, 0xad, 0x01, 0x0c, 0xb9, 0xe1, 0xf6], &mac_key)?;
        let sum = part(
            &[0xa0, 0x67, 0x7f, 0x02, 0xb2, 0x2c, 0x84, 0x33],
            &mac_value,
        )?;
        let secret = hmac::Key::new(data.mac, secret.get(..size).ok_or(DAMAGED)?);
        if sum.get(..size) != Some(hmac::sign(&secret, package).as_ref()) {
            return Err(DAMAGED);
        }
    }
    let mut plain = Vec::with_capacity(package.len());
    for (segment, chunk) in package[8..].chunks(4096).enumerate() {
        plain.extend(part(&(segment as u32).to_le_bytes(), chunk)?);
    }
    Ok(plain)
}

/// Office 2007 (MS-OFFCRYPTO 2.3.4.5).
fn standard(info: &[u8], body: &[u8], password: &[u8]) -> Result<Vec<u8>, Refused> {
    let verifier = 12 + u32_at(info, 8)? as usize;
    let (algorithm, hash_id) = (u32_at(info, 20)?, u32_at(info, 24)?);
    let bits = u32_at(info, 28)?;
    if ![128, 192, 256].contains(&bits)
        || algorithm != 0x660e + (bits - 128) / 64
        || hash_id != 0x8004
    {
        return Err(UNSUPPORTED);
    }
    let verifier = info
        .get(verifier..)
        .filter(|v| v.len() >= 72)
        .ok_or(DAMAGED)?;
    let sha1 = &digest::SHA1_FOR_LEGACY_USE_ONLY;
    let spun = spun(sha1, &verifier[4..20], password, 50_000);
    let last = hash(sha1, &[&spun, &0u32.to_le_bytes()]);
    let mut key: Vec<u8> = [0x36u8, 0x5c]
        .into_iter()
        .flat_map(|fill| {
            let mut block = [fill; 64];
            for (byte, value) in block.iter_mut().zip(&last) {
                *byte ^= value;
            }
            hash(sha1, &[&block])
        })
        .collect();
    key.truncate(bits as usize / 8);
    let ecb = |data: &[u8]| {
        let mut plain = data.to_vec();
        blocks(&key, &mut plain, true).map(|()| plain)
    };
    let actual = hash(sha1, &[&ecb(&verifier[20..36])?]);
    if ecb(&verifier[40..72])?[..20] != actual {
        return Err(Refused::Password);
    }
    ecb(body)
}

// ---- OpenDocument: each part encrypted on its own, as the manifest says ----

const MANIFEST: &str = "META-INF/manifest.xml";

#[derive(Default)]
struct Part {
    path: String,
    size: Option<u64>,
    cipher: String,
    derivation: String,
    start: String,
    checksum_type: String,
    checksum: Vec<u8>,
    iv: Vec<u8>,
    salt: Vec<u8>,
    iterations: u32,
    encrypted: bool,
}

fn manifest(zip: &mut Cursor<&[u8]>, entries: &[Entry]) -> Result<Vec<Part>, Refused> {
    let Some(entry) = entries.iter().find(|entry| entry.name == MANIFEST) else {
        return Ok(Vec::new());
    };
    let xml = zip_directory::member(zip, entry, 1 << 20).map_err(Refused::Why)?;
    let mut parts: Vec<Part> = Vec::new();
    walk(&xml, |node| {
        let Node::Open(tag) = node else {
            return Ok(());
        };
        let attr = |name| tag.attr(name).map(|v| v.into_owned()).unwrap_or_default();
        let bytes = |name| decoded(tag.attr(name)).unwrap_or_default();
        if tag.name() == "file-entry" {
            parts.push(Part {
                path: attr("full-path"),
                size: attr("size").parse().ok(),
                ..Part::default()
            });
            return Ok(());
        }
        let Some(part) = parts.last_mut() else {
            return Ok(());
        };
        match tag.name() {
            "encryption-data" => {
                part.encrypted = true;
                part.checksum_type = attr("checksum-type");
                part.checksum = bytes("checksum");
            }
            "algorithm" => {
                part.cipher = attr("algorithm-name");
                part.iv = bytes("initialisation-vector");
            }
            "key-derivation" => {
                part.derivation = attr("key-derivation-name");
                part.salt = bytes("salt");
                part.iterations = attr("iteration-count").parse().unwrap_or(0);
            }
            "start-key-generation" => part.start = attr("start-key-generation-name"),
            _ => {}
        }
        Ok(())
    })
    .map_err(|_| DAMAGED)?;
    parts.retain(|part| part.encrypted);
    Ok(parts)
}

/// Whether `data` is an OpenDocument file that needs a password.
pub(super) fn is_locked_document(data: &[u8]) -> bool {
    let mut zip = Cursor::new(data);
    zip_directory::load(&mut zip).is_ok_and(|archive| {
        manifest(&mut zip, &archive.entries).is_ok_and(|parts| !parts.is_empty())
    })
}

fn inflate(data: &[u8], size: usize) -> Result<Vec<u8>, Refused> {
    let mut plain = Vec::new();
    flate2::read::DeflateDecoder::new(data)
        .take(size as u64 + 1)
        .read_to_end(&mut plain)
        .map_err(|_| DAMAGED)?;
    if plain.len() != size {
        return Err(DAMAGED);
    }
    Ok(plain)
}

impl Part {
    fn open(&self, data: &[u8], password: &str) -> Result<Vec<u8>, Refused> {
        let cipher = self
            .cipher
            .strip_prefix("http://www.w3.org/2001/04/xmlenc#aes");
        let key = match cipher {
            Some("128-cbc") => 16,
            Some("192-cbc") => 24,
            Some("256-cbc") => 32,
            _ => return Err(UNSUPPORTED),
        };
        if !self.derivation.ends_with("PBKDF2") && !self.derivation.ends_with("#pbkdf2") {
            return Err(UNSUPPORTED);
        }
        let start = match self.start.as_str() {
            "" | "SHA1" | "http://www.w3.org/2000/09/xmldsig#sha1" => {
                &digest::SHA1_FOR_LEGACY_USE_ONLY
            }
            "http://www.w3.org/2000/09/xmldsig#sha256"
            | "http://www.w3.org/2001/04/xmlenc#sha256" => &digest::SHA256,
            _ => return Err(UNSUPPORTED),
        };
        let checksum = match self.checksum_type.rsplit_once('#') {
            None if self.checksum_type == "SHA1/1K" => &digest::SHA1_FOR_LEGACY_USE_ONLY,
            Some((_, "sha1-1k")) => &digest::SHA1_FOR_LEGACY_USE_ONLY,
            Some((_, "sha256-1k")) => &digest::SHA256,
            _ => return Err(UNSUPPORTED),
        };
        let iterations = NonZeroU32::new(self.iterations).ok_or(DAMAGED)?;
        let mut derived = vec![0; key];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA1,
            iterations,
            &self.salt,
            &hash(start, &[password.as_bytes()]),
            &mut derived,
        );
        let mut plain = cbc(&derived, &self.iv, data)?;
        // The last byte says how much filling there is.
        let filling = usize::from(*plain.last().ok_or(DAMAGED)?);
        if !(1..=16).contains(&filling) || filling > plain.len() {
            return Err(Refused::Password);
        }
        plain.truncate(plain.len() - filling);
        if hash(checksum, &[&plain[..plain.len().min(1024)]]) != self.checksum {
            return Err(Refused::Password);
        }
        Ok(plain)
    }
}

/// A plain zip of the files of `parts`, stored, in their order.
fn stored(parts: &[(String, Vec<u8>)]) -> Vec<u8> {
    let (mut zip, mut directory) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let (offset, size) = (zip.len() as u32, data.len() as u32);
        // Version, flags, method, time, date, CRC and both sizes.
        let mut header = vec![20, 0, 0, 0, 0, 0, 0, 0, 33, 0];
        header.extend(crc.sum().to_le_bytes());
        header.extend(size.to_le_bytes());
        header.extend(size.to_le_bytes());
        header.extend((name.len() as u16).to_le_bytes());
        zip.extend(b"PK\x03\x04");
        zip.extend(&header);
        zip.extend([0; 2]);
        zip.extend(name.as_bytes());
        zip.extend(data);
        directory.extend(b"PK\x01\x02\x14\x00");
        directory.extend(&header);
        // Extra, comment, disk and both attributes.
        directory.extend([0; 12]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let (start, count) = (zip.len() as u32, (parts.len() as u16).to_le_bytes());
    zip.extend(&directory);
    zip.extend(b"PK\x05\x06\0\0\0\0");
    zip.extend(count);
    zip.extend(count);
    zip.extend((directory.len() as u32).to_le_bytes());
    zip.extend(start.to_le_bytes());
    zip.extend([0; 2]);
    zip
}

/// An encrypted OpenDocument file as a plain one.
pub(super) fn document(data: &[u8], password: &str) -> Result<Vec<u8>, Refused> {
    let mut zip = Cursor::new(data);
    let archive = zip_directory::load(&mut zip).map_err(|_| DAMAGED)?;
    if archive.total > archive.entries.len() {
        return Err(TOO_LARGE);
    }
    let locked = manifest(&mut zip, &archive.entries)?;
    // The whole package as one part is a newer scheme with Argon2.
    if locked.iter().any(|part| part.path == "encrypted-package") {
        return Err(UNSUPPORTED);
    }
    let rounds = |part: &Part| u64::from(part.iterations) * 2;
    if locked.iter().any(|part| part.iterations > MAX_SPINS)
        || locked.iter().map(rounds).sum::<u64>() > MAX_ROUNDS
    {
        return Err(Refused::Why("This file takes too long to decrypt here."));
    }
    let mut left = FILE_CAP;
    let mut files = Vec::with_capacity(archive.entries.len());
    for entry in archive.entries.iter().filter(|entry| !entry.directory) {
        let plain = match locked.iter().find(|part| part.path == entry.name) {
            Some(part) => {
                let size = part.size.ok_or(DAMAGED)?;
                let size = usize::try_from(size).ok().filter(|&size| size <= left);
                let size = size.ok_or(TOO_LARGE)?;
                let data =
                    zip_directory::member(&mut zip, entry, FILE_CAP).map_err(Refused::Why)?;
                inflate(&part.open(&data, password)?, size)?
            }
            None => zip_directory::member(&mut zip, entry, left).map_err(Refused::Why)?,
        };
        left -= plain.len();
        files.push((entry.name.clone(), plain));
    }
    Ok(stored(&files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview_view::zip_directory;

    const AGILE: &[u8] = include_bytes!("testdata/agile.xlsx");
    const STANDARD: &[u8] = include_bytes!("testdata/standard.xlsx");
    const ODS: &[u8] = include_bytes!("testdata/locked.ods");

    fn read(zip: &[u8], name: &str, password: &str) -> Result<String, Refused> {
        let mut input = Cursor::new(zip);
        let archive = zip_directory::load(&mut input).map_err(|_| DAMAGED)?;
        let entry = archive.entries.iter().find(|entry| entry.name == name);
        let bytes = zip_directory::open(&mut input, entry.ok_or(DAMAGED)?, 1 << 20, password)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn refused<T>(result: Result<T, Refused>) -> &'static str {
        result.err().map_or("opened", Refused::why)
    }

    // The files were made with openssl, zip and bsdtar, not by this code.
    #[test]
    fn locked_files_open_with_their_password_only() {
        let wrong = Refused::Password.why();
        for (file, sheet) in [(AGILE, AGILE), (STANDARD, STANDARD)] {
            assert!(is_locked_office(file));
            assert_eq!(refused(office(sheet, "nope")), wrong);
            let Ok(plain) = office(file, "open me") else {
                panic!("opens");
            };
            let cells = read(&plain, "xl/worksheets/sheet1.xml", "");
            assert!(cells.ok().is_some_and(|xml| xml.contains("Unlocked")));
        }
        assert!(is_locked_document(ODS));
        assert_eq!(refused(document(ODS, "nope")), wrong);
        let Ok(plain) = document(ODS, "open me") else {
            panic!("opens");
        };
        let cells = read(&plain, "content.xml", "");
        assert!(cells.ok().is_some_and(|xml| xml.contains("Unlocked")));
        for zip in [
            &include_bytes!("testdata/zipcrypto.zip")[..],
            &include_bytes!("testdata/aes.zip")[..],
        ] {
            assert_eq!(refused(read(zip, "note.txt", "nope")), wrong);
            assert_eq!(
                read(zip, "note.txt", "open me").ok().as_deref(),
                Some("Unlocked\n")
            );
        }
    }

    #[test]
    fn pkware_strong_encryption_is_not_taken_for_a_wrong_password() {
        let mut zip = include_bytes!("testdata/zipcrypto.zip").to_vec();
        // Flag bit 6 in the local header.
        zip[6] |= 0x40;
        assert_eq!(
            refused(read(&zip, "note.txt", "open me")),
            UNSUPPORTED.why()
        );
    }

    #[test]
    fn a_changed_or_cut_locked_file_is_refused() {
        // The last sector is the package's: its integrity check fails.
        let mut changed = AGILE.to_vec();
        let at = changed.len() - 512;
        changed[at] ^= 1;
        assert_eq!(refused(office(&changed, "open me")), DAMAGED.why());
        for file in [AGILE, STANDARD, ODS] {
            for end in (0..file.len()).step_by(97) {
                let _ = office(&file[..end], "open me");
                let _ = document(&file[..end], "open me");
            }
        }
    }
}
