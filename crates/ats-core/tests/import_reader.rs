//! The importer's file reader (migration importer spec §6.1 and the suggestions of §6.2).

use std::cell::Cell as Counter;
use std::io::{self, BufReader, Read};
use std::rc::Rc;

use ats_core::country_packs::{CountryCode, CountryPackRegistry};
use ats_core::imports::reader::{
    Cell, Column, Delimiter, Dialect, Encoding, FileError, Format, Overrides, ReadError, Record,
    detect, read,
};
use ats_core::imports::{Target, suggest};
use proptest::prelude::*;

type Table = (Vec<Column>, Vec<Record>);

fn load_with(bytes: &[u8], overrides: Overrides) -> Result<(Dialect, Table), FileError> {
    let file = |error| match error {
        ReadError::File(error) => error,
        ReadError::Source(error) => panic!("source error: {error}"),
    };
    let dialect = detect(bytes, overrides).map_err(file)?;
    let mut records = Vec::new();
    let columns = read(bytes, dialect, |record| records.push(record)).map_err(file)?;
    Ok((dialect, (columns, records)))
}

fn load(bytes: &[u8]) -> Result<Table, FileError> {
    load_with(bytes, Overrides::default()).map(|(_, table)| table)
}

fn load_json(bytes: &[u8]) -> Result<Table, FileError> {
    let overrides = Overrides {
        format: Some(Format::Json),
        ..Overrides::default()
    };
    load_with(bytes, overrides).map(|(_, table)| table)
}

fn error_of(bytes: &[u8]) -> FileError {
    load(bytes).expect_err("the file must be refused")
}

fn labels(columns: &[Column]) -> Vec<&str> {
    columns.iter().map(|c| c.label.as_str()).collect()
}

fn texts(record: &Record) -> Vec<&str> {
    record
        .cells
        .iter()
        .map(|cell| match cell {
            Cell::Empty => "",
            Cell::Text(text) => text,
            Cell::Array => "<array>",
        })
        .collect()
}

