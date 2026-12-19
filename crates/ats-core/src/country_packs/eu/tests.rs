//! AC 2 (checksum properties) and AC 4 (test vectors) for the five VAT checksums, the national
//! formats of all 27 member states, and the euro-area defaults of AC 6.

use proptest::prelude::*;

use super::*;
use crate::country_packs::test_support::{MAX_EXEMPTED_SHARE, check_every_mutation, vectors};

const VECTORS: &str = include_str!("test_vectors.tsv");

fn code(value: &str) -> CountryCode {
    CountryCode::parse(value).unwrap()
}

fn validate(country: &str, input: &str) -> Result<TaxId, TaxIdError> {
    EuPack.validate_tax_id(code(country), TaxIdKind::VAT, input)
}

fn normalized(country: &str, input: &str) -> String {
    validate(country, input).unwrap().normalized().to_owned()
}

/// The test's own implementations of the published algorithms, written independently of the
/// pack's code. Each takes the national part (without the prefix).
mod reference {
    fn digits(value: &str) -> Option<Vec<u32>> {
        value.chars().map(|c| c.to_digit(10)).collect()
    }

    /// Luhn with the doubling table.
    pub fn luhn_ok(value: &str) -> bool {
        const DOUBLED: [u32; 10] = [0, 2, 4, 6, 8, 1, 3, 5, 7, 9];
        let Some(d) = digits(value) else { return false };
        let sum: u32 = d
            .iter()
            .rev()
            .enumerate()
            .map(|(i, &x)| if i % 2 == 1 { DOUBLED[x as usize] } else { x })
            .sum();
        sum.is_multiple_of(10)
    }

    pub fn luhn_digit(value: &str) -> u32 {
        (0..10)
            .find(|d| luhn_ok(&format!("{value}{d}")))
            .expect("one digit completes it")
    }

    /// ISO 7064 MOD 11,10 as the standard describes it: the check digit of 8 digits.
    pub fn de_check_digit(first8: &[u32]) -> u32 {
        let mut p = 10;
        for &d in first8 {
            let mut s = (d + p) % 10;
            if s == 0 {
                s = 10;
            }
            p = (2 * s) % 11;
        }
        (11 - p) % 10
    }

    pub fn de_ok(national: &str) -> bool {
        match digits(national) {
            Some(d) if d.len() == 9 && d[0] != 0 => de_check_digit(&d[..8]) == d[8],
            _ => false,
        }
    }

    const FR_ALPHABET: &str = "0123456789ABCDEFGHJKLMNPQRSTUVWXYZ";

    pub fn fr_key_ok(key: &str, siren: u64) -> bool {
        let index: Vec<u64> = key
            .chars()
            .filter_map(|c| FR_ALPHABET.find(c).map(|i| i as u64))
            .collect();
        if index.len() != 2 {
            return false;
        }
        if index[0] < 10 && index[1] < 10 {
            return index[0] * 10 + index[1] == (12 + 3 * (siren % 97)) % 97;
        }
        let check = if index[0] < 10 {
            index[0] * 24 + index[1] - 10
        } else {
            index[0] * 34 + index[1] - 100
        };
        (siren + 1 + check / 11) % 11 == check % 11
    }

    pub fn fr_ok(national: &str) -> bool {
        if national.len() != 11 || !national.is_ascii() {
            return false;
        }
        let (key, siren) = national.split_at(2);
        let Ok(siren_value) = siren.parse::<u64>() else {
            return false;
        };
        siren.bytes().all(|b| b.is_ascii_digit())
            && (siren.starts_with("000") || luhn_ok(siren))
            && fr_key_ok(key, siren_value)
    }

    pub fn it_ok(national: &str) -> bool {
        national.len() == 11 && luhn_ok(national)
    }

    pub const DNI: &str = "TRWAGMYFPDXBNJZSQVHLCKE";

    pub fn dni_letter(number: u64) -> char {
        DNI.as_bytes()[(number % 23) as usize] as char
    }

