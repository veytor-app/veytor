//! AC 2 (checksum properties), AC 4 (test vectors), AC 5 (all-identical values), and AC 7 (a CPF
//! is never shown) for CPF and CNPJ.

use proptest::prelude::*;

use super::*;
use crate::country_packs::test_support::{
    MAX_EXEMPTED_SHARE, MAX_EXEMPTED_SHARE_CNPJ, Mutation, check_every_mutation, vectors,
};

const VECTORS: &str = include_str!("test_vectors.tsv");

fn br() -> CountryCode {
    CountryCode::parse("BR").unwrap()
}

fn validate(kind: TaxIdKind, input: &str) -> Result<TaxId, TaxIdError> {
    BrPack.validate_tax_id(br(), kind, input)
}

fn normalized(kind: TaxIdKind, input: &str) -> String {
    validate(kind, input).unwrap().normalized().to_owned()
}

/// The test's own implementation of the published check digit, written in the form of the
/// Receita Federal description (`(11 - sum mod 11)`, where 10 and 11 become 0), independent of
/// the pack's code.
mod reference {
    fn digit(values: &[u32], first_weight: u32, wrap: bool) -> u32 {
        let mut weight = first_weight;
        let mut sum = 0;
        for value in values {
            sum += value * weight;
            weight -= 1;
            if wrap && weight == 1 {
                weight = 9;
            }
        }
        let d = 11 - sum % 11;
        if d >= 10 { 0 } else { d }
    }

    /// A CPF of 11 characters whose check digits match.
    pub fn cpf_is_valid(value: &str) -> bool {
        let Some(v) = values(value, 11, false) else {
            return false;
        };
        digit(&v[..9], 10, false) == v[9] && digit(&v[..10], 11, false) == v[10]
    }

    pub fn cpf_check_digits(base: &[u32]) -> [u32; 2] {
        let first = digit(base, 10, false);
        let mut all = base.to_vec();
        all.push(first);
        [first, digit(&all, 11, false)]
    }

    /// A CNPJ of 14 characters whose check digits match.
    pub fn cnpj_is_valid(value: &str) -> bool {
        let Some(v) = values(value, 14, true) else {
            return false;
        };
        digit(&v[..12], 5, true) == v[12] && digit(&v[..13], 6, true) == v[13]
    }

    pub fn cnpj_check_digits(base: &[u32]) -> [u32; 2] {
        let first = digit(base, 5, true);
        let mut all = base.to_vec();
        all.push(first);
        [first, digit(&all, 6, true)]
    }

    /// Character values (ASCII code minus 48); letters only where `letters` allows them, and
    /// never in the two check digit positions.
    fn values(value: &str, len: usize, letters: bool) -> Option<Vec<u32>> {
        let bytes = value.as_bytes();
        if bytes.len() != len {
            return None;
        }
        bytes
            .iter()
            .enumerate()
            .map(|(i, &b)| {
                let allowed =
                    b.is_ascii_digit() || (letters && i < len - 2 && b.is_ascii_uppercase());
                allowed.then(|| u32::from(b) - 48)
            })
            .collect()
    }
}

fn to_text(values: &[u32]) -> String {
    values
        .iter()
        .map(|&v| char::from_u32(v + 48).expect("ASCII"))
        .collect()
}

fn all_identical(value: &str) -> bool {
    value.bytes().all(|b| b == value.as_bytes()[0])
}

/// A valid CPF, built from 9 random digits and the reference check digits.
fn valid_cpf() -> impl Strategy<Value = String> {
    prop::array::uniform9(0u32..10)
        .prop_map(|base| {
            let mut all = base.to_vec();
            all.extend(reference::cpf_check_digits(&base));
            to_text(&all)
        })
        .prop_filter("all-identical CPFs are never assigned", |v| {
            !all_identical(v)
        })
}

/// A valid numeric CNPJ.
fn valid_numeric_cnpj() -> impl Strategy<Value = String> {
    prop::array::uniform12(0u32..10)
        .prop_map(cnpj_from_base)
        .prop_filter("all-identical CNPJs are never assigned", |v| {
            !all_identical(v)
        })
}

/// A valid alphanumeric CNPJ: 12 characters from `0-9A-Z`, at least one a letter.
fn valid_alphanumeric_cnpj() -> impl Strategy<Value = String> {
    let character = prop_oneof![0u32..10, 17u32..43];
    (prop::array::uniform12(character), 0usize..12, 17u32..43).prop_map(|(mut base, at, letter)| {
        base[at] = letter;
        cnpj_from_base(base)
    })
}

