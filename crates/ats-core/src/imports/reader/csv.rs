//! CSV records. The `csv` crate accepts broken quoting and buffers a record of any size, so
//! [`Guard`] checks the bytes before the crate sees them.

use std::collections::{BTreeSet, VecDeque};
use std::io::{self, BufRead, Read};

use super::split::{Splitter, Step};
use super::{
    Cell, Column, Delimiter, Dialect, Encoding, FileError, MAX_COLUMNS, MAX_RECORDS,
    MAX_VALUE_CHARS, ReadError, Record, unique_label,
};

/// Turns Windows-1252 into UTF-8; UTF-8 passes through.
struct Utf8Source<R> {
    source: R,
    encoding: Encoding,
    pending: Vec<u8>,
    at: usize,
}

impl<R: BufRead> Read for Utf8Source<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.encoding == Encoding::Utf8 {
            return self.source.read(out);
        }
        if self.at == self.pending.len() {
            let buffer = self.source.fill_buf()?;
            let used = buffer.len().min(4 * 1024);
            let (text, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(&buffer[..used]);
            self.pending.clear();
            self.pending.extend_from_slice(text.as_bytes());
            self.at = 0;
            self.source.consume(used);
        }
        let n = out.len().min(self.pending.len() - self.at);
        out[..n].copy_from_slice(&self.pending[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Stops at the first byte that breaks the quoting or a limit.
struct Guard<R> {
    source: R,
    splitter: Splitter,
    chars: usize,
    /// Continuation bytes since the last other byte.
    continuations: usize,
    lines: Lines,
    refused: Option<FileError>,
}

/// The physical line each record starts on. The `csv` crate reads ahead and counts neither the
/// blank lines it skips nor a lone carriage return, so the guard counts them.
#[derive(Default)]
struct Lines {
    /// Line breaks passed; CRLF is one.
    breaks: u64,
    previous: u8,
    in_record: bool,
    /// The lines of the records the guard has seen and the reader has not yet given.
    starts: VecDeque<u64>,
}

impl Lines {
    fn pass(&mut self, byte: u8, step: Step) {
        let line_end = byte == b'\n' || byte == b'\r';
        if !self.in_record && !(line_end && step == Step::Syntax) {
            self.starts.push_back(self.breaks + 1);
            self.in_record = true;
        }
        if matches!(step, Step::RecordEnd(_)) {
            self.in_record = false;
        }
        if byte == b'\r' || (byte == b'\n' && self.previous != b'\r') {
            self.breaks += 1;
        }
        self.previous = byte;
    }
}

impl<R> Guard<R> {
    fn check(&mut self, byte: u8) -> Result<(), FileError> {
        // UTF-8 continuation bytes belong to the character before them, at most three of them.
        // More would grow a value that the character limit never sees.
        let continuation = byte & 0xC0 == 0x80;
        self.continuations = if continuation {
            self.continuations + 1
        } else {
            0
        };
        if self.continuations > 3 {
            return Err(FileError::Unreadable);
        }
        let step = self.splitter.push(byte);
        self.lines.pass(byte, step);
        match step {
            Step::Value => {
                if !continuation {
                    self.chars += 1;
                }
                if byte == 0 {
                    return Err(FileError::Unreadable);
                }
                if self.chars > MAX_VALUE_CHARS {
                    return Err(FileError::CellTooLong);
                }
            }
            Step::FieldEnd => {
                self.chars = 0;
                if self.splitter.fields() >= MAX_COLUMNS {
                    return Err(FileError::TooManyColumns);
                }
            }
            Step::RecordEnd(_) => self.chars = 0,
            Step::Syntax => {}
            Step::Malformed => return Err(FileError::Unreadable),
        }
        Ok(())
    }
}

impl<R: Read> Read for Guard<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.source.read(out)?;
        let checked = if n == 0 && !out.is_empty() && self.splitter.finish().1 {
            Err(FileError::Unreadable)
        } else {
            out[..n].iter().try_for_each(|&byte| self.check(byte))
        };
        match checked {
            Ok(()) => Ok(n),
            Err(error) => {
                self.refused = Some(error);
                Err(io::Error::from(io::ErrorKind::InvalidData))
            }
        }
    }
}

pub(super) fn read<R: BufRead>(
    source: R,
    dialect: Dialect,
    mut record: impl FnMut(Record),
) -> Result<Vec<Column>, ReadError> {
    let delimiter = dialect.delimiter.unwrap_or(Delimiter::Comma).byte();
    let guard = Guard {
        source: Utf8Source {
            source,
            encoding: dialect.encoding.unwrap_or(Encoding::Utf8),
            pending: Vec::new(),
            at: 0,
        },
        splitter: Splitter::new(delimiter),
        chars: 0,
        continuations: 0,
        lines: Lines::default(),
        refused: None,
    };
    let mut reader = ::csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(guard);

    let mut row = ::csv::StringRecord::new();
    let mut columns = Vec::new();
    let mut number = 0;
    loop {
        match reader.read_record(&mut row) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => {
                if let Some(refused) = reader.get_ref().refused {
                    return Err(refused.into());
                }
                return Err(match error.into_kind() {
                    ::csv::ErrorKind::Io(error) => error.into(),
                    // Bytes that are not UTF-8 under a UTF-8 override.
                    _ => FileError::Unreadable.into(),
                });
            }
        }
        let line = reader
            .get_mut()
            .lines
            .starts
            .pop_front()
            .unwrap_or_default();
        if columns.is_empty() {
            let mut taken = BTreeSet::new();
            for (index, header) in row.iter().enumerate() {
                let name = if header.trim().is_empty() {
                    format!("column_{}", index + 1)
                } else {
                    header.to_owned()
                };
                columns.push(Column {
                    label: unique_label(name, &mut taken),
                    path: Vec::new(),
                });
            }
            continue;
        }
        number += 1;
        if number > MAX_RECORDS {
            return Err(FileError::TooManyRows.into());
        }
        record(Record {
            number,
            line,
            cells: row.iter().map(|v| Cell::text(v.to_owned())).collect(),
            cell_count_mismatch: row.len() != columns.len(),
        });
    }
    if columns.is_empty() {
        return Err(FileError::NoHeader.into());
    }
    Ok(columns)
}
