//! A streaming JSON decoder. It is written by hand because a general decoder reads a whole
//! member name or string before any limit can apply to it, and keeps one of two equal members
//! before anyone can see both.

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;

use super::{
    Cell, Column, FileError, MAX_COLUMNS, MAX_JSON_DEPTH, MAX_NAME_BYTES, MAX_OBJECT_MEMBERS,
    MAX_OBJECT_NAME_BYTES, MAX_PATH_LEVELS, MAX_RECORDS, MAX_VALUE_CHARS, ReadError, Record,
    unique_label,
};

/// What to do with the text of a string or number.
enum Keep<'a> {
    /// Count the characters of a value no column holds, without keeping them.
    Skipped(usize),
    Name(&'a mut String),
    Value(&'a mut String, usize),
}

impl Keep<'_> {
    fn push(&mut self, c: char) -> Result<(), FileError> {
        match self {
            Self::Skipped(chars) => {
                *chars += 1;
                if *chars > MAX_VALUE_CHARS {
                    return Err(FileError::CellTooLong);
                }
            }
            Self::Name(name) => {
                if name.len() + c.len_utf8() > MAX_NAME_BYTES {
                    return Err(FileError::JsonMemberLimit);
                }
                name.push(c);
            }
            Self::Value(value, chars) => {
                *chars += 1;
                if *chars > MAX_VALUE_CHARS {
                    return Err(FileError::CellTooLong);
                }
                value.push(c);
            }
        }
        Ok(())
    }
}

/// The member names of one open object.
#[derive(Default)]
struct Members {
    names: BTreeSet<String>,
    bytes: usize,
}