fn cnpj_from_base(base: [u32; 12]) -> String {
    let mut all = base.to_vec();
    all.extend(reference::cnpj_check_digits(&base));
    to_text(&all)
}

fn check_valid(kind: TaxIdKind, value: &str) -> Result<(), TestCaseError> {
    let tax_id = validate(kind, value);
    prop_assert!(tax_id.is_ok(), "{value}: {tax_id:?}");
    let tax_id = tax_id.unwrap();
    prop_assert_eq!(tax_id.normalized(), value);
    // Normalizing is idempotent: the normalized value validates to itself.
    prop_assert_eq!(normalized(kind, tax_id.normalized()), value);
    // The formatted value validates to the same normalized value.
    prop_assert_eq!(normalized(kind, tax_id.formatted()), value);
    // Lowercase input is the same value.
    prop_assert_eq!(normalized(kind, &value.to_lowercase()), value);
    Ok(())
}

proptest! {
    #[test]
    fn every_generated_cpf_passes(cpf in valid_cpf()) {
        check_valid(TaxIdKind::CPF, &cpf)?;
        prop_assert_eq!(
            validate(TaxIdKind::CPF, &cpf).unwrap().formatted().to_owned(),
            format!("{}.{}.{}-{}", &cpf[..3], &cpf[3..6], &cpf[6..9], &cpf[9..])
        );
    }

    #[test]
    fn every_generated_numeric_cnpj_passes(cnpj in valid_numeric_cnpj()) {
        check_valid(TaxIdKind::CNPJ, &cnpj)?;
        prop_assert_eq!(
            validate(TaxIdKind::CNPJ, &cnpj).unwrap().formatted().to_owned(),
            format!("{}.{}.{}/{}-{}", &cnpj[..2], &cnpj[2..5], &cnpj[5..8], &cnpj[8..12], &cnpj[12..])
        );
    }

    #[test]
    fn every_generated_alphanumeric_cnpj_passes(cnpj in valid_alphanumeric_cnpj()) {
        check_valid(TaxIdKind::CNPJ, &cnpj)?;
    }

    /// Differential: on any 11 digits, the pack and the reference agree.
    #[test]
    fn cpf_agrees_with_the_reference(digits in "[0-9]{11}") {
        let expected = reference::cpf_is_valid(&digits) && !all_identical(&digits);
        prop_assert_eq!(validate(TaxIdKind::CPF, &digits).is_ok(), expected);
    }

    /// Differential: on any 12 characters plus 2 digits, the pack and the reference agree.
    #[test]
    fn cnpj_agrees_with_the_reference(value in "[0-9A-Z]{12}[0-9]{2}") {
        let expected = reference::cnpj_is_valid(&value) && !all_identical(&value);
        prop_assert_eq!(validate(TaxIdKind::CNPJ, &value).is_ok(), expected);
    }

    /// AC 7: a CPF's digits never appear in `Debug` or `Display`.
    #[test]
    fn a_cpf_is_never_shown(cpf in valid_cpf()) {
        let cpf = validate(TaxIdKind::CPF, &cpf).unwrap();
        for shown in [format!("{cpf:?}"), format!("{cpf}"), format!("{cpf:#?}")] {
            prop_assert!(!shown.chars().any(|c| c.is_ascii_digit()), "{}", shown);
        }
    }
}

/// AC 2: every single-character change and adjacent swap of a generated CPF fails, except the
/// few the reference also accepts, which stay under 5 % of all mutations (7 % for the CNPJ).
#[test]
fn a_mutated_cpf_fails() {
    check_every_mutation(
        "CPF",
        MAX_EXEMPTED_SHARE,
        valid_cpf(),
        |v| validate(TaxIdKind::CPF, v),
        reference::cpf_is_valid,
    );
}

#[test]
fn a_mutated_numeric_cnpj_fails() {
    check_every_mutation(
        "CNPJ (numeric)",
        MAX_EXEMPTED_SHARE_CNPJ,
        valid_numeric_cnpj(),
        |v| validate(TaxIdKind::CNPJ, v),
        reference::cnpj_is_valid,
    );
}

