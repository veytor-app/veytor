//! The package (OPC): parts read from memory within a shared budget, and the relationships
//! that say which part is which.

use std::io::{Cursor, Read};

use zip::ZipArchive;

use super::{ExtractError, MAX_EXPANDED_BYTES, parse};

pub(super) struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    /// What is left of [`MAX_EXPANDED_BYTES`].
    budget: usize,
}

/// What the types of the relationships of Office documents start with, transitional and strict.
const TYPE_BASES: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/",
    "http://purl.oclc.org/ooxml/officeDocument/relationships/",
];

/// One internal relationship of an Office document type: its kind, and the part it names.
pub(super) struct Relationship {
    id: String,
    kind: String,
    part: String,
}

/// The kinds that are followed.
const FOLLOWED: [&str; 9] = [
    "officeDocument",
    "styles",
    "theme",
    "settings",
    "fontTable",
    "header",
    "footer",
    "footnotes",
    "endnotes",
];

/// Whether a relationship only ends like one that is followed. It is not followed, though a
/// reader's application may follow it.
pub(super) fn has_lookalike(relationships: &[Relationship]) -> bool {
    relationships
        .iter()
        .any(|relationship| relationship.kind.is_empty())
}

/// The part the relationship of this id and kind names.
pub(super) fn part_of<'a>(
    relationships: &'a [Relationship],
    id: &str,
    kind: &str,
) -> Option<&'a str> {
    relationships
        .iter()
        .find(|relationship| relationship.id == id && relationship.kind == kind)
        .map(|relationship| relationship.part.as_str())
}

/// The part the first relationship of this kind names.
pub(super) fn target<'a>(relationships: &'a [Relationship], kind: &str) -> Option<&'a str> {
    relationships
        .iter()
        .find(|relationship| relationship.kind == kind)
        .map(|relationship| relationship.part.as_str())
}

impl<'a> Package<'a> {
    pub(super) fn open(bytes: &'a [u8]) -> Result<Self, ExtractError> {
        let archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| ExtractError::Unreadable)?;
        // The crate lists one entry of each exact name, so `part` could not see the other.
        if archive.has_duplicate_names() {
            return Err(ExtractError::Unreadable);
        }
        Ok(Self {
            archive,
            budget: MAX_EXPANDED_BYTES,
        })
    }

    /// A part as text; `None` when the package has no such part. The declared size is not
    /// trusted: the budget bounds what is actually expanded.
    pub(super) fn part(&mut self, name: &str) -> Result<Option<String>, ExtractError> {
        let key = part_key(name);
        let mut found = None;
        for (index, entry) in self.archive.file_names().enumerate() {
            let entry = entry.map_err(|_| ExtractError::Unreadable)?;
            // Two entries for one part name: which one is shown cannot be told.
            if part_key(&entry) == key && found.replace(index).is_some() {
                return Err(ExtractError::Unreadable);
            }
        }
        let Some(index) = found else {
            return Ok(None);
        };
        let file = self
            .archive
            .by_index(index)
            .map_err(|_| ExtractError::Unreadable)?;
        let mut content = Vec::new();
        file.take(self.budget as u64 + 1)
            .read_to_end(&mut content)
            .map_err(|_| ExtractError::Unreadable)?;
        self.budget = self
            .budget
            .checked_sub(content.len())
            .ok_or(ExtractError::TooLarge)?;
        String::from_utf8(content)
            .map(Some)
            .map_err(|_| ExtractError::Unreadable)
    }

    /// The internal relationships of the part `source`, or of the package when it is empty.
    /// External targets are left out: nothing outside the package is read.
    pub(super) fn relationships(
        &mut self,
        source: &str,
    ) -> Result<Vec<Relationship>, ExtractError> {
        let (folder, file) = source.rsplit_once('/').unwrap_or(("", source));
        let separator = if folder.is_empty() { "" } else { "/" };
        let Some(xml) = self.part(&format!("{folder}{separator}_rels/{file}.rels"))? else {
            return Ok(Vec::new());
        };
        let document = parse(&xml)?;
        Ok(document
            .root_element()
            .children()
            .filter(|node| node.tag_name().name() == "Relationship")
            .filter(|node| node.attribute("TargetMode") != Some("External"))
            .filter_map(|node| {
                let full = node.attribute("Type")?;
                let Some(kind) = TYPE_BASES.iter().find_map(|base| full.strip_prefix(base)) else {
                    let last = full.rsplit('/').next()?;
                    return FOLLOWED.contains(&last).then(|| Relationship {
                        id: String::new(),
                        kind: String::new(),
                        part: String::new(),
                    });
                };
                Some(Relationship {
                    id: node.attribute("Id").unwrap_or_default().to_owned(),
                    kind: kind.to_owned(),
                    // A target that leaves the package names no part, so it is missing.
                    part: resolve(folder, node.attribute("Target")?).unwrap_or_default(),
                })
            })
            .collect())
    }
}

/// The part name `target` means from `folder`; `None` when it leaves the package.
fn resolve(folder: &str, target: &str) -> Option<String> {
    let (folder, target) = match target.strip_prefix('/') {
        Some(absolute) => ("", absolute),
        None => (folder, target),
    };
    let mut segments: Vec<&str> = folder.split('/').filter(|s| !s.is_empty()).collect();
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            name => segments.push(name),
        }
    }
    (!segments.is_empty()).then(|| segments.join("/"))
}

/// What two names of the same part share: they are equal without regard to ASCII case, and
/// percent escapes stand for their bytes.
fn part_key(name: &str) -> Vec<u8> {
    let mut key = Vec::with_capacity(name.len());
    let mut rest = name.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let escaped = (byte == b'%')
            .then(|| after.get(..2))
            .flatten()
            .filter(|digits| digits.iter().all(u8::is_ascii_hexdigit))
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        key.push(escaped.unwrap_or(byte).to_ascii_lowercase());
        rest = &after[if escaped.is_some() { 2 } else { 0 }..];
    }
    key
}
