//! The importer's file reader (migration importer spec §6.1, ADR 0024 A4): bytes in, columns,
//! records and one typed error out. It streams: it never holds the file, and it applies each
//! limit before it keeps what would exceed it.
//!
//! The caller reads the source twice: [`detect`] finds how to read it, then [`read`] reads it.

mod csv;
mod detect;
mod json;
mod split;

use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, BufRead};

use serde::{Deserialize, Serialize};

pub use detect::detect;

pub const MAX_RECORDS: u64 = 50_000;
pub const MAX_COLUMNS: usize = 200;
/// Characters, not bytes.
pub const MAX_VALUE_CHARS: usize = 10_000;
/// Member names from the record root to a value.
pub const MAX_PATH_LEVELS: usize = 8;
/// Open JSON containers, the file's array included.
pub const MAX_JSON_DEPTH: usize = 10;
pub const MAX_OBJECT_MEMBERS: usize = 200;
pub const MAX_OBJECT_NAME_BYTES: usize = 64 * 1024;
pub const MAX_NAME_BYTES: usize = 1_024;

const BOM: &[u8] = b"\xef\xbb\xbf";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Csv,
    Json,
}

/// The encoding of a CSV file. JSON is always UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encoding {
    #[serde(rename = "utf-8")]
    Utf8,
    #[serde(rename = "windows-1252")]
    Windows1252,
}

/// The character between the fields of a CSV record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Delimiter {
    #[serde(rename = ",")]
    Comma,
    #[serde(rename = ";")]
    Semicolon,
    #[serde(rename = "\t")]
    Tab,
    #[serde(rename = "|")]
    Pipe,
}

impl Delimiter {
    /// In the order that breaks a tie of the detection.
    pub const ALL: [Self; 4] = [Self::Comma, Self::Semicolon, Self::Tab, Self::Pipe];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comma => ",",
            Self::Semicolon => ";",
            Self::Tab => "\t",
            Self::Pipe => "|",
        }
    }

    fn byte(self) -> u8 {
        self.as_str().as_bytes()[0]
    }
}

/// What a person chose instead of the detected values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Overrides {
    pub format: Option<Format>,
    pub encoding: Option<Encoding>,
    pub delimiter: Option<Delimiter>,
}

/// How to read a file. `encoding` and `delimiter` are `None` for JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dialect {
    pub format: Format,
    pub encoding: Option<Encoding>,
    pub delimiter: Option<Delimiter>,
}

/// Why a whole file is refused. No variant holds anything from the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FileError {
    #[error("the file cannot be read")]
    Unreadable,
    #[error("the JSON file is not an array")]
    NotAnArray,
    #[error("a JSON object has the same member twice")]
    DuplicateMember,
    #[error("a JSON object has too many or too long member names")]
    JsonMemberLimit,
    #[error("the file has no header record")]
    NoHeader,
    #[error("the file has too many records")]
    TooManyRows,
    #[error("the file has too many columns")]
    TooManyColumns,
    #[error("a value is too long")]
    CellTooLong,
    #[error("the file is nested too deeply")]
    NestedTooDeep,
}

impl FileError {
    /// The safe code of §6.1.
    pub fn code(self) -> &'static str {
        match self {
            Self::Unreadable => "file.unreadable",
            Self::NotAnArray => "file.not_an_array",
            Self::DuplicateMember => "file.duplicate_member",
            Self::JsonMemberLimit => "file.json_member_limit",
            Self::NoHeader => "file.no_header",
            Self::TooManyRows => "file.too_many_rows",
            Self::TooManyColumns => "file.too_many_columns",
            Self::CellTooLong => "file.cell_too_long",
            Self::NestedTooDeep => "file.nested_too_deep",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    File(#[from] FileError),
    /// The source failed, so nothing is known about the file.
    #[error("the file source failed")]
    Source(#[from] io::Error),
}

/// A column of the file. Its index in the returned list is its identity.
#[derive(Clone, PartialEq, Eq)]
pub struct Column {
    /// Text to show and to match synonyms against, unique in the file. It selects nothing.
    pub label: String,
    /// The decoded member names of a JSON column; empty for CSV.
    pub path: Vec<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Cell {
    /// No value, a JSON `null` or an empty string.
    Empty,
    Text(String),
    /// A JSON array, the row finding `value.array_not_supported`.
    Array,
}

impl Cell {
    fn text(text: String) -> Self {
        if text.is_empty() {
            Self::Empty
        } else {
            Self::Text(text)
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Record {
    /// 1 for the first record after the header.
    pub number: u64,
    /// The line the preview names the record by (spec §5.2): for CSV the physical line where it
    /// starts, the header being line 1; for JSON its position in the array.
    pub line: u64,
    /// By column index. A JSON record ends at the last column known when it was read.
    pub cells: Vec<Cell>,
    /// The row finding `row.cell_count` of a CSV record.
    pub cell_count_mismatch: bool,
}

// `Debug` of what a file holds shows no text, label or path, so no log carries candidate data.
impl fmt::Debug for Column {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Column").finish_non_exhaustive()
    }
}

impl fmt::Debug for Cell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "Empty",
            Self::Text(_) => "Text",
            Self::Array => "Array",
        })
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Record")
            .field("number", &self.number)
            .field("cell_count", &self.cells.len())
            .field("cells", &self.cells)
            .field("cell_count_mismatch", &self.cell_count_mismatch)
            .finish()
    }
}

/// Reads `source`, gives each record to `record` as it arrives, and returns the columns. Records
/// given before an error belong to a refused file.
pub fn read<R: BufRead>(
    source: R,
    dialect: Dialect,
    record: impl FnMut(Record),
) -> Result<Vec<Column>, ReadError> {
    let source = detect::without_bom(source)?;
    match dialect.format {
        Format::Csv => csv::read(source, dialect, record),
        Format::Json => json::read(source, record),
    }
}

/// Makes `name` unique among `taken` with ` (2)`, ` (3)` and so on.
fn unique_label(name: String, taken: &mut BTreeSet<String>) -> String {
    let mut label = name.clone();
    let mut n = 1;
    while !taken.insert(label.clone()) {
        n += 1;
        label = format!("{name} ({n})");
    }
    label
}
