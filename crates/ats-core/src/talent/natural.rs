//! A natural-language search (talent pool search spec §7.3): the numbers held back from the
//! model, what it is asked, and the server's validation and repair of its answer. The model
//! translates; it decides nothing.

use jiff::civil::Date;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::LazyLock;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use crate::ai::{JsonSchema, Label, StructuredRequest, UntrustedInput};
use crate::country_packs::{
    CountryCode, CountryPackRegistry, DistanceUnit, currency_exponent, is_known_currency,
};

use super::text::number_runs;

/// The gateway purpose of the translation.
pub const PURPOSE: &str = "talent_search.parse";
/// The gateway label of the one untrusted input.
pub const QUERY_LABEL: &str = "recruiter_query";

const MAX_OUTPUT_TOKENS: u32 = 1_500;
const MAX_YEARS: i128 = 50;
const MAX_RADIUS: i128 = 500;
const MAX_PAY_CENTS: i128 = 100_000_000_000;

/// `text` with every placeholder `⟦nK⟧` replaced by what `with` gives for its reference `nK`.
fn replace_placeholders<'a>(text: &str, with: impl Fn(&str) -> &'a str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('⟦') {
        out.push_str(&rest[..at]);
        let after = &rest[at + '⟦'.len_utf8()..];
        let reference = after.split_once('⟧').filter(|(reference, _)| {
            reference
                .strip_prefix('n')
                .is_some_and(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
        });
        match reference {
            Some((reference, tail)) => {
                out.push_str(with(reference));
                rest = tail;
            }
            None => {
                out.push('⟦');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A canonical query whose number runs are replaced by `⟦n1⟧`, `⟦n2⟧`, …, and the mapping, which
/// lives only as long as the request. It holds recruiter text, so it has no `Debug`.
pub struct HeldQuery {
    canonical: String,
    text: String,
    runs: Vec<String>,
}

impl HeldQuery {
    /// Takes the canonical form of the query.
    pub fn new(canonical: String) -> Self {
        let mut text = String::with_capacity(canonical.len());
        let mut runs = Vec::new();
        let mut kept_to = 0;
        for range in number_runs(&canonical, true) {
            text.push_str(&canonical[kept_to..range.start]);
            runs.push(canonical[range.clone()].to_owned());
            text.push_str(&format!("⟦n{}⟧", runs.len()));
            kept_to = range.end;
        }
        text.push_str(&canonical[kept_to..]);
        Self {
            canonical,
            text,
            runs,
        }
    }

    /// What is sent to the provider.
    pub fn text(&self) -> &str {
        &self.text
    }

    fn run(&self, reference: &str) -> Option<&str> {
        let index: usize = reference.strip_prefix('n')?.parse().ok()?;
        self.runs.get(index.checked_sub(1)?).map(String::as_str)
    }

    /// Each placeholder put back as typed, for what the recruiter reads.
    fn restored(&self, text: &str) -> String {
        replace_placeholders(text, |reference| self.run(reference).unwrap_or_default())
    }
}

/// Without any placeholder, for what is searched.
fn without_placeholders(text: &str) -> String {
    replace_placeholders(text, |_| " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// What the trusted instructions tell the model about the unit.
pub struct UnitContext {
    pub country: CountryCode,
    /// The unit's ISO 4217 currency.
    pub currency: String,
    pub distance_unit: DistanceUnit,
    pub today: Date,
}

/// The translation request. Only the held text is untrusted input.
pub fn request(held: &HeldQuery, unit: &UnitContext) -> StructuredRequest {
    let contract_types = CountryPackRegistry::contract_types(unit.country)
        .iter()
        .map(|kind| format!("{} ({})", kind.id, kind.label))
        .collect::<Vec<_>>()
        .join(", ");
    let distance = match unit.distance_unit {
        DistanceUnit::Km => "kilometres",
        DistanceUnit::Mi => "miles",
    };
    let instructions = format!(
        "You translate a recruiter's search of a talent pool, given in the input labelled \
         {QUERY_LABEL}, into a structured filter.\n\
         The unit's country is {country}. Its contract type IDs are: {contract_types}. Its \
         currency is {currency}. Distances are in {distance}. Today is {today}.\n\
         Answer with:\n\
         - filter: what the query states about skills, years of experience, location, pay \
         ceiling and contract types. Leave out every member the query does not state.\n\
         - semantic_text: the meaning of the query without the parts the filter already holds, in \
         the query's language. It may be empty.\n\
         - unparsed: the parts of the query you could not map, as written.\n\
         For a location, source_text holds the words of the query it came from, as written.\n\
         A placeholder such as ⟦n1⟧ stands for a number you cannot see. Use a placeholder only as \
         the value of experience.min_years, experience.max_years, location.postal_code, \
         location.radius or compensation.max_amount, as {{\"ref\": \"n1\", \"times\": 1}}, where \
         times is 1, 1000 or 1000000 (\"⟦n1⟧k\" is times 1000). Each of these members also \
         accepts a number that you write yourself from a single digit or from words.\n\
         Never add a member about a person's age, sex, gender, race, religion, nationality, \
         disability, family or any other protected characteristic.",
        country = unit.country.as_str(),
        currency = unit.currency,
        today = unit.today,
    );
    StructuredRequest {
        instructions,
        untrusted: vec![UntrustedInput::new(
            Label::new(QUERY_LABEL).expect("a label of the pattern"),
            held.text(),
        )],
        schema: schema().clone(),
        max_output_tokens: MAX_OUTPUT_TOKENS,
    }
}

/// The JSON Schema of the model's answer.
pub fn schema() -> &'static JsonSchema {
    static SCHEMA: LazyLock<JsonSchema> = LazyLock::new(|| {
        let countries: Vec<&str> = CountryCode::all().map(CountryCode::as_str).collect();
        let reference = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["ref", "times"],
            "properties": {
                "ref": { "type": "string", "pattern": "^n[0-9]{1,4}$" },
                "times": { "enum": [1, 1000, 1_000_000] }
            }
        });
        let number = json!({
            "anyOf": [{ "type": "number", "minimum": 0 }, reference, { "type": "null" }]
        });
        let object = |properties: Value, required: Value| {
            json!({
                "type": ["object", "null"],
                "additionalProperties": false,
                "required": required,
                "properties": properties
            })
        };
        let text =
            |min: u32, max: u32| json!({ "type": "string", "minLength": min, "maxLength": max });
        JsonSchema::new(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["semantic_text", "filter", "unparsed"],
            "properties": {
                "semantic_text": text(0, 500),
                "filter": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "skills": { "type": "array", "maxItems": 10, "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["name"],
                            "properties": { "name": text(1, 120) }
                        }},
                        "experience": object(
                            json!({ "min_years": number, "max_years": number }),
                            json!([]),
                        ),
                        "location": object(
                            json!({
                                "country_code": { "enum": countries },
                                "postal_code": { "anyOf": [text(1, 20), reference, { "type": "null" }] },
                                "radius": number,
                                "source_text": { "type": ["string", "null"], "maxLength": 500 }
                            }),
                            json!(["country_code"]),
                        ),
                        "compensation": object(
                            json!({
                                "max_amount": number,
                                "currency": text(3, 3),
                                "period": { "enum": ["year", "month", "week", "day", "hour"] }
                            }),
                            json!(["max_amount", "currency", "period"]),
                        ),
                        "contract_types": { "type": "array", "maxItems": 10, "items": text(1, 64) }
                    }
                },
                "unparsed": { "type": "array", "maxItems": 5, "items": text(1, 200) }
            }
        }))
        .expect("the translation schema is valid")
    });
    &SCHEMA
}