    pub fn es_ok(national: &str) -> bool {
        let c: Vec<char> = national.chars().collect();
        if c.len() != 9 || !c[1..8].iter().all(char::is_ascii_digit) {
            return false;
        }
        let middle: u64 = c[1..8].iter().collect::<String>().parse().unwrap();
        let last = c[8];
        match c[0] {
            '0'..='9' => {
                let number: u64 = c[..8].iter().collect::<String>().parse().unwrap();
                last == dni_letter(number)
            }
            'X' => last == dni_letter(middle),
            'Y' => last == dni_letter(10_000_000 + middle),
            'Z' => last == dni_letter(20_000_000 + middle),
            'K' | 'L' | 'M' => last == dni_letter(middle),
            first if "ABCDEFGHJNPQRSUVW".contains(first) => {
                let check = luhn_digit(&c[1..8].iter().collect::<String>());
                last == char::from_digit(check, 10).unwrap()
                    || last == "JABCDEFGHI".as_bytes()[check as usize] as char
            }
            _ => false,
        }
    }

    /// The BSN eleven-test with positive weights: 9 down to 2, then 10 for the last digit
    /// (`-1 ≡ 10 (mod 11)`).
    pub fn bsn_ok(number: &[u32]) -> bool {
        let weights = [9, 8, 7, 6, 5, 4, 3, 2, 10];
        number.iter().zip(weights).map(|(d, w)| d * w).sum::<u32>() % 11 == 0
    }

    /// ISO 7064 MOD 97-10 over `NL`, the number, `B`, and the suffix, as one decimal integer.
    pub fn nl_mod97_value(national: &str) -> Option<u64> {
        let mut text = String::from("2321"); // N = 23, L = 21
        for c in national.chars() {
            match c {
                'B' => text.push_str("11"),
                d if d.is_ascii_digit() => text.push(d),
                _ => return None,
            }
        }
        text.parse::<u64>().ok().map(|n| n % 97)
    }

    pub fn nl_ok(national: &str) -> bool {
        let c: Vec<char> = national.chars().collect();
        if c.len() != 12 || c[9] != 'B' {
            return false;
        }
        let Some(number) = digits(&national[..9]) else {
            return false;
        };
        let Some(suffix) = digits(&national[10..]) else {
            return false;
        };
        if number.iter().all(|&d| d == 0) || suffix == [0, 0] {
            return false;
        }
        bsn_ok(&number) || nl_mod97_value(national) == Some(1)
    }

    /// Whether the reference accepts a whole VAT number (with its prefix).
    pub fn accepts(prefix: &str, value: &str) -> bool {
        let Some(national) = value.strip_prefix(prefix) else {
            return false;
        };
        match prefix {
            "DE" => de_ok(national),
            "FR" => fr_ok(national),
            "IT" => it_ok(national),
            "ES" => es_ok(national),
            "NL" => nl_ok(national),
            _ => unreachable!(),
        }
    }
}

fn text(digits: &[u32]) -> String {
    digits
        .iter()
        .map(|d| char::from_digit(*d, 10).unwrap())
        .collect()
}

fn valid_de() -> impl Strategy<Value = String> {
    (1u32..10, prop::array::uniform7(0u32..10)).prop_map(|(first, rest)| {
        let mut d = vec![first];
        d.extend(rest);
        d.push(reference::de_check_digit(&d));
        format!("DE{}", text(&d))
    })
}

fn valid_siren() -> impl Strategy<Value = String> {
    prop::array::uniform8(0u32..10).prop_map(|d| {
        let base = text(&d);
        let check = reference::luhn_digit(&base);
        format!("{base}{check}")
    })
}

fn valid_fr_numeric() -> impl Strategy<Value = String> {
    valid_siren().prop_map(|siren| {
        let key = (12 + 3 * (siren.parse::<u64>().unwrap() % 97)) % 97;
        format!("FR{key:02}{siren}")
    })
}