impl Members {
    fn admit(&mut self, name: &str) -> Result<(), FileError> {
        if self.names.contains(name) {
            return Err(FileError::DuplicateMember);
        }
        if self.names.len() == MAX_OBJECT_MEMBERS || self.bytes + name.len() > MAX_OBJECT_NAME_BYTES
        {
            return Err(FileError::JsonMemberLimit);
        }
        self.bytes += name.len();
        self.names.insert(name.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct Table {
    columns: Vec<Column>,
    indexes: BTreeMap<Vec<String>, usize>,
    labels: BTreeSet<String>,
}

impl Table {
    fn set(&mut self, cells: &mut Vec<Cell>, path: &[String], cell: Cell) -> Result<(), FileError> {
        let index = match self.indexes.get(path) {
            Some(&index) => index,
            None => {
                let index = self.columns.len();
                if index == MAX_COLUMNS {
                    return Err(FileError::TooManyColumns);
                }
                let mut name = path.join(".");
                if name.trim().is_empty() {
                    name = format!("column_{}", index + 1);
                }
                self.columns.push(Column {
                    label: unique_label(name, &mut self.labels),
                    path: path.to_vec(),
                });
                self.indexes.insert(path.to_vec(), index);
                index
            }
        };
        if cells.len() <= index {
            cells.resize(index + 1, Cell::Empty);
        }
        cells[index] = cell;
        Ok(())
    }
}

struct Parser<R> {
    source: R,
    depth: usize,
}

impl<R: BufRead> Parser<R> {
    fn peek(&mut self) -> Result<Option<u8>, ReadError> {
        Ok(self.source.fill_buf()?.first().copied())
    }

    fn next(&mut self) -> Result<u8, ReadError> {
        let byte = self.peek()?.ok_or(FileError::Unreadable)?;
        self.source.consume(1);
        Ok(byte)
    }

    fn peek_token(&mut self) -> Result<Option<u8>, ReadError> {
        while let Some(byte) = self.peek()? {
            if !matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                return Ok(Some(byte));
            }
            self.source.consume(1);
        }
        Ok(None)
    }

    fn token(&mut self) -> Result<u8, ReadError> {
        self.peek_token()?;
        self.next()
    }

    fn expect(&mut self, byte: u8) -> Result<(), ReadError> {
        if self.token()? != byte {
            return Err(FileError::Unreadable.into());
        }
        Ok(())
    }

    /// Enters the container whose opening byte is next.
    fn open(&mut self) -> Result<(), ReadError> {
        if self.depth == MAX_JSON_DEPTH {
            return Err(FileError::NestedTooDeep.into());
        }
        self.depth += 1;
        self.source.consume(1);
        Ok(())
    }

    /// Whether another item of the open container follows. `first` is true before any item.
    fn more(&mut self, close: u8, first: bool) -> Result<bool, ReadError> {
        if self.peek_token()? == Some(close) {
            self.source.consume(1);
            self.depth -= 1;
            return Ok(false);
        }
        if !first {
            self.expect(b',')?;
        }
        Ok(true)
    }

    /// The name of the next member and its colon.
    fn member(&mut self, members: &mut Members) -> Result<String, ReadError> {
        self.expect(b'"')?;
        let mut name = String::new();
        self.string(Keep::Name(&mut name))?;
        members.admit(&name)?;
        self.expect(b':')?;
        Ok(name)
    }

    fn hex(&mut self) -> Result<u32, ReadError> {
        let mut code = 0;
        for _ in 0..4 {
            let digit = char::from(self.next()?).to_digit(16);
            code = code * 16 + digit.ok_or(FileError::Unreadable)?;
        }
        Ok(code)
    }

    fn escape(&mut self) -> Result<char, ReadError> {
        Ok(match self.next()? {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let mut code = self.hex()?;
                if (0xD800..0xDC00).contains(&code) {
                    if self.next()? != b'\\' || self.next()? != b'u' {
                        return Err(FileError::Unreadable.into());
                    }
                    let low = self.hex()?;
                    if !(0xDC00..0xE000).contains(&low) {
                        return Err(FileError::Unreadable.into());
                    }
                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                }
                // A lone surrogate is no character, and NUL marks binary content.
                char::from_u32(code)
                    .filter(|&c| c != '\0')
                    .ok_or(FileError::Unreadable)?
            }
            _ => return Err(FileError::Unreadable.into()),
        })
    }

    /// The rest of a string, after its opening quote.
    fn string(&mut self, mut keep: Keep<'_>) -> Result<(), ReadError> {
        loop {
            let byte = self.next()?;
            let c = match byte {
                b'"' => return Ok(()),
                b'\\' => self.escape()?,
                0x00..=0x1F => return Err(FileError::Unreadable.into()),
                0x20..=0x7F => char::from(byte),
                _ => {
                    let mut bytes = [byte, 0, 0, 0];
                    let len = match byte {
                        0xC2..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        0xF0..=0xF4 => 4,
                        _ => return Err(FileError::Unreadable.into()),
                    };
                    for slot in &mut bytes[1..len] {
                        *slot = self.next()?;
                    }
                    std::str::from_utf8(&bytes[..len])
                        .ok()
                        .and_then(|s| s.chars().next())
                        .ok_or(FileError::Unreadable)?
                }
            };
            keep.push(c)?;
        }
    }

    /// Takes the next byte into `keep` if `wanted` accepts it.
    fn take(
        &mut self,
        keep: &mut Keep<'_>,
        wanted: impl Fn(u8) -> bool,
    ) -> Result<bool, ReadError> {
        match self.peek()? {
            Some(byte) if wanted(byte) => {
                self.source.consume(1);
                keep.push(char::from(byte))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn digits(&mut self, keep: &mut Keep<'_>) -> Result<(), ReadError> {
        if !self.take(keep, |b| b.is_ascii_digit())? {
            return Err(FileError::Unreadable.into());
        }
        while self.take(keep, |b| b.is_ascii_digit())? {}
        Ok(())
    }

    fn number(&mut self, mut keep: Keep<'_>) -> Result<(), ReadError> {
        self.take(&mut keep, |b| b == b'-')?;
        if !self.take(&mut keep, |b| b == b'0')? {
            self.digits(&mut keep)?;
        }
        if self.take(&mut keep, |b| b == b'.')? {
            self.digits(&mut keep)?;
        }
        if self.take(&mut keep, |b| matches!(b, b'e' | b'E'))? {
            self.take(&mut keep, |b| matches!(b, b'+' | b'-'))?;
            self.digits(&mut keep)?;
        }
        Ok(())
    }

    fn literal(&mut self, word: &str) -> Result<(), ReadError> {
        for byte in word.bytes() {
            if self.next()? != byte {
                return Err(FileError::Unreadable.into());
            }
        }
        Ok(())
    }

    /// A string, number, boolean or null. Its text is kept only when `keep` is true.
    fn scalar(&mut self, keep: bool) -> Result<Cell, ReadError> {
        let mut text = String::new();
        let into = if keep {
            Keep::Value(&mut text, 0)
        } else {
            Keep::Skipped(0)
        };
        match self.peek_token()? {
            Some(b'"') => {
                self.source.consume(1);
                self.string(into)?;
            }
            Some(b'-' | b'0'..=b'9') => self.number(into)?,
            Some(b't') => {
                self.literal("true")?;
                text.push_str("true");
            }
            Some(b'f') => {
                self.literal("false")?;
                text.push_str("false");
            }
            Some(b'n') => self.literal("null")?,
            _ => return Err(FileError::Unreadable.into()),
        }
        Ok(Cell::text(text))
    }

    /// Checks a value that no column holds. The recursion ends at [`MAX_JSON_DEPTH`].
    fn skip(&mut self) -> Result<(), ReadError> {
        let (close, mut members) = match self.peek_token()? {
            Some(b'{') => (b'}', Some(Members::default())),
            Some(b'[') => (b']', None),
            _ => return self.scalar(false).map(drop),
        };
        self.open()?;
        let mut first = true;
        while self.more(close, first)? {
            first = false;
            if let Some(members) = &mut members {
                self.member(members)?;
            }
            self.skip()?;
        }
        Ok(())
    }

    /// The members of a record, or of an object inside it at `path`.
    fn object(
        &mut self,
        path: &mut Vec<String>,
        table: &mut Table,
        cells: &mut Vec<Cell>,
    ) -> Result<(), ReadError> {
        self.open()?;
        let mut members = Members::default();
        let mut first = true;
        while self.more(b'}', first)? {
            first = false;
            path.push(self.member(&mut members)?);
            if path.len() > MAX_PATH_LEVELS {
                return Err(FileError::NestedTooDeep.into());
            }
            match self.peek_token()? {
                Some(b'{') => self.object(path, table, cells)?,
                Some(b'[') => {
                    self.skip()?;
                    table.set(cells, path, Cell::Array)?;
                }
                _ => {
                    let cell = self.scalar(true)?;
                    table.set(cells, path, cell)?;
                }
            }
            path.pop();
        }
        Ok(())
    }

    fn end(&mut self) -> Result<(), ReadError> {
        match self.peek_token()? {
            None => Ok(()),
            Some(_) => Err(FileError::Unreadable.into()),
        }
    }
}

pub(super) fn read<R: BufRead>(
    source: R,
    mut record: impl FnMut(Record),
) -> Result<Vec<Column>, ReadError> {
    let mut parser = Parser { source, depth: 0 };
    if parser.peek_token()? != Some(b'[') {
        parser.skip()?;
        parser.end()?;
        return Err(FileError::NotAnArray.into());
    }
    parser.open()?;
    let mut table = Table::default();
    let mut number = 0;
    while parser.more(b']', number == 0)? {
        number += 1;
        if number > MAX_RECORDS {
            return Err(FileError::TooManyRows.into());
        }
        if parser.peek_token()? != Some(b'{') {
            return Err(FileError::Unreadable.into());
        }
        let mut cells = Vec::new();
        parser.object(&mut Vec::new(), &mut table, &mut cells)?;
        record(Record {
            number,
            line: number,
            cells,
            cell_count_mismatch: false,
        });
    }
    parser.end()?;
    Ok(table.columns)
}
