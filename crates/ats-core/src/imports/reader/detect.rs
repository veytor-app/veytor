//! Format, encoding and delimiter detection (§6.1).

use std::io::{self, BufRead};

use super::split::{Splitter, Step};
use super::{BOM, Delimiter, Dialect, Encoding, FileError, Format, Overrides, ReadError};

/// Records that decide the delimiter, the header included.
const SAMPLE_RECORDS: usize = 20;
const HEAD: usize = 8;
/// Signatures of the files people pick by mistake: ZIP (XLSX), PDF, legacy Office, gzip, PNG,
/// JPEG and UTF-16.
const SIGNATURES: [&[u8]; 9] = [
    b"PK\x03\x04",
    b"%PDF-",
    b"\xd0\xcf\x11\xe0",
    b"\x1f\x8b",
    b"\x89PNG",
    b"\xff\xd8\xff",
    b"PK\x05\x06",
    b"\xff\xfe",
    b"\xfe\xff",
];

/// `source` without its leading UTF-8 byte order marks, however the source splits its bytes.
pub(super) fn without_bom<R: BufRead>(mut source: R) -> io::Result<impl BufRead> {
    let mut head = Vec::with_capacity(BOM.len());
    loop {
        io::Read::read_to_end(
            &mut io::Read::take(&mut source, BOM.len() as u64),
            &mut head,
        )?;
        if head != BOM {
            break;
        }
        head.clear();
    }
    Ok(io::Read::chain(io::Cursor::new(head), source))
}

/// Counts the fields of the first records under one delimiter.
struct Candidate {
    splitter: Splitter,
    counts: Vec<usize>,
}

impl Candidate {
    /// How many sampled records share the most common field count above one.
    fn score(mut self) -> usize {
        if let (Some(fields), _) = self.splitter.finish()
            && self.counts.len() < SAMPLE_RECORDS
        {
            self.counts.push(fields);
        }
        self.counts
            .iter()
            .filter(|&&fields| fields > 1)
            .map(|fields| self.counts.iter().filter(|&other| other == fields).count())
            .max()
            .unwrap_or(0)
    }
}

/// UTF-8 validation across buffers.
#[derive(Default)]
struct Utf8 {
    partial: Vec<u8>,
    invalid: bool,
}

impl Utf8 {
    fn push(&mut self, mut bytes: &[u8]) {
        while !self.invalid && !self.partial.is_empty() {
            let Some((&first, rest)) = bytes.split_first() else {
                return;
            };
            self.partial.push(first);
            bytes = rest;
            match std::str::from_utf8(&self.partial) {
                Ok(_) => self.partial.clear(),
                Err(error) => self.invalid = error.error_len().is_some(),
            }
        }
        if !self.invalid
            && let Err(error) = std::str::from_utf8(bytes)
        {
            match error.error_len() {
                Some(_) => self.invalid = true,
                None => self.partial = bytes[error.valid_up_to()..].to_vec(),
            }
        }
    }

    fn is_valid(&self) -> bool {
        !self.invalid && self.partial.is_empty()
    }
}

/// Reads all of `source` once and says how to read it. An override wins over what is detected.
pub fn detect<R: BufRead>(source: R, overrides: Overrides) -> Result<Dialect, ReadError> {
    let mut source = without_bom(source)?;
    let mut head = Vec::with_capacity(HEAD);
    io::Read::read_to_end(&mut io::Read::take(&mut source, HEAD as u64), &mut head)?;
    if SIGNATURES.iter().any(|s| head.starts_with(s)) {
        return Err(FileError::Unreadable.into());
    }

    let mut candidates = Delimiter::ALL.map(|delimiter| Candidate {
        splitter: Splitter::new(delimiter.byte()),
        counts: Vec::new(),
    });
    let mut utf8 = Utf8::default();
    let mut first_visible = None;
    let mut scan = |bytes: &[u8]| -> Result<(), ReadError> {
        if bytes.contains(&0) {
            return Err(FileError::Unreadable.into());
        }
        utf8.push(bytes);
        if first_visible.is_none() {
            first_visible = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
        }
        for candidate in &mut candidates {
            for &byte in bytes {
                if candidate.counts.len() == SAMPLE_RECORDS {
                    break;
                }
                if let Step::RecordEnd(fields) = candidate.splitter.push(byte) {
                    candidate.counts.push(fields);
                }
            }
        }
        Ok(())
    };
    scan(&head)?;
    loop {
        let buffer = source.fill_buf()?;
        if buffer.is_empty() {
            break;
        }
        scan(buffer)?;
        let used = buffer.len();
        source.consume(used);
    }

    let format = overrides.format.unwrap_or(if first_visible == Some(b'[') {
        Format::Json
    } else {
        Format::Csv
    });
    if format == Format::Json {
        return Ok(Dialect {
            format,
            encoding: None,
            delimiter: None,
        });
    }
    let encoding = overrides.encoding.unwrap_or(if utf8.is_valid() {
        Encoding::Utf8
    } else {
        Encoding::Windows1252
    });
    let delimiter = overrides.delimiter.unwrap_or_else(|| {
        let mut best = (Delimiter::Comma, 0);
        for (delimiter, candidate) in Delimiter::ALL.into_iter().zip(candidates) {
            let score = candidate.score();
            if score > best.1 {
                best = (delimiter, score);
            }
        }
        best.0
    });
    Ok(Dialect {
        format,
        encoding: Some(encoding),
        delimiter: Some(delimiter),
    })
}