#[test]
fn every_file_error_has_its_safe_code() {
    let cases: [(&[u8], FileError, &str); 8] = [
        (b"a,b\n\"x,y\n", FileError::Unreadable, "file.unreadable"),
        (
            br#"[{"a":1,"a":2}]"#,
            FileError::DuplicateMember,
            "file.duplicate_member",
        ),
        (b"", FileError::NoHeader, "file.no_header"),
        (
            br#"[{"a":[[[[[[[[["#,
            FileError::NestedTooDeep,
            "file.nested_too_deep",
        ),
        (b"[1]", FileError::Unreadable, "file.unreadable"),
        (b"\xef\xbb\xbf", FileError::NoHeader, "file.no_header"),
        (b"a\0b\n", FileError::Unreadable, "file.unreadable"),
        (b"PK\x03\x04rest", FileError::Unreadable, "file.unreadable"),
    ];
    for (bytes, error, code) in cases {
        assert_eq!(error_of(bytes), error, "{bytes:?}");
        assert_eq!(error.code(), code);
    }
    assert_eq!(load_json(br#"{"a":1}"#), Err(FileError::NotAnArray));
    assert_eq!(FileError::NotAnArray.code(), "file.not_an_array");
    assert_eq!(FileError::JsonMemberLimit.code(), "file.json_member_limit");
    assert_eq!(FileError::TooManyRows.code(), "file.too_many_rows");
    assert_eq!(FileError::TooManyColumns.code(), "file.too_many_columns");
    assert_eq!(FileError::CellTooLong.code(), "file.cell_too_long");
}

#[test]
fn no_error_text_holds_a_value() {
    for bytes in [
        &b"a\nsecret\"value\n"[..],
        br#"[{"secret":1,"secret":2}]"#,
        br#"[{"a":secret}]"#,
    ] {
        let error = error_of(bytes);
        assert!(!format!("{error} {error:?}").contains("secret"));
    }
}

#[test]
fn malformed_csv_quoting_is_unreadable() {
    for bytes in [
        &b"a,b\n1,x\"y\n"[..],
        b"a,b\n\"1\"x,2\n",
        b"a,b\n1,\"2",
        b"a,\"b\n",
    ] {
        assert_eq!(error_of(bytes), FileError::Unreadable, "{bytes:?}");
    }
}

#[test]
fn malformed_json_is_unreadable() {
    for text in [
        "[",
        "[{]",
        "[{}] x",
        "[{},]",
        r#"[{"a":01}]"#,
        r#"[{"a":1.}]"#,
        r#"[{"a":tru}]"#,
        r#"[{"a":"\x"}]"#,
        r#"[{"a":"\ud800"}]"#,
        r#"[{"a":"\u0000"}]"#,
        "[{\"a\":\"\t\"}]",
        r#"[{"a" 1}]"#,
    ] {
        assert_eq!(error_of(text.as_bytes()), FileError::Unreadable, "{text}");
    }
    assert_eq!(load(b"[{\"a\":\"\xff\"}]"), Err(FileError::Unreadable));
    assert_eq!(load_json(b"{\"a\":}"), Err(FileError::Unreadable));
}

#[test]
fn csv_cells_headers_and_row_findings() {
    let bytes = b"\xef\xbb\xbfname,,name,name (2)\r\n\"Ann \"\"A\"\"\",\"one\ntwo\nthree\",x,y\r\n\r\nshort\r\n";
    let (columns, records) = load(bytes).unwrap();
    assert_eq!(
        labels(&columns),
        ["name", "column_2", "name (2)", "name (2) (2)"]
    );
    assert_eq!(records.len(), 2);
    assert_eq!(
        texts(&records[0]),
        ["Ann \"A\"", "one\ntwo\nthree", "x", "y"]
    );
    assert!(!records[0].cell_count_mismatch);
    assert_eq!(
        (records[1].number, records[1].cell_count_mismatch),
        (2, true)
    );
}

#[test]
fn each_delimiter_is_detected_and_ties_follow_the_order() {
    for delimiter in Delimiter::ALL {
        let d = delimiter.as_str();
        let text = format!("a{d}b{d}c\n1{d}2{d}3\n4{d}5{d}6\n");
        let (dialect, (columns, _)) = load_with(text.as_bytes(), Overrides::default()).unwrap();
        assert_eq!(dialect.delimiter, Some(delimiter));
        assert_eq!(columns.len(), 3);
    }
    let detected = |text: &str| {
        detect(text.as_bytes(), Overrides::default())
            .unwrap()
            .delimiter
    };
    assert_eq!(detected("a;b,c\n1;2,3\n"), Some(Delimiter::Comma));
    assert_eq!(detected("only\none\n"), Some(Delimiter::Comma));
    // A delimiter inside quotes does not count, and a short row does not change the winner.
    assert_eq!(
        detected("a;b\n\"1,2,3\";x\ny\n3;4\n"),
        Some(Delimiter::Semicolon)
    );
}

#[test]
fn the_brazil_windows_1252_fixture_is_read() {
    let bytes =
        include_bytes!("../src/country_packs/br/imports/candidates.windows-1252.csv").as_slice();
    let (dialect, (columns, records)) = load_with(bytes, Overrides::default()).unwrap();
    assert_eq!(dialect.format, Format::Csv);
    assert_eq!(dialect.encoding, Some(Encoding::Windows1252));
    assert_eq!(dialect.delimiter, Some(Delimiter::Semicolon));
    let mut expected =
        include_str!("../src/country_packs/br/imports/candidates.expected.txt").lines();
    assert_eq!(Some(labels(&columns)[3]), expected.next());
    assert_eq!(Some(texts(&records[0])[0]), expected.next());
    let br = CountryPackRegistry::for_country(CountryCode::parse("BR").unwrap());
    let suggested = suggest(&columns, br);
    assert_eq!(suggested.get(&Target::FullName), Some(&0));
    assert_eq!(suggested.get(&Target::Email), Some(&1));
    assert_eq!(suggested.get(&Target::Phone), Some(&2));
    assert_eq!(suggested.get(&Target::CountryCode), Some(&3));
    assert_eq!(suggested.get(&Target::TaxId), Some(&4));
}

#[test]
fn an_encoding_override_is_used() {
    let overrides = Overrides {
        encoding: Some(Encoding::Utf8),
        ..Overrides::default()
    };
    assert_eq!(
        load_with(b"a\n\xe9\n", overrides).map(|_| ()),
        Err(FileError::Unreadable)
    );
    let overrides = Overrides {
        encoding: Some(Encoding::Windows1252),
        delimiter: Some(Delimiter::Pipe),
        ..Overrides::default()
    };
    let (_, (columns, records)) = load_with("a|b\né|2\n".as_bytes(), overrides).unwrap();
    assert_eq!(columns.len(), 2);
    assert_eq!(texts(&records[0]), ["Ã©", "2"]);
}

#[test]
fn json_paths_values_and_column_order() {
    let text = r#"  [
      {"contact.email":"a","contact":{"email":"b"},"":1.50e+3," x ":true,"n":null},
      {"tags":[{"k":1}],"Contact.email":"é😀","contact":{}}
    ]"#;
    let (columns, records) = load(text.as_bytes()).unwrap();
    let paths: Vec<Vec<&str>> = columns
        .iter()
        .map(|c| c.path.iter().map(String::as_str).collect())
        .collect();
    assert_eq!(
        paths,
        [
            vec!["contact.email"],
            vec!["contact", "email"],
            vec![""],
            vec![" x "],
            vec!["n"],
            vec!["tags"],
            vec!["Contact.email"],
        ]
    );
    assert_eq!(labels(&columns)[1], "contact.email (2)");
    assert_eq!(texts(&records[0]), ["a", "b", "1.50e+3", "true", ""]);
    assert_eq!(texts(&records[1]), ["", "", "", "", "", "<array>", "é😀"]);
}

#[test]
fn json_escapes_are_decoded_in_names_and_values() {
    let text = r#"[{"\u0061":"\u00e9 \uD83D\uDE00 \"\\\/\b\f\n\r\t"}]"#;
    let (columns, records) = load(text.as_bytes()).unwrap();
    assert_eq!(columns[0].path, ["a"]);
    assert_eq!(texts(&records[0]), ["é 😀 \"\\/\u{8}\u{c}\n\r\t"]);
}

#[test]
fn duplicate_members_are_found_everywhere() {
    for text in [
        r#"[{"a":1,"a":2}]"#,
        r#"[{"x":{"a":1,"a":2}}]"#,
        r#"[{"x":[{"a":1,"a":2}]}]"#,
        r#"[{"x":[[{"é":1,"é":2}]]}]"#,
        r#"[{"a":1,"\u0061":2}]"#,
        r#"[{"x":[[{"\u00e9":1,"é":2}]]}]"#,
        r#"[{"😀":1,"\ud83d\ude00":2}]"#,
        r#"[{"a/b":1,"a\/b":2}]"#,
    ] {
        assert_eq!(
            error_of(text.as_bytes()),
            FileError::DuplicateMember,
            "{text}"
        );
    }
    assert!(load(br#"[{"a":{"a":1}},{"a":2}]"#).is_ok());
}

fn object(names: impl IntoIterator<Item = String>) -> String {
    let members: Vec<String> = names.into_iter().map(|n| format!("\"{n}\":1")).collect();
    format!("{{{}}}", members.join(","))
}

/// The objects sit in an unsupported array, so only the tracking limits apply to them.
fn unmapped(object: &str) -> String {
    format!("[{{\"x\":[{object}]}}]")
}

#[test]
fn member_tracking_limits_exact_and_one_over() {
    let load_text = |text: String| load(text.as_bytes()).map(|_| ());
    let count = |n: usize| unmapped(&object((0..n).map(|i| i.to_string())));
    assert_eq!(load_text(count(200)), Ok(()));
    assert_eq!(load_text(count(201)), Err(FileError::JsonMemberLimit));

    let name = |bytes: usize| unmapped(&object(["a".repeat(bytes)]));
    assert_eq!(load_text(name(1_024)), Ok(()));
    assert_eq!(load_text(name(1_025)), Err(FileError::JsonMemberLimit));

    // 64 names of 1,024 bytes are 64 KiB.
    let total = |extra: bool| {
        let mut names: Vec<String> = (0..64).map(|i| format!("{i:01024}")).collect();
        if extra {
            names.push("z".into());
        }
        unmapped(&object(names))
    };
    assert_eq!(load_text(total(false)), Ok(()));
    assert_eq!(load_text(total(true)), Err(FileError::JsonMemberLimit));
}

#[test]
fn row_limit_exact_and_one_over() {
    let csv = |n: usize| format!("a\n{}", "1\n".repeat(n));
    let json = |n: usize| format!("[{}]", vec!["{}"; n].join(","));
    for text in [csv(50_000), json(50_000)] {
        assert_eq!(load(text.as_bytes()).map(|t| t.1.len()), Ok(50_000));
    }
    for text in [csv(50_001), json(50_001)] {
        assert_eq!(error_of(text.as_bytes()), FileError::TooManyRows);
    }
}

#[test]
fn column_limit_exact_and_one_over() {
    let csv = |n: usize| format!("{}\n", vec!["a"; n].join(","));
    let row = |n: usize| format!("a,b\n{}\n", vec!["1"; n].join(","));
    let json = |n: usize| format!("[{}]", object((0..n).map(|i| i.to_string())));
    let split = |n: usize| {
        format!(
            "[{},{}]",
            object((0..100).map(|i| i.to_string())),
            object((100..n).map(|i| i.to_string()))
        )
    };
    for text in [csv(200), row(200), json(200), split(200)] {
        assert!(load(text.as_bytes()).is_ok());
    }
    for text in [csv(201), row(201), split(201)] {
        assert_eq!(error_of(text.as_bytes()), FileError::TooManyColumns);
    }
}

#[test]
fn value_limit_counts_characters_exact_and_one_over() {
    for unit in ["a", "é", "\"\""] {
        let csv = |n: usize| format!("h\n\"{}\"\n", unit.repeat(n));
        assert!(load(csv(10_000).as_bytes()).is_ok(), "{unit}");
        assert_eq!(error_of(csv(10_001).as_bytes()), FileError::CellTooLong);
    }
    let text = |n: usize| format!("[{{\"a\":\"{}\"}}]", "é".repeat(n));
    let number = |n: usize| format!("[{{\"a\":{}}}]", "1".repeat(n));
    for make in [&text as &dyn Fn(usize) -> String, &number] {
        assert!(load(make(10_000).as_bytes()).is_ok());
        assert_eq!(error_of(make(10_001).as_bytes()), FileError::CellTooLong);
    }
}

#[test]
fn depth_limits_exact_and_one_over() {
    // Ten open containers: the file's array, the record, and eight more.
    let arrays = |n: usize| format!("[{{\"a\":{}{}}}]", "[".repeat(n), "]".repeat(n));
    assert!(load(arrays(8).as_bytes()).is_ok());
    assert_eq!(error_of(arrays(9).as_bytes()), FileError::NestedTooDeep);
    // Eight path levels.
    let path = |n: usize| format!("[{}1{}]", "{\"a\":".repeat(n), "}".repeat(n));
    assert_eq!(load(path(8).as_bytes()).map(|t| t.0[0].path.len()), Ok(8));
    assert_eq!(error_of(path(9).as_bytes()), FileError::NestedTooDeep);
}

/// Produces `head`, then `unit` repeated up to `size` bytes, and counts what was taken.
struct Generated {
    head: Vec<u8>,
    unit: Vec<u8>,
    size: usize,
    taken: Rc<Counter<usize>>,
}

impl Read for Generated {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let start = self.taken.get();
        let n = out.len().min(self.size.saturating_sub(start));
        for (i, byte) in out[..n].iter_mut().enumerate() {
            let at = start + i;
            *byte = match self.head.get(at) {
                Some(byte) => *byte,
                None => self.unit[(at - self.head.len()) % self.unit.len()],
            };
        }
        self.taken.set(start + n);
        Ok(n)
    }
}

const SIZE: usize = 25 * 1024 * 1024;

fn generated(
    head: impl AsRef<[u8]>,
    unit: impl AsRef<[u8]>,
) -> (BufReader<Generated>, Rc<Counter<usize>>) {
    let taken = Rc::new(Counter::new(0));
    let source = Generated {
        head: head.as_ref().to_vec(),
        unit: unit.as_ref().to_vec(),
        size: SIZE,
        taken: Rc::clone(&taken),
    };
    (BufReader::new(source), taken)
}

#[test]
fn an_oversized_token_is_refused_before_the_file_is_read() {
    let csv = Dialect {
        format: Format::Csv,
        encoding: Some(Encoding::Utf8),
        delimiter: Some(Delimiter::Comma),
    };
    let json = Dialect {
        format: Format::Json,
        encoding: None,
        delimiter: None,
    };
    let cases: [(Dialect, &str, &[u8], FileError); 6] = [
        (csv, "a\n\"", b"x", FileError::CellTooLong),
        // UTF-8 continuation bytes with no character before them.
        (csv, "a\n", b"\x80", FileError::Unreadable),
        (csv, "a\n", b",", FileError::TooManyColumns),
        (json, "[{\"a\":\"", b"x", FileError::CellTooLong),
        (json, "[{\"", b"x", FileError::JsonMemberLimit),
        (json, "[{\"a\":", b"[", FileError::NestedTooDeep),
    ];
    for (dialect, head, unit, expected) in cases {
        let (source, taken) = generated(head, unit);
        let result = read(source, dialect, |_| {});
        assert!(matches!(result, Err(ReadError::File(e)) if e == expected));
        assert!(taken.get() < 128 * 1024, "{head:?}: {}", taken.get());
    }
}

#[test]
fn records_of_a_25_mib_file_arrive_while_it_is_read() {
    let value = "x".repeat(1_000);
    let csv = (String::from("a\n"), format!("{value}\n"));
    let json = (String::from("["), format!("{{\"a\":\"{value}\"}},"));
    for (head, unit) in [csv, json] {
        let dialect = detect(generated(&head, &unit).0, Overrides::default());
        let dialect = dialect.map_err(|_| "detect").unwrap();
        let (source, taken) = generated(&head, &unit);
        let mut first = None;
        // The stream ends inside the JSON array, which only matters after the records.
        let _ = read(source, dialect, |_| {
            first.get_or_insert(taken.get());
        });
        assert!(first.unwrap() < 128 * 1024);
        assert_eq!(taken.get(), SIZE);
    }
}

#[test]
fn a_byte_order_mark_split_across_reads_is_skipped() {
    let source = BufReader::with_capacity(1, &b"\xef\xbb\xbf[{\"a\":1}]"[..]);
    let dialect = Dialect {
        format: Format::Json,
        encoding: None,
        delimiter: None,
    };
    assert_eq!(read(source, dialect, |_| {}).unwrap().len(), 1);
}

#[test]
fn a_source_failure_is_not_a_file_error() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("storage"))
        }
    }
    assert!(matches!(
        detect(BufReader::new(Broken), Overrides::default()),
        Err(ReadError::Source(_))
    ));
    for format in [Format::Csv, Format::Json] {
        let dialect = Dialect {
            format,
            encoding: Some(Encoding::Utf8),
            delimiter: Some(Delimiter::Comma),
        };
        assert!(matches!(
            read(BufReader::new(Broken), dialect, |_| {}),
            Err(ReadError::Source(_))
        ));
    }
}