/// An alphanumeric key: every key that fits the SIREN, one chosen at random.
fn valid_fr_alphanumeric() -> impl Strategy<Value = String> {
    (valid_siren(), any::<prop::sample::Index>()).prop_map(|(siren, pick)| {
        let alphabet: Vec<char> = "0123456789ABCDEFGHJKLMNPQRSTUVWXYZ".chars().collect();
        let value = siren.parse::<u64>().unwrap();
        let keys: Vec<String> = alphabet
            .iter()
            .flat_map(|a| alphabet.iter().map(move |b| format!("{a}{b}")))
            .filter(|key| !key.chars().all(|c| c.is_ascii_digit()))
            .filter(|key| reference::fr_key_ok(key, value))
            .collect();
        format!("FR{}{siren}", keys[pick.index(keys.len())])
    })
}

fn valid_it() -> impl Strategy<Value = String> {
    prop::array::uniform10(0u32..10).prop_map(|d| {
        let base = text(&d);
        format!("IT{base}{}", reference::luhn_digit(&base))
    })
}

fn valid_es() -> impl Strategy<Value = String> {
    let dni = (0u64..100_000_000).prop_map(|n| format!("{n:08}{}", reference::dni_letter(n)));
    let nie = (0u64..3, 0u64..10_000_000).prop_map(|(x, n)| {
        let letter = ['X', 'Y', 'Z'][x as usize];
        format!(
            "{letter}{n:07}{}",
            reference::dni_letter(x * 10_000_000 + n)
        )
    });
    let klm = (prop::sample::select(vec!['K', 'L', 'M']), 0u64..10_000_000)
        .prop_map(|(first, n)| format!("{first}{n:07}{}", reference::dni_letter(n)));
    let cif = (
        prop::sample::select("ABCDEFGHJNPQRSUVW".chars().collect::<Vec<_>>()),
        0u64..10_000_000,
        any::<bool>(),
    )
        .prop_map(|(first, n, letter)| {
            let middle = format!("{n:07}");
            let check = reference::luhn_digit(&middle);
            let control = if letter {
                "JABCDEFGHI".as_bytes()[check as usize] as char
            } else {
                char::from_digit(check, 10).unwrap()
            };
            format!("{first}{middle}{control}")
        });
    prop_oneof![dni, nie, klm, cif].prop_map(|national| format!("ES{national}"))
}

fn valid_nl_bsn() -> impl Strategy<Value = String> {
    (prop::array::uniform8(0u32..10), 1u32..100).prop_filter_map(
        "the eleven-test has no check digit for 10",
        |(d, suffix)| {
            let weights = [9, 8, 7, 6, 5, 4, 3, 2];
            let last = d.iter().zip(weights).map(|(x, w)| x * w).sum::<u32>() % 11;
            let mut number = d.to_vec();
            number.push(last);
            (last < 10 && number.iter().any(|&x| x != 0))
                .then(|| format!("NL{}B{suffix:02}", text(&number)))
        },
    )
}

fn valid_nl_mod97() -> impl Strategy<Value = String> {
    prop::array::uniform9(0u32..10)
        .prop_filter("not all zero", |d| d.iter().any(|&x| x != 0))
        .prop_map(|d| {
            let number = text(&d);
            let remainder = reference::nl_mod97_value(&format!("{number}B00")).unwrap();
            format!("NL{number}B{:02}", 98 - remainder)
        })
}

fn valid_vat() -> impl Strategy<Value = String> {
    prop_oneof![
        valid_de(),
        valid_fr_numeric(),
        valid_fr_alphanumeric(),
        valid_it(),
        valid_es(),
        valid_nl_bsn(),
        valid_nl_mod97(),
    ]
}

fn country_of(value: &str) -> &'static str {
    match &value[..2] {
        "DE" => "DE",
        "FR" => "FR",
        "IT" => "IT",
        "ES" => "ES",
        "NL" => "NL",
        other => panic!("no checksum state {other}"),
    }
}

