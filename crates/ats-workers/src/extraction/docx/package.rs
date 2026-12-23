//! The package (OPC): parts read from memory within a shared budget, and the relationships
//! that say which part is which.

use std::io::{Cursor, Read};

use zip::ZipArchive;
use zip::result::ZipError;

use super::{ExtractError, MAX_EXPANDED_BYTES, parse};

pub(super) struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    /// What is left of [`MAX_EXPANDED_BYTES`].
    budget: usize,
}

/// One internal relationship: the last segment of its type, and the part it names.
pub(super) struct Relationship {
    kind: String,
    part: String,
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
        Ok(Self {
            archive,
            budget: MAX_EXPANDED_BYTES,
        })
    }

    /// A part as text; `None` when the package has no such part. The declared size is not
    /// trusted: the budget bounds what is actually expanded.
    pub(super) fn part(&mut self, name: &str) -> Result<Option<String>, ExtractError> {
        let file = match self.archive.by_name(name) {
            Ok(file) => file,
            Err(ZipError::FileNotFound) => return Ok(None),
            Err(_) => return Err(ExtractError::Unreadable),
        };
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
                let kind = node.attribute("Type")?.rsplit('/').next()?;
                Some(Relationship {
                    kind: kind.to_owned(),
                    part: resolve(folder, node.attribute("Target")?)?,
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
