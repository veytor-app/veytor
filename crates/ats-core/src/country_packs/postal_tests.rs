use super::{CountryCode, CountryPackRegistry, MAX_POSTAL_CODE_CHARS};
use proptest::prelude::*;

fn normalize(country: &str, input: &str) -> Option<String> {
    CountryPackRegistry::normalize_postal_code(CountryCode::parse(country).unwrap(), input)
}

#[test]
fn a_us_zip_keeps_its_first_five_digits() {
    for input in ["94103", " 94103 ", "94103-1234", "941031234"] {
        assert_eq!(normalize("US", input).as_deref(), Some("94103"), "{input}");
    }
    for input in ["", "9410", "94103-12", "94103-12345", "9410A", "94103 1234"] {
        assert_eq!(normalize("US", input), None, "{input}");
    }
}

#[test]
fn a_brazilian_cep_keeps_eight_digits() {
    for input in ["01310-100", "01310100", " 01310-100 "] {
        assert_eq!(
            normalize("BR", input).as_deref(),
            Some("01310-100"),
            "{input}"
        );
    }
    for input in ["", "0131010", "013101000", "013-10100", "01310-10A"] {
        assert_eq!(normalize("BR", input), None, "{input}");
    }
}

#[test]
fn other_countries_uppercase_trim_and_collapse_spaces() {
    assert_eq!(
        normalize("GB", "  sw1a   1aa ").as_deref(),
        Some("SW1A 1AA")
    );
    assert_eq!(normalize("DE", "10115").as_deref(), Some("10115"));
    assert_eq!(normalize("JP", "100-0001").as_deref(), Some("100-0001"));
    for input in [
        "",
        "   ",
        "- -",
        "10115;",
        "a@b.example",
        "12345678901234567",
    ] {
        assert_eq!(normalize("DE", input), None, "{input}");
    }
}

proptest! {
    #[test]
    fn a_stored_code_is_bounded_and_normalizes_to_itself(
        input in "\\PC{0,30}",
        country in prop::sample::select(vec!["US", "BR", "DE", "GB", "JP"]),
    ) {
        if let Some(code) = normalize(country, &input) {
            prop_assert!(code.len() <= MAX_POSTAL_CODE_CHARS);
            prop_assert_eq!(normalize(country, &code), Some(code));
        }
    }
}