#[test]
fn a_mutated_alphanumeric_cnpj_fails() {
    check_every_mutation(
        "CNPJ (alphanumeric)",
        MAX_EXEMPTED_SHARE_CNPJ,
        valid_alphanumeric_cnpj(),
        |v| validate(TaxIdKind::CNPJ, v),
        reference::cnpj_is_valid,
    );
}

/// Limit of the CPF check digits: remainders 0 and 1 both give the check digit 0, and the first
/// digit's weight in the second check is 11 (≡ 0 mod 11). So changing the first digit by one,
/// when that moves the first remainder between 0 and 1, changes neither check digit.
#[test]
fn cpf_collision_from_folded_remainders() {
    let mutated = Mutation::Replace { at: 0, with: b'8' }.apply("70499962206");
    assert_eq!(mutated.as_deref(), Some("80499962206"));
    for cpf in ["704.999.622-06", "804.999.622-06"] {
        assert!(validate(TaxIdKind::CPF, cpf).is_ok(), "{cpf}");
        assert!(reference::cpf_is_valid(&normalized(TaxIdKind::CPF, cpf)));
    }
}

/// Limit of the alphanumeric CNPJ: a character counts as its ASCII code minus 48, so `L` and `A`
/// are 11 apart and weigh the same modulo 11 in both check digits.
#[test]
fn alphanumeric_cnpj_collision_from_letters_eleven_apart() {
    let mutated = Mutation::Replace { at: 2, with: b'L' }.apply("12ABC34501DE35");
    assert_eq!(mutated.as_deref(), Some("12LBC34501DE35"));
    for cnpj in ["12.ABC.345/01DE-35", "12.LBC.345/01DE-35"] {
        assert!(validate(TaxIdKind::CNPJ, cnpj).is_ok(), "{cnpj}");
        assert!(reference::cnpj_is_valid(&normalized(TaxIdKind::CNPJ, cnpj)));
    }
}

/// Limit of the CNPJ, numeric or not: a digit and a letter whose values (ASCII code minus 48)
/// are equal modulo 11 weigh the same in both check digits, so a CNPJ stays valid when one
/// replaces the other. `1` is 1 and `G` is 23.
#[test]
fn cnpj_collision_from_a_digit_and_its_letter_twin() {
    let mutated = Mutation::Replace { at: 0, with: b'G' }.apply("12ABC34501DE35");
    assert_eq!(mutated.as_deref(), Some("G2ABC34501DE35"));
    for cnpj in ["12.ABC.345/01DE-35", "G2.ABC.345/01DE-35"] {
        assert!(validate(TaxIdKind::CNPJ, cnpj).is_ok(), "{cnpj}");
        assert!(reference::cnpj_is_valid(&normalized(TaxIdKind::CNPJ, cnpj)));
    }
}

/// Both values of a pinned collision, in their plain form, pass the validator and the reference.
fn both_valid(kind: TaxIdKind, pair: [&str; 2]) {
    let reference_accepts = if kind == TaxIdKind::CPF {
        reference::cpf_is_valid
    } else {
        reference::cnpj_is_valid
    };
    for value in pair {
        assert!(validate(kind, value).is_ok(), "{value}");
        assert!(reference_accepts(value), "{value}");
    }
}

/// The folded remainders of the CPF also hide some adjacent swaps: the swap moves each check
/// sum between remainders 0 and 1, which both give the check digit 0.
#[test]
fn cpf_collision_from_a_swap_with_folded_remainders() {
    both_valid(TaxIdKind::CPF, ["65805888700", "56805888700"]);
}

/// The CNPJ check digits fold remainders 0 and 1 the same way as the CPF, so a change of one
/// character for another (a digit or, in an alphanumeric CNPJ, a letter) can leave both check
/// digits unchanged.
#[test]
fn cnpj_collision_from_folded_remainders() {
    both_valid(TaxIdKind::CNPJ, ["56067578107500", "36067578107500"]);
}

/// The same folded remainders hide some adjacent swaps of digits in a CNPJ.
#[test]
fn cnpj_collision_from_a_swap_with_folded_remainders() {
    both_valid(TaxIdKind::CNPJ, ["65830558700800", "56830558700800"]);
}

