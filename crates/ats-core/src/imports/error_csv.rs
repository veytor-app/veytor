//! `errors.csv` (migration importer spec §7.4): one record for each error of a row, in the
//! caller's locale, with cells that no spreadsheet reads as a formula. The messages are the ones
//! the pages show, from the locale bundles.

use std::sync::LazyLock;

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::Target;
use super::model::{Row, RowValues};
use crate::country_packs::NoticeLocale;

fn bundle(text: &str) -> Value {
    serde_json::from_str::<Value>(text)
        .map(|mut bundle| bundle["imports"]["codes"].take())
        .unwrap_or_default()
}

static EN_US: LazyLock<Value> =
    LazyLock::new(|| bundle(include_str!("../../../../frontend/src/locales/en-US.json")));
static PT_BR: LazyLock<Value> =
    LazyLock::new(|| bundle(include_str!("../../../../frontend/src/locales/pt-BR.json")));

/// What `code` means in `locale`, or the code itself.
fn message(code: &str, locale: NoticeLocale) -> &str {
    let bundle: &'static Value = match locale {
        NoticeLocale::PtBr => &PT_BR,
        _ => &EN_US,
    };
    code.split('.')
        .try_fold(bundle, |value, member| value.get(member))
        .and_then(Value::as_str)
        .unwrap_or(code)
}

/// A cell that a spreadsheet would read as a formula gets `Text: ` in front (§7.4).
fn inert(cell: &str) -> String {
    let significant = cell
        .nfkc()
        .find(|c| {
            !(c.is_whitespace()
                || c.is_control()
                || c.general_category() == GeneralCategory::Format)
        })
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@'));
    if significant || cell.starts_with(['\t', '\r', '\n']) {
        format!("Text: {cell}")
    } else {
        cell.to_owned()
    }
}

const VALUE_HEADERS: [&str; 10] = [
    "full_name",
    "email",
    "phone",
    "linkedin_url",
    "country_code",
    "locale",
    "last_activity_on",
    "job_id",
    "stage_id",
    "tax_id_present",
];

fn values(values: Option<&RowValues>) -> [String; 10] {
    let Some(v) = values else {
        return Default::default();
    };
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    [
        text(&v.full_name),
        text(&v.email),
        text(&v.phone),
        text(&v.linkedin_url),
        text(&v.country_code),
        text(&v.locale),
        text(&v.last_activity_on),
        v.job_id
            .map(|id| id.as_uuid().to_string())
            .unwrap_or_default(),
        v.stage_id
            .map(|id| id.as_uuid().to_string())
            .unwrap_or_default(),
        v.tax_id.is_some().to_string(),
    ]
}

/// The file: a byte order mark, the header, and the errors of each row given to [`Self::row`].
pub struct ErrorCsv {
    writer: csv::Writer<Vec<u8>>,
    locale: NoticeLocale,
}

impl ErrorCsv {
    pub fn new(locale: NoticeLocale) -> Result<Self, csv::Error> {
        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer("\u{feff}".as_bytes().to_vec());
        writer.write_record(
            ["line", "field", "column", "code", "message"]
                .into_iter()
                .chain(VALUE_HEADERS),
        )?;
        Ok(Self { writer, locale })
    }

    /// Writes the commit's errors of a processed row, the preview's before. `column` names the
    /// file's column of a field, `None` once the columns are deleted.
    pub fn row<'a>(
        &mut self,
        row: &Row,
        column: impl Fn(Target) -> Option<&'a str>,
    ) -> Result<(), csv::Error> {
        let errors = if row.committed_action.is_some() {
            &row.committed_errors
        } else {
            &row.preview_errors
        };
        if errors.is_empty() {
            return Ok(());
        }
        let values = values(row.values.as_ref());
        for error in errors {
            // A line that holds a key is said in words (§6.4 rules 6 and 7).
            let mut text = message(error.code.as_str(), self.locale).to_owned();
            for line in error
                .conflicts
                .iter()
                .filter_map(|conflict| conflict.holder_line)
                .chain(error.holder_line)
                .collect::<std::collections::BTreeSet<_>>()
            {
                let word = message("holder_line", self.locale);
                text = format!("{text} {}", word.replace("{{line}}", &line.to_string()));
            }
            let cells = [
                row.line.to_string(),
                error
                    .field
                    .map(Target::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                error.field.and_then(&column).unwrap_or_default().to_owned(),
                error.code.as_str().to_owned(),
                text,
            ];
            self.writer
                .write_record(cells.iter().chain(&values).map(|cell| inert(cell)))?;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<Vec<u8>, csv::Error> {
        self.writer
            .into_inner()
            .map_err(|error| csv::Error::from(error.into_error()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::RowErrorCode;
    use super::*;

    #[test]
    fn a_formula_is_made_inert() {
        for cell in [
            "=1+1",
            "+55",
            "-2",
            "@x",
            "  =a",
            "\u{200b}=a",
            "\u{ff1d}a",
            "\ta",
            "\ra",
            "\na",
        ] {
            assert_eq!(inert(cell), format!("Text: {cell}"), "{cell:?}");
        }
        for cell in ["", "a=b", "Ana", "12"] {
            assert_eq!(inert(cell), cell);
        }
    }

    proptest::proptest! {
        #[test]
        fn no_cell_starts_a_formula(cell in "\\PC*") {
            let shown = inert(&cell);
            proptest::prop_assert!(!shown.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']));
        }
    }

    #[test]
    fn every_row_code_has_a_message_in_both_locales() {
        for locale in NoticeLocale::ALL {
            for code in RowErrorCode::ALL {
                assert_ne!(message(code.as_str(), locale), code.as_str(), "{code:?}");
            }
            assert_ne!(message("holder_line", locale), "holder_line");
        }
    }
}