/// The model's answer, as [`schema`] allows it.
#[derive(Deserialize)]
pub struct Translation {
    semantic_text: String,
    filter: Filter,
    unparsed: Vec<String>,
}

#[derive(Deserialize)]
struct Filter {
    #[serde(default)]
    skills: Vec<Skill>,
    #[serde(default)]
    experience: Option<Experience>,
    #[serde(default)]
    location: Option<Location>,
    #[serde(default)]
    compensation: Option<Compensation>,
    #[serde(default)]
    contract_types: Vec<String>,
}

#[derive(Deserialize)]
struct Skill {
    name: String,
}

#[derive(Deserialize)]
struct Experience {
    #[serde(default)]
    min_years: Option<Number>,
    #[serde(default)]
    max_years: Option<Number>,
}

#[derive(Deserialize)]
struct Location {
    country_code: String,
    #[serde(default)]
    postal_code: Option<PostalCode>,
    #[serde(default)]
    radius: Option<Number>,
    #[serde(default)]
    source_text: Option<String>,
}

#[derive(Deserialize)]
struct Compensation {
    max_amount: Option<Number>,
    currency: String,
    period: PayPeriod,
}

/// The period of a pay ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayPeriod {
    Year,
    Month,
    Week,
    Day,
    Hour,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Number {
    Written(f64),
    Reference {
        #[serde(rename = "ref")]
        reference: String,
        times: u32,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PostalCode {
    Written(String),
    Reference {
        #[serde(rename = "ref")]
        reference: String,
    },
}

/// Why a member of the answer was dropped or changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteCode {
    ContractTypeUnknown,
    CurrencyUnknown,
    PostalCodeInvalid,
    RadiusWithoutPostalCode,
    RadiusClamped,
    ExperienceRangeInvalid,
    NumberReferenceUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub code: NoteCode,
    pub pointer: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Place {
    pub country_code: String,
    pub postal_code: Option<String>,
    /// In the unit's distance unit.
    pub radius: Option<u32>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct PayCeiling {
    /// Minor units of `currency`.
    pub max_cents: i64,
    pub currency: String,
    pub period: PayPeriod,
}

/// The answer after the server's validation: what the structured search runs. It holds recruiter
/// text, so it has no `Debug`.
pub struct Interpretation {
    pub semantic_text: String,
    pub skills: Vec<String>,
    pub min_years: Option<u32>,
    pub max_years: Option<u32>,
    pub location: Option<Place>,
    /// The words of the query the location came from.
    pub location_source_text: Option<String>,
    pub compensation: Option<PayCeiling>,
    pub contract_types: Vec<String>,
    /// The parts of the query that no member holds.
    pub unparsed: Vec<String>,
    pub notes: Vec<Note>,
}

/// The value of a decimal digit of any script: each script's ten are consecutive, from zero.
fn digit_value(c: char) -> u32 {
    let decimal = |code: u32| {
        char::from_u32(code).is_some_and(|c| c.general_category() == GeneralCategory::DecimalNumber)
    };
    let code = u32::from(c);
    let mut before = 0;
    while before < code && decimal(code - before - 1) {
        before += 1;
    }
    before % 10
}

fn is_decimal(c: char) -> bool {
    c.general_category() == GeneralCategory::DecimalNumber
}

/// A number run in hundredths: a `.` or `,` followed by one or two final digits is the decimal
/// mark, and every other separator is removed.
fn hundredths(run: &str) -> i128 {
    let (whole, fraction) = match run.rfind(['.', ',']) {
        Some(at)
            if (1..=2).contains(&run[at + 1..].chars().count())
                && run[at + 1..].chars().all(is_decimal) =>
        {
            (&run[..at], &run[at + 1..])
        }
        _ => (run, ""),
    };
    let push = |value: i128, c: char| {
        value
            .saturating_mul(10)
            .saturating_add(i128::from(digit_value(c)))
    };
    let mut value = whole.chars().filter(|c| is_decimal(*c)).fold(0, push);
    let mut digits = fraction.chars();
    for _ in 0..2 {
        value = push(value, digits.next().unwrap_or('0'));
    }
    value
}

/// The server's validation and repair of the answer (spec §7.3 steps 3 and 4). `located` says
/// whether the deployment can place a postal code.
pub fn resolve(
    held: &HeldQuery,
    answer: Translation,
    unit_country: CountryCode,
    located: impl Fn(CountryCode, &str) -> bool,
) -> Interpretation {
    let mut notes = Vec::new();
    let filter = answer.filter;
    let mut note = |code, pointer: &str| {
        notes.push(Note {
            code,
            pointer: pointer.to_owned(),
        });
    };
    // In hundredths; a reference to a placeholder the query does not have drops its member.
    let value = |number: Option<Number>| -> Result<Option<i128>, ()> {
        match number {
            None => Ok(None),
            #[allow(clippy::cast_possible_truncation)]
            Some(Number::Written(written)) => Ok(Some((written * 100.0).round() as i128)),
            Some(Number::Reference { reference, times }) => held
                .run(&reference)
                .map(|run| Some(hundredths(run).saturating_mul(i128::from(times))))
                .ok_or(()),
        }
    };

    let mut skills = Vec::new();
    for skill in filter.skills {
        let name = without_placeholders(&skill.name);
        if !name.is_empty() {
            skills.push(name);
        }
    }

    let (mut min_years, mut max_years) = (None, None);
    if let Some(experience) = filter.experience {
        for (stated, member, pointer) in [
            (
                experience.min_years,
                &mut min_years,
                "/filter/experience/min_years",
            ),
            (
                experience.max_years,
                &mut max_years,
                "/filter/experience/max_years",
            ),
        ] {
            match value(stated) {
                Err(()) => note(NoteCode::NumberReferenceUnknown, pointer),
                Ok(None) => {}
                // The filter holds whole years. Rounding down hides nobody who qualifies.
                Ok(Some(years)) if years / 100 <= MAX_YEARS => {
                    *member = u32::try_from(years / 100).ok();
                }
                Ok(Some(_)) => note(NoteCode::ExperienceRangeInvalid, pointer),
            }
        }
        if min_years.zip(max_years).is_some_and(|(min, max)| min > max) {
            (min_years, max_years) = (None, None);
            note(NoteCode::ExperienceRangeInvalid, "/filter/experience");
        }
    }

    let mut location = None;
    let mut location_source_text = None;
    if let Some(stated) = filter.location
        && let Some(country) = CountryCode::parse(&stated.country_code)
    {
        let postal_pointer = "/filter/location/postal_code";
        let mut postal_code = match stated.postal_code {
            None => None,
            Some(PostalCode::Written(code)) => Some(held.restored(&code)),
            Some(PostalCode::Reference { reference }) => {
                let run = held.run(&reference);
                if run.is_none() {
                    note(NoteCode::NumberReferenceUnknown, postal_pointer);
                }
                run.map(str::to_owned)
            }
        };
        if postal_code
            .as_deref()
            .is_some_and(|code| CountryPackRegistry::normalize_postal_code(country, code).is_none())
        {
            note(NoteCode::PostalCodeInvalid, postal_pointer);
            postal_code = None;
        }
        let radius_pointer = "/filter/location/radius";
        let mut radius = match value(stated.radius) {
            Err(()) => {
                note(NoteCode::NumberReferenceUnknown, radius_pointer);
                None
            }
            Ok(None) => None,
            Ok(Some(_)) if postal_code.is_none() => {
                note(NoteCode::RadiusWithoutPostalCode, radius_pointer);
                None
            }
            Ok(Some(radius)) => {
                let whole = radius.saturating_add(50) / 100;
                let kept = whole.clamp(1, MAX_RADIUS);
                if kept != whole {
                    note(NoteCode::RadiusClamped, radius_pointer);
                }
                u32::try_from(kept).ok()
            }
        };
        // A radius around a code the deployment cannot place would refuse the whole search.
        if radius.is_some()
            && postal_code
                .as_deref()
                .is_some_and(|code| !located(country, code))
        {
            note(NoteCode::PostalCodeInvalid, postal_pointer);
            (postal_code, radius) = (None, None);
        }
        location_source_text = stated
            .source_text
            .map(|text| held.restored(&text))
            .filter(|text| !text.is_empty() && held.canonical.contains(text.as_str()));
        location = Some(Place {
            country_code: country.as_str().to_owned(),
            postal_code,
            radius,
        });
    }

    let mut compensation = None;
    if let Some(pay) = filter.compensation {
        let pointer = "/filter/compensation/max_amount";
        match value(pay.max_amount) {
            Err(()) => note(NoteCode::NumberReferenceUnknown, pointer),
            Ok(None) => {}
            Ok(Some(_)) if !is_known_currency(&pay.currency) => {
                note(NoteCode::CurrencyUnknown, "/filter/compensation/currency");
            }
            Ok(Some(amount)) => {
                let minor =
                    amount.saturating_mul(10_i128.pow(currency_exponent(&pay.currency))) / 100;
                compensation = i64::try_from(minor.clamp(0, MAX_PAY_CENTS))
                    .ok()
                    .map(|max_cents| PayCeiling {
                        max_cents,
                        currency: pay.currency,
                        period: pay.period,
                    });
            }
        }
    }

    let country = location
        .as_ref()
        .and_then(|place| CountryCode::parse(&place.country_code))
        .unwrap_or(unit_country);
    let known = CountryPackRegistry::contract_types(country);
    let mut contract_types = Vec::new();
    for (i, id) in filter.contract_types.into_iter().enumerate() {
        if known.iter().any(|kind| kind.id == id) {
            contract_types.push(id);
        } else {
            note(
                NoteCode::ContractTypeUnknown,
                &format!("/filter/contract_types/{i}"),
            );
        }
    }

    Interpretation {
        semantic_text: without_placeholders(&answer.semantic_text),
        skills,
        min_years,
        max_years,
        location,
        location_source_text,
        compensation,
        contract_types,
        unparsed: answer
            .unparsed
            .iter()
            .map(|part| held.restored(part))
            .filter(|part| !part.trim().is_empty())
            .collect(),
        notes,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn country(code: &str) -> CountryCode {
        CountryCode::parse(code).unwrap()
    }

    fn held(query: &str) -> HeldQuery {
        HeldQuery::new(query.to_owned())
    }

    fn resolved(query: &str, answer: Value) -> Interpretation {
        assert!(schema().is_valid(&answer), "{answer}");
        let answer = serde_json::from_value(answer).unwrap();
        resolve(&held(query), answer, country("US"), |_, code| {
            code != "99999"
        })
    }

    fn filtered(query: &str, filter: Value) -> Interpretation {
        resolved(
            query,
            json!({ "semantic_text": "", "filter": filter, "unparsed": [] }),
        )
    }

    fn codes(interpretation: &Interpretation) -> Vec<(NoteCode, &str)> {
        interpretation
            .notes
            .iter()
            .map(|note| (note.code, note.pointer.as_str()))
            .collect()
    }

    fn reference(name: &str, times: u32) -> Value {
        json!({ "ref": name, "times": times })
    }

    #[test]
    fn number_runs_are_held_back_and_single_digits_are_not() {
        let held = held("5 years, under $120k near 01310-100, level 1,5");

        assert_eq!(held.text(), "5 years, under $⟦n1⟧k near ⟦n2⟧, level ⟦n3⟧");
    }

    #[test]
    fn references_resolve_to_the_typed_numbers() {
        let query = "at least 10 years, under $120k";
        let found = filtered(
            query,
            json!({
                "experience": { "min_years": reference("n1", 1) },
                "compensation": {
                    "max_amount": reference("n2", 1000), "currency": "USD", "period": "year"
                },
            }),
        );

        assert_eq!(found.min_years, Some(10));
        assert_eq!(found.compensation.unwrap().max_cents, 12_000_000);
        assert_eq!(found.notes, []);
    }

    #[test]
    fn a_decimal_mark_is_read_and_group_marks_are_removed() {
        for (run, expected) in [
            ("2.5", 250),
            ("7,5", 750),
            ("12.50", 1250),
            ("120,000", 12_000_000),
            ("1.000.000", 100_000_000),
            ("+55 (11)", 551_100),
            ("٤٢", 4200),
        ] {
            assert_eq!(hundredths(run), expected, "{run}");
        }
    }

    #[test]
    fn a_fraction_of_a_year_rounds_down_and_of_the_minor_unit_is_kept() {
        let found = filtered(
            "2.5 years, 7,5k",
            json!({
                "experience": { "min_years": reference("n1", 1) },
                "compensation": {
                    "max_amount": reference("n2", 1000), "currency": "JPY", "period": "month"
                },
            }),
        );

        assert_eq!(found.min_years, Some(2));
        assert_eq!(found.compensation.unwrap().max_cents, 7_500);
    }

    #[test]
    fn a_reference_to_a_missing_placeholder_drops_the_member() {
        let found = filtered(
            "senior",
            json!({ "experience": { "min_years": reference("n1", 1), "max_years": 5 } }),
        );

        assert_eq!((found.min_years, found.max_years), (None, Some(5)));
        assert_eq!(
            codes(&found),
            [(
                NoteCode::NumberReferenceUnknown,
                "/filter/experience/min_years"
            )]
        );
    }

    #[test]
    fn each_repair_gives_its_note() {
        for (filter, expected) in [
            (
                json!({ "contract_types": ["nope"] }),
                (NoteCode::ContractTypeUnknown, "/filter/contract_types/0"),
            ),
            (
                json!({ "compensation": { "max_amount": 1, "currency": "ZZZ", "period": "year" } }),
                (NoteCode::CurrencyUnknown, "/filter/compensation/currency"),
            ),
            (
                json!({ "location": { "country_code": "US", "postal_code": "not a code" } }),
                (NoteCode::PostalCodeInvalid, "/filter/location/postal_code"),
            ),
            (
                json!({ "location": { "country_code": "US", "radius": 5 } }),
                (NoteCode::RadiusWithoutPostalCode, "/filter/location/radius"),
            ),
            (
                json!({ "location": { "country_code": "US", "postal_code": "10001", "radius": 900 } }),
                (NoteCode::RadiusClamped, "/filter/location/radius"),
            ),
            (
                json!({ "location": { "country_code": "US", "postal_code": "99999", "radius": 5 } }),
                (NoteCode::PostalCodeInvalid, "/filter/location/postal_code"),
            ),
            (
                json!({ "experience": { "min_years": 9, "max_years": 3 } }),
                (NoteCode::ExperienceRangeInvalid, "/filter/experience"),
            ),
        ] {
            let found = filtered("query", filter.clone());
            assert_eq!(codes(&found), [expected], "{filter}");
        }
    }

    #[test]
    fn shown_parts_get_the_typed_digits_and_searched_parts_lose_them() {
        let found = resolved(
            "java 17 near 01310-100",
            json!({
                "semantic_text": "java ⟦n1⟧ developer",
                "filter": {
                    "skills": [{ "name": "Java ⟦n1⟧" }, { "name": "⟦n1⟧" }],
                    "location": {
                        "country_code": "BR",
                        "postal_code": { "ref": "n2", "times": 1 },
                        "source_text": "near ⟦n2⟧",
                    },
                },
                "unparsed": ["java ⟦n1⟧"],
            }),
        );

        assert_eq!(found.semantic_text, "java developer");
        assert_eq!(found.skills, ["Java"]);
        assert_eq!(
            found.location.unwrap().postal_code.as_deref(),
            Some("01310-100")
        );
        assert_eq!(
            found.location_source_text.as_deref(),
            Some("near 01310-100")
        );
        assert_eq!(found.unparsed, ["java 17"]);
    }

    #[test]
    fn a_source_text_that_is_not_in_the_query_is_dropped() {
        let found = filtered(
            "developers",
            json!({ "location": { "country_code": "BR", "source_text": "Brazilian" } }),
        );

        assert_eq!(found.location_source_text, None);
        assert!(found.location.is_some());
    }

    #[test]
    fn a_member_outside_the_schema_is_refused() {
        for answer in [
            json!({ "semantic_text": "", "filter": {}, "unparsed": [], "extra": 1 }),
            json!({ "semantic_text": "", "filter": { "age": 30 }, "unparsed": [] }),
        ] {
            assert!(!schema().is_valid(&answer), "{answer}");
        }
    }

    proptest! {
        #[test]
        fn the_held_text_holds_no_digit_of_a_run(query in "[a-z0-9 ,.+()-]{0,80}") {
            let held = held(&query);
            let left = without_placeholders(held.text());
            prop_assert!(number_runs(&left, true).is_empty() || !held.runs.is_empty());
            prop_assert_eq!(held.restored(held.text()), query);
        }
    }
}