/// Two characters whose values (ASCII code minus 48) are equal modulo 11 weigh the same in each
/// position, so swapping them leaves both check digits unchanged: `L` (28) and `A` (17), or `U`
/// (37) and `4`.
#[test]
fn cnpj_collision_from_swapping_characters_eleven_apart() {
    both_valid(TaxIdKind::CNPJ, ["DNLA0E655DBB82", "DNAL0E655DBB82"]);
    both_valid(TaxIdKind::CNPJ, ["6P0VU4KG8KS258", "6P0V4UKG8KS258"]);
}

/// The reference is checked on its own against the published vectors, so a wrong reference
/// cannot make the AC 2 exemptions vacuous.
#[test]
fn the_reference_agrees_with_the_published_vectors() {
    for row in vectors(VECTORS) {
        let plain: String = row
            .value
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        let accepted = match row.columns[0] {
            "cpf" => reference::cpf_is_valid(&plain),
            "cnpj" => reference::cnpj_is_valid(&plain),
            other => panic!("unknown kind {other}"),
        };
        assert_eq!(accepted, row.columns[1] == "valid", "{}", row.value);
    }
}

#[test]
fn published_vectors_pass() {
    let rows = vectors(VECTORS);
    assert!(rows.len() >= 28, "{}", rows.len());
    for row in rows {
        let kind = match row.columns[0] {
            "cpf" => TaxIdKind::CPF,
            "cnpj" => TaxIdKind::CNPJ,
            other => panic!("unknown kind {other}"),
        };
        let result = validate(kind, row.value);
        match row.columns[1] {
            "valid" => assert!(result.is_ok(), "{}: {result:?}", row.value),
            "invalid_checksum" => {
                assert_eq!(
                    result.unwrap_err(),
                    TaxIdError::InvalidChecksum,
                    "{}",
                    row.value
                )
            }
            other => panic!("unknown expectation {other}"),
        }
    }
}

/// AC 5: all-identical values are rejected, including those whose check digits match.
#[test]
fn all_identical_values_are_rejected() {
    for d in '0'..='9' {
        let cpf: String = std::iter::repeat_n(d, 11).collect();
        let cnpj: String = std::iter::repeat_n(d, 14).collect();
        assert!(validate(TaxIdKind::CPF, &cpf).is_err(), "{cpf}");
        assert!(validate(TaxIdKind::CNPJ, &cnpj).is_err(), "{cnpj}");
    }
    // These pass the check digit, so only the identical-digits rule rejects them.
    for cpf in ["00000000000", "11111111111", "99999999999"] {
        assert_eq!(
            validate(TaxIdKind::CPF, cpf).unwrap_err(),
            TaxIdError::InvalidValue,
            "{cpf}"
        );
    }
    assert_eq!(
        validate(TaxIdKind::CNPJ, "00000000000000").unwrap_err(),
        TaxIdError::InvalidValue
    );
}

#[test]
fn malformed_values_are_invalid_format() {
    for cpf in [
        "",
        "3905334470",
        "390533447055",
        "39053344A05",
        "390533447_05",
    ] {
        assert_eq!(
            validate(TaxIdKind::CPF, cpf).unwrap_err(),
            TaxIdError::InvalidFormat,
            "{cpf}"
        );
    }
    // Check digits are numeric even in the alphanumeric form.
    for cnpj in [
        "12ABC34501DE3A",
        "12ABC34501DE3",
        "12ABC34501DE355",
        "12ABC34501D_35",
    ] {
        assert_eq!(
            validate(TaxIdKind::CNPJ, cnpj).unwrap_err(),
            TaxIdError::InvalidFormat,
            "{cnpj}"
        );
    }
}

#[test]
fn a_cnpj_is_shown_in_its_national_form() {
    let cnpj = validate(TaxIdKind::CNPJ, "12abc34501de35").unwrap();
    assert_eq!(cnpj.normalized(), "12ABC34501DE35");
    assert_eq!(cnpj.to_string(), "12.ABC.345/01DE-35");
    assert_eq!(cnpj.kind().subject(), TaxIdSubject::Organization);
}

#[test]
fn only_a_mobile_without_its_ninth_digit_gets_it() {
    let canonical = |number| super::BrPack.canonical_mobile(number);
    assert_eq!(
        canonical("+553491234567").as_deref(),
        Some("+5534991234567")
    );
    for unchanged in [
        "+5534991234567",
        "+553432123456",
        "+553451234567",
        "+15553491234",
    ] {
        assert_eq!(canonical(unchanged), None, "{unchanged}");
    }
}
