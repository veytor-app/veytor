//! Magic-byte detection.
//!
//! Only the content is read, never a file name or a client media type. DOCX is recognised
//! from the ZIP central directory alone: no entry is decompressed, and every read is bounded by
//! the input length, so the sizes an archive declares cannot cause an allocation or a long
//! loop. Detection allocates nothing.

use super::ContentKind;

const PDF: &[u8] = b"%PDF-";
const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF];
const OGG: &[u8] = b"OggS";
/// The length of an Ogg page header without its segment table.
const OGG_PAGE_HEADER: usize = 27;
const ZIP_LOCAL_HEADER: &[u8] = b"PK\x03\x04";

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const EOCD_LEN: usize = 22;
const CENTRAL_HEADER_SIGNATURE: u32 = 0x0201_4b50;
const CENTRAL_HEADER_LEN: usize = 46;
const MAX_ZIP_COMMENT: usize = u16::MAX as usize;

const CONTENT_TYPES: &[u8] = b"[Content_Types].xml";
const WORD_DOCUMENT: &[u8] = b"word/document.xml";
/// Part names that only a macro-enabled document (`.docm`, `.dotm`) carries: the VBA project
/// and its data. Compared case-insensitively against the end of each entry name.
const MACRO_PARTS: [&[u8]; 2] = [b"vbaproject.bin", b"vbadata.xml"];

pub(super) fn detect(bytes: &[u8]) -> Option<ContentKind> {
    detect_legacy(bytes).or_else(|| {
        if bytes.get(4..8) == Some(b"ftyp") {
            Some(ContentKind::Mp4)
        } else {
            super::webm::has_header(bytes).then_some(ContentKind::Webm)
        }
    })
}

/// The import path predates recordings. In particular, arbitrary text can
/// contain the four letters of an MP4 box type at offset four.
pub(super) fn detect_legacy(bytes: &[u8]) -> Option<ContentKind> {
    if bytes.starts_with(PDF) {
        Some(ContentKind::Pdf)
    } else if bytes.starts_with(PNG) {
        Some(ContentKind::Png)
    } else if bytes.starts_with(JPEG) {
        Some(ContentKind::Jpeg)
    } else if bytes.starts_with(OGG) {
        // The stream structure version of the first page must be 0 (RFC 3533 §6).
        (bytes.len() >= OGG_PAGE_HEADER && bytes[4] == 0).then_some(ContentKind::Ogg)
    } else if bytes.starts_with(ZIP_LOCAL_HEADER) {
        is_docx(bytes).then_some(ContentKind::Docx)
    } else {
        None
    }
}

/// A Word document: a single-disk ZIP whose central directory lists `[Content_Types].xml` and
/// `word/document.xml` exactly once, has no encrypted entry, and has no VBA project part.
fn is_docx(bytes: &[u8]) -> bool {
    let Some(directory) = CentralDirectory::locate(bytes) else {
        return false;
    };
    let mut content_types = 0usize;
    let mut document = 0usize;
    let mut entries = directory.entries();
    for entry in entries.by_ref() {
        if entry.encrypted || entry.local_header_offset >= directory.offset {
            return false;
        }
        if entry.name == CONTENT_TYPES {
            content_types += 1;
        } else if entry.name == WORD_DOCUMENT {
            document += 1;
        } else if MACRO_PARTS
            .iter()
            .any(|part| ends_with_ignore_case(entry.name, part))
        {
            return false;
        }
    }
    entries.complete() && content_types == 1 && document == 1
}

fn ends_with_ignore_case(name: &[u8], suffix: &[u8]) -> bool {
    name.len() >= suffix.len() && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// The central directory, located through the end-of-central-directory record.
struct CentralDirectory<'a> {
    bytes: &'a [u8],
    offset: usize,
    end: usize,
    count: usize,
}

impl<'a> CentralDirectory<'a> {
    /// Finds the end record (the last one whose comment ends exactly at the end of the input)
    /// and checks that the directory it describes lies inside the input, right before it.
    /// ZIP64 and multi-disk archives are rejected: a document under the size limit needs
    /// neither.
    fn locate(bytes: &'a [u8]) -> Option<Self> {
        let last = bytes.len().checked_sub(EOCD_LEN)?;
        let first = last.saturating_sub(MAX_ZIP_COMMENT);
        let eocd = (first..=last).rev().find(|&pos| {
            u32_at(bytes, pos) == Some(EOCD_SIGNATURE)
                && u16_at(bytes, pos + 20)
                    .is_some_and(|comment| pos + EOCD_LEN + usize::from(comment) == bytes.len())
        })?;
        let disk = u16_at(bytes, eocd + 4)?;
        let directory_disk = u16_at(bytes, eocd + 6)?;
        let on_this_disk = u16_at(bytes, eocd + 8)?;
        let count = u16_at(bytes, eocd + 10)?;
        let size = u32_at(bytes, eocd + 12)?;
        let offset = u32_at(bytes, eocd + 16)?;
        if disk != 0 || directory_disk != 0 || on_this_disk != count {
            return None;
        }
        if count == u16::MAX || size == u32::MAX || offset == u32::MAX {
            return None;
        }
        let offset = usize::try_from(offset).ok()?;
        let end = offset.checked_add(usize::try_from(size).ok()?)?;
        (end == eocd).then_some(Self {
            bytes,
            offset,
            end,
            count: usize::from(count),
        })
    }

    fn entries(&self) -> Entries<'a> {
        Entries {
            bytes: &self.bytes[..self.end],
            position: self.offset,
            remaining: self.count,
            malformed: false,
        }
    }
}

struct Entry<'a> {
    name: &'a [u8],
    encrypted: bool,
    local_header_offset: usize,
}