proptest! {
    #[test]
    fn every_generated_vat_number_passes(value in valid_vat()) {
        let country = country_of(&value);
        let vat = validate(country, &value);
        prop_assert!(vat.is_ok(), "{}: {:?}", value, vat);
        let vat = vat.unwrap();
        prop_assert_eq!(vat.normalized(), value.as_str());
        // Normalizing is idempotent, the prefix is optional, and the formatted value
        // re-validates to the same normalized value.
        prop_assert_eq!(normalized(country, vat.normalized()), value.as_str());
        prop_assert_eq!(normalized(country, &value[2..]), value.as_str());
        prop_assert_eq!(normalized(country, vat.formatted()), value.as_str());
        prop_assert_eq!(
            normalized(country, &value.to_lowercase()),
            value.as_str()
        );
    }

    /// Differential: on random values of each format, the pack and the reference agree.
    #[test]
    fn the_checksums_agree_with_the_reference(
        de in "DE[0-9]{9}",
        fr in "FR[0-9A-Z]{2}[0-9]{9}",
        it in "IT[0-9]{11}",
        es in "ES[0-9A-Z][0-9]{7}[0-9A-Z]",
        nl in "NL[0-9]{9}B[0-9]{2}",
    ) {
        for value in [de, fr, it, es, nl] {
            let country = country_of(&value);
            prop_assert_eq!(
                validate(country, &value).is_ok(),
                reference::accepts(country, &value),
                "{}", value
            );
        }
    }
}

/// AC 2 for one checksum kind of one member state.
fn check_kind(kind: &str, country: &'static str, valid: impl Strategy<Value = String>) {
    check_every_mutation(
        kind,
        MAX_EXEMPTED_SHARE,
        valid,
        |v| validate(country, v),
        |v| reference::accepts(country, v),
    );
}

/// AC 2: every single-character change and adjacent swap of a generated VAT number fails, except
/// the few the reference also accepts, which stay under 5 % of each kind's mutations.
#[test]
fn a_mutated_de_vat_number_fails() {
    check_kind("DE", "DE", valid_de());
}

#[test]
fn a_mutated_fr_numeric_vat_number_fails() {
    check_kind("FR (numeric key)", "FR", valid_fr_numeric());
}

#[test]
fn a_mutated_fr_alphanumeric_vat_number_fails() {
    check_kind("FR (alphanumeric key)", "FR", valid_fr_alphanumeric());
}

#[test]
fn a_mutated_it_vat_number_fails() {
    check_kind("IT", "IT", valid_it());
}

#[test]
fn a_mutated_es_vat_number_fails() {
    check_kind("ES", "ES", valid_es());
}

#[test]
fn a_mutated_nl_eleven_test_vat_number_fails() {
    check_kind("NL (eleven-test)", "NL", valid_nl_bsn());
}

#[test]
fn a_mutated_nl_mod_97_vat_number_fails() {
    check_kind("NL (MOD 97-10)", "NL", valid_nl_mod97());
}

/// Both values of a pinned collision pass the validator and the reference.
fn both_valid(country: &'static str, pair: [&str; 2]) {
    for value in pair {
        assert!(validate(country, value).is_ok(), "{value}");
        assert!(reference::accepts(country, value), "{value}");
    }
}

/// Limit of ISO 7064 MOD 11,10 (DE): one check digit modulo 10 cannot detect every adjacent swap.
#[test]
fn de_collision_from_a_swap_mod_11_10_misses() {
    both_valid("DE", ["DE764961710", "DE764961701"]);
}