#[test]
fn each_pack_suggests_from_its_synonyms() {
    let column = |label: &str| Column {
        label: label.into(),
        path: Vec::new(),
    };
    let check = |country: &str, header: &str, target: Target| {
        let pack = CountryPackRegistry::for_country(CountryCode::parse(country).unwrap());
        assert_eq!(
            suggest(&[column(header)], pack).get(&target),
            Some(&0),
            "{country} {header}"
        );
    };
    for country in ["US", "DE", "BR", "AR"] {
        check(country, "  E-Mail ", Target::Email);
        check(country, "Full Name", Target::FullName);
    }
    check("US", "SSN", Target::TaxId);
    check("DE", "Forename", Target::FirstName);
    // Spellings that differ from the synonym only in case or accents.
    for header in include_str!("../src/country_packs/br/imports/job_header_variants.txt").lines() {
        check("BR", header, Target::Job);
    }

    let generic = CountryPackRegistry::for_country(CountryCode::parse("AR").unwrap());
    assert!(suggest(&[column("unknown"), column("CPF")], generic).is_empty());
    // The first column wins, and a full name rules out its parts.
    let columns = [
        column("email"),
        column("e-mail"),
        column("name"),
        column("first name"),
    ];
    let suggested = suggest(&columns, generic);
    assert_eq!(suggested.get(&Target::Email), Some(&0));
    assert_eq!(suggested.get(&Target::FullName), Some(&2));
    assert_eq!(suggested.get(&Target::FirstName), None);
}

