//! The structure of RFC 4180 CSV, byte by byte and without keeping any of it.

/// Where the next byte falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    FieldStart,
    Unquoted,
    Quoted,
    /// After a quote inside a quoted field: its end, or half of an escaped quote.
    QuoteInQuoted,
}

/// What a byte was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// Part of a value.
    Value,
    /// A quote that is not part of a value, or a line break outside a record.
    Syntax,
    FieldEnd,
    /// The record ended with this many fields.
    RecordEnd(usize),
    /// Not RFC 4180. The splitter goes on as if the byte were part of a value.
    Malformed,
}

#[derive(Debug, Clone)]
pub(super) struct Splitter {
    delimiter: u8,
    state: State,
    fields: usize,
}

impl Splitter {
    pub(super) fn new(delimiter: u8) -> Self {
        Self {
            delimiter,
            state: State::FieldStart,
            fields: 0,
        }
    }

    /// Fields ended so far in the current record.
    pub(super) fn fields(&self) -> usize {
        self.fields
    }

    pub(super) fn push(&mut self, byte: u8) -> Step {
        let line_end = byte == b'\n' || byte == b'\r';
        match self.state {
            State::Quoted if byte == b'"' => {
                self.state = State::QuoteInQuoted;
                Step::Syntax
            }
            State::Quoted => Step::Value,
            State::QuoteInQuoted if byte == b'"' => {
                self.state = State::Quoted;
                Step::Value
            }
            _ if byte == self.delimiter => {
                self.state = State::FieldStart;
                self.fields += 1;
                Step::FieldEnd
            }
            // Empty lines hold no record.
            State::FieldStart if line_end && self.fields == 0 => Step::Syntax,
            _ if line_end => {
                let fields = self.fields + 1;
                self.state = State::FieldStart;
                self.fields = 0;
                Step::RecordEnd(fields)
            }
            State::FieldStart if byte == b'"' => {
                self.state = State::Quoted;
                Step::Syntax
            }
            State::QuoteInQuoted => {
                self.state = State::Unquoted;
                Step::Malformed
            }
            State::Unquoted if byte == b'"' => Step::Malformed,
            State::FieldStart | State::Unquoted => {
                self.state = State::Unquoted;
                Step::Value
            }
        }
    }

    /// The end of the file: the fields of an unterminated last record, if there is one, and
    /// whether a quoted field was left open.
    pub(super) fn finish(&self) -> (Option<usize>, bool) {
        let pending = self.state != State::FieldStart || self.fields > 0;
        (
            pending.then_some(self.fields + 1),
            self.state == State::Quoted,
        )
    }
}