/// Limit of the 2020 OR rule (NL): a mutation can turn a number that passes MOD 97-10 only into
/// one that passes the eleven-test only, so the rule accepts both.
#[test]
fn nl_mod_97_collision_into_an_eleven_test_number() {
    fn eleven_test(national: &str) -> bool {
        let digits: Vec<u32> = national[..9]
            .chars()
            .map(|c| c.to_digit(10).unwrap())
            .collect();
        reference::bsn_ok(&digits)
    }
    let (original, mutation) = ("926756583B54", "626756583B54");
    assert!(!eleven_test(original));
    assert_eq!(reference::nl_mod97_value(original), Some(1));
    assert!(eleven_test(mutation));
    assert_ne!(reference::nl_mod97_value(mutation), Some(1));
    both_valid("NL", ["NL926756583B54", "NL626756583B54"]);
    // The same happens with an adjacent swap.
    both_valid("NL", ["NL060721576B09", "NL006721576B09"]);
}

/// Limit of the Dutch eleven-test: it covers the 9 digits only, so a number that passes it stays
/// valid whatever its 2-digit suffix.
#[test]
fn nl_collision_in_the_suffix_outside_the_eleven_test() {
    both_valid("NL", ["NL004495445B01", "NL004495445B02"]);
}

/// The 2020 rule: a btw-id issued to a sole proprietor need not pass the eleven-test; it is valid
/// when MOD 97-10 over `NL` and the whole number gives 1 (python-stdnum 2.1, `nl/btw.py`).
#[test]
fn nl_sole_proprietor_number_passes_mod_97_only() {
    let digits: Vec<u32> = "002455799"
        .chars()
        .map(|c| c.to_digit(10).unwrap())
        .collect();
    assert!(!reference::bsn_ok(&digits));
    assert_eq!(reference::nl_mod97_value("002455799B11"), Some(1));
    let vat = validate("NL", "NL 0024.55.799.B.11").unwrap();
    assert_eq!(vat.normalized(), "NL002455799B11");
    assert!(reference::accepts("NL", vat.normalized()));
}

/// Limit of the Spanish CIF: its control covers the 7 middle digits, not the first letter.
#[test]
fn es_collision_in_the_cif_letter_outside_the_control() {
    both_valid("ES", ["ESB58378431", "ESA58378431"]);
}

/// Limit of the French alphanumeric key: it is checked modulo 11, so about one key in 11 fits a
/// given SIREN.
#[test]
fn fr_collision_between_alphanumeric_keys() {
    both_valid("FR", ["FR0H303265045", "FR1H303265045"]);
}

/// Limit of the French keys: a numeric key and an alphanumeric key are checked by different
/// formulas, so changing one character of a numeric key can give an alphanumeric key that fits
/// the same SIREN.
#[test]
fn fr_collision_between_a_numeric_and_an_alphanumeric_key() {
    both_valid("FR", ["FR65105488035", "FRR5105488035"]);
}

/// Limit of the French alphanumeric key: being checked modulo 11, it can also miss a swap of its
/// two characters.
#[test]
fn fr_collision_from_swapping_the_alphanumeric_key() {
    both_valid("FR", ["FRMA145339057", "FRAM145339057"]);
    both_valid("FR", ["FR1Y038667010", "FRY1038667010"]);
}

/// Limit of the Spanish personal numbers: an NIE's first letter stands for a digit (`X` 0, `Y` 1,
/// `Z` 2), so a DNI with a leading `0`, `1` or `2` and the NIE with the matching letter take their
/// control letter from the same digits, and a `K`, `L` or `M` number does the same as a DNI with
/// a leading `0`. Changing that first character keeps the letter right. A CIF whose control letter is the same letter
/// collides with them too.
#[test]
fn es_collision_between_the_forms_of_a_personal_number() {
    both_valid("ES", ["ES02876471E", "ESX2876471E"]);
    both_valid("ES", ["ESK2876471E", "ESM2876471E"]);
    both_valid("ES", ["ESQ3704015A", "ESX3704015A"]);
}

