//! The national phone plan of a country (ADR 0010 section 2): its calling code and the trunk
//! prefix a number is dialed with inside the country. The data is each pack's `phone.tsv`
//! (REL-06); this module only parses it.

use std::collections::BTreeMap;

use super::CountryCode;

/// How a national number is turned into an international one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhonePlan {
    /// The calling code without `+`, such as `55`.
    pub calling_code: &'static str,
    /// The prefix that is dialed before a national number and is not part of it, such as `0`.
    /// Empty when the country has none.
    pub trunk_prefix: &'static str,
}

/// Parses one pack's `phone.tsv`. A malformed line, a country the pack does not cover, or a
/// country listed twice is a defect of the committed file and panics, like the pack's other
/// tables.
pub(super) fn parse(
    file: &'static str,
    text: &'static str,
    covered: &[CountryCode],
) -> BTreeMap<CountryCode, PhonePlan> {
    let mut plans = BTreeMap::new();
    for line in text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let columns: Vec<&'static str> = line.splitn(3, '\t').collect();
        let [code, calling_code, trunk_prefix] = columns[..] else {
            panic!("{file}: malformed line {line:?}");
        };
        let trunk_prefix = if trunk_prefix == "-" {
            ""
        } else {
            trunk_prefix
        };
        let country = CountryCode::parse(code)
            .unwrap_or_else(|| panic!("{file}: unknown country code {code:?}"));
        assert!(
            covered.contains(&country),
            "{file}: {code} is not a country of this pack"
        );
        assert!(
            (1..=3).contains(&calling_code.len())
                && calling_code.bytes().all(|b| b.is_ascii_digit())
                && !calling_code.starts_with('0'),
            "{file}: invalid calling code for {code}"
        );
        assert!(
            trunk_prefix.bytes().all(|b| b.is_ascii_digit()),
            "{file}: invalid trunk prefix for {code}"
        );
        let plan = PhonePlan {
            calling_code,
            trunk_prefix,
        };
        assert!(
            plans.insert(country, plan).is_none(),
            "{file}: {code} is listed twice"
        );
    }
    plans
}