fn table() -> impl Strategy<Value = Vec<Vec<String>>> {
    (1..5usize).prop_flat_map(|width| {
        let cell = "[a-zé€ ,;|\t\"\r\n{}\\[\\]]{0,8}";
        proptest::collection::vec(proptest::collection::vec(cell, width), 0..6)
    })
}

proptest! {
    #[test]
    fn writing_and_reading_a_csv_table_gives_the_same_cells(
        rows in table(),
        delimiter in proptest::sample::select(Delimiter::ALL.to_vec()),
    ) {
        let width = rows.first().map_or(1, Vec::len);
        let mut writer = csv::WriterBuilder::new().delimiter(delimiter.as_str().as_bytes()[0]).from_writer(Vec::new());
        writer.write_record((0..width).map(|i| format!("h{i}"))).unwrap();
        for row in &rows {
            writer.write_record(row).unwrap();
        }
        let bytes = writer.into_inner().unwrap();
        let overrides = Overrides { delimiter: Some(delimiter), ..Overrides::default() };
        let (_, (_, records)) = load_with(&bytes, overrides).unwrap();
        let read: Vec<Vec<&str>> = records.iter().map(texts).collect();
        prop_assert_eq!(read, rows);
    }

    #[test]
    fn writing_and_reading_a_json_table_gives_the_same_cells(rows in table()) {
        let objects: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                row.iter()
                    .enumerate()
                    .map(|(i, cell)| (format!("h{i}"), cell.clone().into()))
                    .collect::<serde_json::Map<_, _>>()
                    .into()
            })
            .collect();
        let bytes = serde_json::to_vec(&objects).unwrap();
        let (_, records) = load(&bytes).unwrap();
        let read: Vec<Vec<&str>> = records.iter().map(texts).collect();
        prop_assert_eq!(read, rows);
    }
}