/// Limit of the Spanish CIF: its control may be written as a digit or as a letter, and the
/// reference accepts either form whatever the first letter.
#[test]
fn es_collision_between_the_digit_and_letter_forms_of_a_cif_control() {
    both_valid("ES", ["ESV6459816B", "ESV64598162"]);
}

/// The Luhn limit in a Spanish CIF: its control misses a swap of adjacent `0` and `9`.
#[test]
fn es_collision_from_swapping_0_and_9_in_a_cif() {
    both_valid("ES", ["ESV12093928", "ESV12903928"]);
}

/// Limit of the Luhn check (IT, and the SIREN in FR): it misses a swap of adjacent `0` and `9`.
#[test]
fn it_collision_from_swapping_0_and_9() {
    both_valid("IT", ["IT00193180932", "IT00193189032"]);
}

/// The reference is checked on its own against the published vectors, so a wrong reference
/// cannot make the AC 2 exemptions vacuous.
#[test]
fn the_reference_agrees_with_the_published_vectors() {
    for row in vectors(VECTORS) {
        let country = country_of(row.value);
        assert_eq!(
            reference::accepts(country, row.value),
            row.columns[0] == "valid",
            "{}",
            row.value
        );
    }
}

#[test]
fn published_vectors_pass() {
    let rows = vectors(VECTORS);
    assert!(rows.len() >= 200, "{}", rows.len());
    let mut seen = std::collections::BTreeSet::new();
    for row in rows {
        let country = country_of(row.value);
        seen.insert(country);
        let result = validate(country, row.value);
        match row.columns[0] {
            "valid" => assert!(result.is_ok(), "{}: {result:?}", row.value),
            "invalid_checksum" => assert_eq!(
                result.unwrap_err(),
                TaxIdError::InvalidChecksum,
                "{}",
                row.value
            ),
            other => panic!("unknown expectation {other}"),
        }
    }
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        ["DE", "ES", "FR", "IT", "NL"]
    );
}

/// One well-formed number per member state, with and without its prefix.
#[test]
fn every_member_state_has_its_national_format() {
    let examples = [
        ("AT", "ATU12345678"),
        ("BE", "BE0123456789"),
        ("BG", "BG123456789"),
        ("CY", "CY12345678X"),
        ("CZ", "CZ12345678"),
        ("DE", "DE136695976"),
        ("DK", "DK12345678"),
        ("EE", "EE123456789"),
        ("ES", "ESB58378431"),
        ("FI", "FI12345678"),
        ("FR", "FR40303265045"),
        ("GR", "EL123456789"),
        ("HR", "HR12345678901"),
        ("HU", "HU12345678"),
        ("IE", "IE1234567WA"),
        ("IT", "IT00743110157"),
        ("LT", "LT123456789012"),
        ("LU", "LU12345678"),
        ("LV", "LV12345678901"),
        ("MT", "MT12345678"),
        ("NL", "NL004495445B01"),
        ("PL", "PL1234567890"),
        ("PT", "PT123456789"),
        ("RO", "RO1234567890"),
        ("SE", "SE123456789001"),
        ("SI", "SI12345678"),
        ("SK", "SK1234567890"),
    ];
    assert_eq!(examples.len(), 27);
    for (country, value) in examples {
        let vat = validate(country, value).unwrap_or_else(|e| panic!("{value}: {e:?}"));
        assert_eq!(vat.normalized(), value);
        assert_eq!(vat.to_string(), value);
        assert_eq!(validate(country, &value[2..]).unwrap(), vat, "{value}");
        // One character too many is never another state's valid form of the same number.
        assert_eq!(
            validate(country, &format!("{value}X")).unwrap_err(),
            TaxIdError::InvalidFormat,
            "{value}"
        );
    }
}

