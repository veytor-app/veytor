//! VAT check digits of the five member states that this pack verifies. Each function receives
//! the national part, already matched against the state's format.
//!
//! The algorithms follow the national definitions as python-stdnum 2.1 implements them
//! (`stdnum/{de/vat,fr/tva,it/iva,es/nif,nl/btw}.py`), which the committed test vectors check.

use crate::country_packs::TaxIdError;

/// Verifies the check digits of `national` for `country`; states without a checksum pass.
pub(super) fn verify(country: &str, national: &str) -> Result<(), TaxIdError> {
    let valid = match country {
        "DE" => germany(national)?,
        "FR" => france(national)?,
        "IT" => luhn_is_valid(national),
        "ES" => spain(national)?,
        "NL" => netherlands(national)?,
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        Err(TaxIdError::InvalidChecksum)
    }
}

fn digit(b: u8) -> u32 {
    u32::from(b - b'0')
}

fn digits_value(digits: &str) -> u64 {
    digits.bytes().fold(0, |n, b| n * 10 + u64::from(digit(b)))
}

/// Germany (USt-IdNr.): 9 digits, not starting with `0`; ISO 7064 MOD 11,10 over all 9.
fn germany(national: &str) -> Result<bool, TaxIdError> {
    if national.starts_with('0') {
        return Err(TaxIdError::InvalidFormat);
    }
    Ok(mod_11_10(national) == 1)
}

/// The ISO 7064 MOD 11,10 running value; a number with its check digit gives 1.
pub(super) fn mod_11_10(digits: &str) -> u32 {
    digits.bytes().fold(5, |check, b| {
        let doubled = (if check == 0 { 10 } else { check } * 2) % 11;
        (doubled + digit(b)) % 10
    })
}

/// The alphabet of the French key: digits and letters without `I` and `O`.
const FRENCH_KEY_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKLMNPQRSTUVWXYZ";

/// France (numéro de TVA): a 2-character key and the 9-digit SIREN. The SIREN carries a Luhn
/// check digit, except for Monaco (`000…`). A numeric key is `(SIREN × 100 + 12) mod 97`; an
/// alphanumeric key (issued to some entities) uses the older modulo-11 scheme.
fn france(national: &str) -> Result<bool, TaxIdError> {
    let (key, siren) = national.split_at(2);
    let key: Vec<u64> = key
        .bytes()
        .map(|b| FRENCH_KEY_ALPHABET.iter().position(|&a| a == b))
        .collect::<Option<Vec<usize>>>()
        .ok_or(TaxIdError::InvalidFormat)?
        .into_iter()
        .map(|i| i as u64)
        .collect();
    if !siren.starts_with("000") && !luhn_is_valid(siren) {
        return Ok(false);
    }
    let siren = digits_value(siren);
    let (first, second) = (key[0], key[1]);
    if first < 10 && second < 10 {
        return Ok(first * 10 + second == (siren * 100 + 12) % 97);
    }
    let check = if first < 10 {
        first * 24 + second - 10
    } else {
        first * 34 + second - 100
    };
    Ok((siren + 1 + check / 11) % 11 == check % 11)
}

/// Luhn over a string of digits, the check digit last.
pub(super) fn luhn_is_valid(digits: &str) -> bool {
    luhn_sum(digits).is_multiple_of(10)
}

/// The Luhn check digit that completes `digits`.
pub(super) fn luhn_check_digit(digits: &str) -> u32 {
    (10 - luhn_sum(&format!("{digits}0")) % 10) % 10
}

fn luhn_sum(digits: &str) -> u32 {
    digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = digit(b);
            if i % 2 == 1 {
                let doubled = d * 2;
                if doubled > 9 { doubled - 9 } else { doubled }
            } else {
                d
            }
        })
        .sum()
}

/// The DNI control letters, indexed by the number modulo 23.
const DNI_LETTERS: &[u8; 23] = b"TRWAGMYFPDXBNJZSQVHLCKE";

/// Organization (CIF) first letters.
const CIF_LETTERS: &[u8] = b"ABCDEFGHJNPQRSUVW";

/// The letter form of a CIF control digit.
const CIF_CONTROL_LETTERS: &[u8; 10] = b"JABCDEFGHI";

/// Spain (NIF): 9 characters, 7 digits in the middle. By the first character:
/// - a digit: a DNI, 8 digits and a control letter (the number modulo 23);
/// - `X`, `Y`, `Z`: a NIE, the letter standing for 0, 1, 2, then as a DNI;
/// - `K`, `L`, `M`: the 7 middle digits and a DNI control letter;
/// - a CIF letter: a Luhn control over the 7 middle digits, as a digit or a letter;
/// - anything else is not a NIF.
fn spain(national: &str) -> Result<bool, TaxIdError> {
    let bytes = national.as_bytes();
    let (first, middle, last) = (bytes[0], &national[1..8], bytes[8]);
    let dni_letter = |number: u64| DNI_LETTERS[(number % 23) as usize];
    Ok(match first {
        b'0'..=b'9' => last == dni_letter(digits_value(&national[..8])),
        b'X' | b'Y' | b'Z' => {
            let number = u64::from(first - b'X') * 10_000_000 + digits_value(middle);
            last == dni_letter(number)
        }
        b'K' | b'L' | b'M' => last == dni_letter(digits_value(middle)),
        _ if CIF_LETTERS.contains(&first) => {
            let check = luhn_check_digit(middle);
            last == b'0' + check as u8 || last == CIF_CONTROL_LETTERS[check as usize]
        }
        _ => return Err(TaxIdError::InvalidFormat),
    })
}

/// The Netherlands (btw-id): 9 digits, `B`, and a 2-digit suffix other than `00`. Valid when
/// the 9 digits pass the BSN eleven-test, or when `NL` and the whole number pass ISO 7064
/// MOD 97-10 (the form issued to sole proprietors since 2020).
fn netherlands(national: &str) -> Result<bool, TaxIdError> {
    let (number, suffix) = (&national[..9], &national[10..]);
    if digits_value(number) == 0 || suffix == "00" {
        return Err(TaxIdError::InvalidFormat);
    }
    Ok(bsn_is_valid(number) || mod_97_10(&format!("NL{national}")) == 1)
}

/// The BSN eleven-test: digits weighted 9 down to 2, minus the last digit, is a multiple of 11.
pub(super) fn bsn_is_valid(number: &str) -> bool {
    let sum: i64 = number
        .bytes()
        .enumerate()
        .map(|(i, b)| {
            let d = i64::from(digit(b));
            if i == 8 { -d } else { (9 - i as i64) * d }
        })
        .sum();
    sum.rem_euclid(11) == 0
}

/// ISO 7064 MOD 97-10 remainder, letters counting as 10 (`A`) to 35 (`Z`).
pub(super) fn mod_97_10(value: &str) -> u32 {
    value.bytes().fold(0, |remainder, b| {
        if b.is_ascii_digit() {
            (remainder * 10 + digit(b)) % 97
        } else {
            (remainder * 100 + u32::from(b - b'A') + 10) % 97
        }
    })
}