/// Reads with a buffer of `capacity` bytes, so that a mark can arrive split.
fn load_split(bytes: &[u8], capacity: usize) -> (Dialect, Table) {
    let source = || BufReader::with_capacity(capacity, bytes);
    let dialect = detect(source(), Overrides::default()).unwrap();
    let mut records = Vec::new();
    let columns = read(source(), dialect, |record| records.push(record)).unwrap();
    (dialect, (columns, records))
}

#[test]
fn every_leading_byte_order_mark_is_dropped() {
    for file in [
        &b"name,email\nAna,a@example.com\n"[..],
        br#"[{"name":"Ana"}]"#,
    ] {
        let marked = [b"\xef\xbb\xbf\xef\xbb\xbf", file].concat();
        let plain = load_split(file, 8192);
        for capacity in [1, 8192] {
            assert_eq!(load_split(&marked, capacity), plain, "{capacity}");
        }
    }
}

#[test]
fn a_skipped_value_has_the_character_limit_too() {
    let long = |n: usize| "é".repeat(n);
    let digits = |n: usize| "1".repeat(n);
    for (limit, expected) in [(10_000, None), (10_001, Some(FileError::CellTooLong))] {
        for array in [
            format!("[\"{}\"]", long(limit)),
            format!("[{}]", digits(limit)),
            format!("[{{\"a\":\"{}\"}}]", long(limit)),
            format!("[{{\"a\":{}}}]", digits(limit)),
        ] {
            let file = format!("[{{\"tags\":{array}}}]");
            assert_eq!(load_json(file.as_bytes()).err(), expected, "{limit}");
        }
    }
}