/// A French key can be the letters `FR` themselves: `FR020204095` is a whole national number
/// (key `FR`, SIREN `020204095`), not the prefix and a short rest. Both spellings are accepted
/// and normalize to the prefixed form.
#[test]
fn fr_key_equal_to_the_prefix_is_kept_without_the_prefix() {
    assert!(reference::fr_ok("FR020204095"));
    for input in ["FR020204095", "FRFR020204095", "fr 020 204 095"] {
        let vat = validate("FR", input).unwrap_or_else(|e| panic!("{input}: {e:?}"));
        assert_eq!(vat.normalized(), "FRFR020204095", "{input}");
    }
    // The rest after a stripped prefix is still checked: a wrong key stays a checksum error.
    assert_eq!(
        validate("FR", "FRFS020204095").unwrap_err(),
        TaxIdError::InvalidChecksum
    );
}

/// No member state's national format can be mistaken for its own prefix and a national number:
/// a prefixed value never fits a national pattern, so keeping an unprefixed value whole is never
/// ambiguous.
#[test]
fn no_prefixed_value_fits_a_national_format() {
    for state in STATES.iter() {
        let formats = national_formats(state.country);
        for national in formats {
            let prefixed = format!("{}{national}", state.vat_prefix);
            for pattern in formats {
                assert!(
                    !patterns_overlap(pattern, &prefixed),
                    "{}: {prefixed} fits {pattern}",
                    state.vat_prefix
                );
            }
        }
    }
}

/// Whether some value fits both `pattern` and `shape`, where `shape` is a prefix followed by a
/// pattern (its prefix letters stand for themselves).
fn patterns_overlap(pattern: &str, shape: &str) -> bool {
    fn class(c: u8) -> Vec<u8> {
        match c {
            b'#' => (b'0'..=b'9').collect(),
            b'@' => (b'A'..=b'Z').collect(),
            b'*' => (b'0'..=b'9').chain(b'A'..=b'Z').collect(),
            b'?' => (b'A'..=b'Z').chain(*b"+*").collect(),
            literal => vec![literal],
        }
    }
    pattern.len() == shape.len()
        && pattern
            .bytes()
            .zip(shape.bytes())
            .all(|(p, s)| class(p).iter().any(|c| class(s).contains(c)))
}

#[test]
fn greece_uses_el_not_its_iso_code() {
    assert!(validate("GR", "EL 123 456 789").is_ok());
    assert_eq!(
        validate("GR", "GR123456789").unwrap_err(),
        TaxIdError::InvalidFormat
    );
}

#[test]
fn another_states_prefix_is_a_format_error() {
    assert_eq!(
        validate("FR", "NL004495445B01").unwrap_err(),
        TaxIdError::InvalidFormat
    );
}

#[test]
fn vat_numbers_outside_the_eu_are_unsupported() {
    assert!(EuPack.tax_id_kinds(code("GB")).is_empty());
    assert_eq!(
        EuPack
            .validate_tax_id(code("GB"), TaxIdKind::VAT, "GB123456789")
            .unwrap_err(),
        TaxIdError::UnsupportedKind
    );
}

/// AC 6 for the EU: the 27 states, `EUR` exactly in the euro area (including `BG`), and the
/// national currency elsewhere.
#[test]
fn euro_area_members_default_to_eur_and_the_others_to_their_currency() {
    assert_eq!(STATES.len(), 27);
    let national = [
        ("CZ", "CZK"),
        ("DK", "DKK"),
        ("HU", "HUF"),
        ("PL", "PLN"),
        ("RO", "RON"),
        ("SE", "SEK"),
    ];
    for state in STATES.iter() {
        let defaults = EuPack.defaults(state.country);
        assert_eq!(
            defaults.distance_unit,
            crate::country_packs::DistanceUnit::Km
        );
        let expected = national
            .iter()
            .find(|(c, _)| *c == state.country.as_str())
            .map_or("EUR", |(_, currency)| currency);
        assert_eq!(state.euro, expected == "EUR", "{}", state.country);
        assert_eq!(defaults.currency_code, expected, "{}", state.country);
    }
    assert_eq!(EuPack.defaults(code("BG")).currency_code, "EUR");
}
