//! Base-62 fractional positions ordered the same way as PostgreSQL's C collation (ADR 0008 §1).

const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BASE: u8 = 62;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PositionError {
    #[error("position bounds must be in ascending order")]
    UnorderedBounds,
    #[error("invalid pipeline position")]
    InvalidKey,
}

/// Finds the shortest fractional key strictly between the bounds. At that length, use the key
/// nearest the midpoint, rounding half up. Missing bounds represent zero and one.
pub fn key_between(before: Option<&str>, after: Option<&str>) -> Result<String, PositionError> {
    if before
        .zip(after)
        .is_some_and(|(before, after)| before >= after)
    {
        return Err(PositionError::UnorderedBounds);
    }
    let width = before.map_or(0, str::len).max(after.map_or(0, str::len)) + 2;
    let before_digits = digits(before, 0, width)?;
    let after_digits = digits(after, 1, width)?;
    let middle = midpoint(before_digits, after_digits);

    // At a given width the representable fractions form an even grid. If any grid point
    // is inside the interval, the one nearest the midpoint is inside it too.
    for length in 1..middle.len() - 1 {
        let mut prefix = middle[1..=length].to_vec();
        if middle[length + 1] >= BASE / 2 {
            let Some(last) = prefix.iter().rposition(|&digit| digit < BASE - 1) else {
                continue; // This rounding would reach one.
            };
            prefix[last] += 1;
            prefix.truncate(last + 1);
        }
        while prefix.last() == Some(&0) {
            prefix.pop();
        }
        let key: String = prefix
            .iter()
            .map(|&digit| ALPHABET[usize::from(digit)] as char)
            .collect();
        if !key.is_empty()
            && before.is_none_or(|bound| bound < key.as_str())
            && after.is_none_or(|bound| key.as_str() < bound)
        {
            return Ok(key);
        }
    }
    unreachable!("the midpoint has at most one more digit than the bounds")
}

fn digits(key: Option<&str>, integer: u8, width: usize) -> Result<Vec<u8>, PositionError> {
    let mut digits = vec![0; width + 1];
    let Some(key) = key else {
        digits[0] = integer;
        return Ok(digits);
    };
    if key.is_empty() || key.ends_with('0') {
        return Err(PositionError::InvalidKey);
    }
    for (digit, byte) in digits[1..].iter_mut().zip(key.bytes()) {
        *digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'A'..=b'Z' => byte - b'A' + 10,
            b'a'..=b'z' => byte - b'a' + 36,
            _ => return Err(PositionError::InvalidKey),
        };
    }
    Ok(digits)
}

fn midpoint(mut left: Vec<u8>, right: Vec<u8>) -> Vec<u8> {
    let mut carry = 0;
    for (left, right) in left.iter_mut().zip(right).rev() {
        let sum = *left + right + carry;
        *left = sum % BASE;
        carry = sum / BASE;
    }
    let mut remainder = 0;
    for digit in &mut left {
        let dividend = *digit + remainder * BASE;
        *digit = dividend / 2;
        remainder = dividend % 2;
    }
    left
}