#[test]
fn debug_output_holds_nothing_from_the_file() {
    let (columns, records) = load(b"MARKER,b\nMARKER,\n").unwrap();
    let (nested, _) = load_json(br#"[{"MARKER":{"MARKER":1}}]"#).unwrap();
    let shown = format!("{columns:?} {records:?} {nested:?}");
    assert!(!shown.contains("MARKER"), "{shown}");
    assert!(
        shown.contains("number: 1") && shown.contains("Text"),
        "{shown}"
    );
}

#[test]
fn a_record_names_the_line_it_starts_on() {
    let lines = |bytes: &[u8]| {
        let (_, records) = load(bytes).unwrap();
        records.iter().map(|record| record.line).collect::<Vec<_>>()
    };
    // A quoted value that spans two lines, a blank line, and CRLF endings.
    assert_eq!(lines(b"a,b\n1,\"x\ny\"\n2,z\n\n3,w\n"), [2, 4, 6]);
    assert_eq!(lines(b"a,b\r\n1,\"x\r\ny\"\r\n\r\n2,z\r\n"), [2, 5]);
    assert_eq!(lines(b"a,b\r1,x\r\r2,z"), [2, 4]);
    // The same lines when the source gives one byte at a time.
    let source = BufReader::with_capacity(1, &b"a,b\r\n1,\"x\r\ny\"\r\n\r\n2,z\r\n"[..]);
    let dialect = Dialect {
        format: Format::Csv,
        delimiter: Some(Delimiter::Comma),
        encoding: Some(Encoding::Utf8),
    };
    let mut seen = Vec::new();
    read(source, dialect, |record| seen.push(record.line)).unwrap();
    assert_eq!(seen, [2, 5]);
    let (_, records) = load_json(
        br#"[{"a":1},
        {"a":2}]"#,
    )
    .unwrap();
    assert_eq!(records.iter().map(|r| r.line).collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn a_blank_json_member_name_gets_a_numbered_label_and_keeps_its_path() {
    let (columns, _) = load_json(br#"[{"a":"1","":"2","   ":"3","column_2":"4"}]"#).unwrap();

    assert_eq!(
        labels(&columns),
        ["a", "column_2", "column_3", "column_2 (2)"]
    );
    let paths: Vec<_> = columns.iter().map(|column| column.path.clone()).collect();
    assert_eq!(paths, [["a"], [""], ["   "], ["column_2"]]);
}