/// Iterates the central directory headers. Stops at the first malformed header.
struct Entries<'a> {
    /// The input up to the end of the central directory: no read goes past it.
    bytes: &'a [u8],
    position: usize,
    remaining: usize,
    malformed: bool,
}

impl Entries<'_> {
    /// Whether every declared entry was read and the last one ended exactly at the end of the
    /// central directory.
    fn complete(&self) -> bool {
        !self.malformed && self.remaining == 0 && self.position == self.bytes.len()
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = Entry<'a>;

    fn next(&mut self) -> Option<Entry<'a>> {
        if self.remaining == 0 || self.malformed {
            return None;
        }
        let entry = read_entry(self.bytes, self.position);
        match entry {
            Some((entry, next)) => {
                self.position = next;
                self.remaining -= 1;
                Some(entry)
            }
            None => {
                self.malformed = true;
                None
            }
        }
    }
}

fn read_entry(bytes: &[u8], at: usize) -> Option<(Entry<'_>, usize)> {
    if u32_at(bytes, at)? != CENTRAL_HEADER_SIGNATURE {
        return None;
    }
    let flags = u16_at(bytes, at + 8)?;
    let name_len = usize::from(u16_at(bytes, at + 28)?);
    let extra_len = usize::from(u16_at(bytes, at + 30)?);
    let comment_len = usize::from(u16_at(bytes, at + 32)?);
    let local_header_offset = usize::try_from(u32_at(bytes, at + 42)?).ok()?;
    let name_start = at.checked_add(CENTRAL_HEADER_LEN)?;
    let name_end = name_start.checked_add(name_len)?;
    let next = name_end.checked_add(extra_len)?.checked_add(comment_len)?;
    if next > bytes.len() {
        return None;
    }
    Some((
        Entry {
            name: &bytes[name_start..name_end],
            encrypted: flags & 1 != 0,
            local_header_offset,
        },
        next,
    ))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a stored (uncompressed) ZIP with the given entry names and contents.
    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&[0; 4]); // crc
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);

            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&[0; 4]); // crc
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0; 12]);
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    const DOCX_PARTS: [(&str, &[u8]); 2] = [
        ("[Content_Types].xml", b"<Types/>"),
        ("word/document.xml", b"<w:document/>"),
    ];

    #[test]
    fn signatures() {
        assert_eq!(detect(b"%PDF-1.4\n"), Some(ContentKind::Pdf));
        assert_eq!(detect(b"%PDF"), None);
        assert_eq!(detect(PNG), Some(ContentKind::Png));
        assert_eq!(detect(&PNG[..7]), None);
        assert_eq!(detect(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(ContentKind::Jpeg));
        assert_eq!(detect(&[0xFF, 0xD8]), None);
        let mut ogg = b"OggS".to_vec();
        ogg.resize(OGG_PAGE_HEADER, 0);
        assert_eq!(detect(&ogg), Some(ContentKind::Ogg));
        ogg[4] = 1;
        assert_eq!(detect(&ogg), None, "stream structure version 1");
        assert_eq!(detect(&ogg[..10]), None, "truncated page header");
        assert_eq!(detect(b""), None);
    }

    #[test]
    fn a_zip_with_both_parts_is_docx() {
        assert_eq!(detect(&zip(&DOCX_PARTS)), Some(ContentKind::Docx));
    }

    #[test]
    fn zips_that_are_not_word_documents_are_rejected() {
        let cases: [&[(&str, &[u8])]; 5] = [
            &[("[Content_Types].xml", b"x"), ("xl/workbook.xml", b"x")],
            &[("word/document.xml", b"x")],
            &[
                DOCX_PARTS[0],
                DOCX_PARTS[1],
                ("word/vbaProject.bin", b"macro"),
            ],
            &[DOCX_PARTS[0], DOCX_PARTS[1], ("word/VBADATA.XML", b"x")],
            &[DOCX_PARTS[0], DOCX_PARTS[1], DOCX_PARTS[1]],
        ];
        for entries in cases {
            assert_eq!(detect(&zip(entries)), None, "{entries:?}");
        }
    }

    #[test]
    fn malformed_directories_are_rejected_without_panicking() {
        let valid = zip(&DOCX_PARTS);
        let eocd = valid.len() - EOCD_LEN;
        // Every truncation, and every single-byte corruption of the end record.
        for len in 0..valid.len() {
            assert_eq!(detect(&valid[..len]), None, "truncated to {len}");
        }
        for at in eocd..valid.len() {
            for value in [0x00, 0xFF] {
                let mut bytes = valid.clone();
                if bytes[at] == value {
                    continue;
                }
                bytes[at] = value;
                let _ = detect(&bytes);
            }
        }
        // An encrypted entry.
        let mut encrypted = valid.clone();
        let directory = u32_at(&valid, eocd + 16).unwrap() as usize;
        encrypted[directory + 8] |= 1;
        assert_eq!(detect(&encrypted), None);
        // A directory that claims more entries than it holds.
        let mut more = valid.clone();
        more[eocd + 8] = 3;
        more[eocd + 10] = 3;
        assert_eq!(detect(&more), None);
        // ZIP64 markers.
        let mut zip64 = valid;
        zip64[eocd + 16..eocd + 20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(detect(&zip64), None);
    }

    #[test]
    fn a_trailing_comment_is_allowed() {
        let mut bytes = zip(&DOCX_PARTS);
        let len = bytes.len();
        bytes[len - 2..].copy_from_slice(&5u16.to_le_bytes());
        bytes.extend_from_slice(b"hello");
        assert_eq!(detect(&bytes), Some(ContentKind::Docx));
    }
}
