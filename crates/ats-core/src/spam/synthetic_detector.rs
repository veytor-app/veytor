//! The resume fingerprint of the synthetic detector (analytics and spam spec §8.2): a 64-bit
//! SimHash of a resume's normalized text, so that copies that change only a name, an address, or
//! a phone number stay close. Pure functions with no I/O.

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// The version of the normalization and the hashing. A change of either increments it.
pub const DETECTOR_VERSION: i16 = 1;
/// Two fingerprints this close are near-duplicates.
pub const NEAR_DUPLICATE_MAX_HAMMING: u32 = 3;
/// A text with fewer distinct shingles has no fingerprint.
pub const MIN_SHINGLES: usize = 50;
/// How old a fingerprint may be and still be found.
pub const NEAR_DUPLICATE_WINDOW_DAYS: i64 = 30;
/// The distinct candidates that near-duplicate resumes alone need.
pub const RESUME_CLUSTER_MIN_CANDIDATES: usize = 3;
/// The distinct candidates of one network bucket that make a burst.
pub const NETWORK_BURST_MIN_CANDIDATES: usize = 5;
/// How far apart two submissions of one network burst may be.
pub const NETWORK_BURST_WINDOW_MINUTES: i64 = 10;
/// The applications of one candidate that make a burst.
pub const APPLICATION_BURST_MIN_APPLICATIONS: usize = 10;
/// How far from an application the others of its burst may be.
pub const APPLICATION_BURST_WINDOW_MINUTES: i64 = 60;
/// The most members a cluster holds.
pub const CLUSTER_MAX_MEMBERS: usize = 500;

/// The words that stand for an email address, a URL, and a long number. Each is padded with
/// spaces, so that it is a word of its own.
const EMAIL: &str = " xemailx ";
const URL: &str = " xurlx ";
const NUMBER: &str = " xnumberx ";
/// The digits from which a run of digits and separators is replaced.
const LONG_NUMBER_DIGITS: usize = 6;

/// The number of differing bits.
pub fn hamming(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

pub fn is_near_duplicate(a: u64, b: u64) -> bool {
    hamming(a, b) <= NEAR_DUPLICATE_MAX_HAMMING
}

/// The four 16-bit bands, lowest first. Two fingerprints within
/// [`NEAR_DUPLICATE_MAX_HAMMING`] share at least one.
pub fn bands(simhash: u64) -> [i32; 4] {
    [0, 16, 32, 48].map(|shift| i32::from((simhash >> shift) as u16))
}

/// The fingerprint of `text`, or `None` when it has fewer than [`MIN_SHINGLES`] shingles.
pub fn fingerprint(text: &str) -> Option<u64> {
    let normalized = normalize(text);
    let words: Vec<&str> = normalized.unicode_words().collect();
    let shingles: BTreeSet<[&str; 3]> = words
        .windows(3)
        .map(|window| [window[0], window[1], window[2]])
        .collect();
    (shingles.len() >= MIN_SHINGLES).then(|| simhash(shingles.iter().map(shingle_hash)))
}

/// NFKC, lowercase, single spaces, and one word for each email address, URL, and long number.
pub fn normalize(text: &str) -> String {
    let lowered = text.nfkc().collect::<String>().to_lowercase();
    let without_addresses = lowered
        .split_whitespace()
        .map(replace_address)
        .collect::<Vec<_>>()
        .join(" ");
    replace_numbers(&without_addresses)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Commas and semicolons delimit adjacent addresses even without whitespace.
fn replace_address(chunk: &str) -> String {
    let mut out = String::with_capacity(chunk.len());
    for piece in chunk.split_inclusive([',', ';']) {
        let body = piece.trim_end_matches([',', ';']);
        replace_in_piece(body, &mut out);
        out.push_str(&piece[body.len()..]);
    }
    out
}

fn replace_in_piece(piece: &str, out: &mut String) {
    let local = |c: char| c.is_alphanumeric() || "._%+-".contains(c);
    let domain = |c: char| c.is_alphanumeric() || ".-".contains(c);
    let mut rest = piece;
    while !rest.is_empty() {
        if rest.starts_with("http://") || rest.starts_with("https://") || rest.starts_with("www.") {
            out.push_str(URL);
            return;
        }
        let len = rest.find(|c| !local(c)).unwrap_or(rest.len());
        if len == 0 {
            let c = rest.chars().next().expect("the remaining text is nonempty");
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let (name, suffix) = rest.split_at(len);
        if let Some(host) = suffix.strip_prefix('@') {
            let end = host.find(|c| !domain(c)).unwrap_or(host.len());
            let host = host[..end].trim_end_matches('.');
            if host.contains('.') {
                out.push_str(EMAIL);
                rest = &suffix[1 + host.len()..];
                continue;
            }
        }
        if suffix.starts_with('/')
            && let Some((host, top)) = name.rsplit_once('.')
            && !host.is_empty()
            && top.len() >= 2
            && top.chars().all(char::is_alphabetic)
        {
            out.push_str(URL);
            return;
        }
        // Preserve a word directly before a scheme, as in "see:https://example.test".
        if let Some(start) = name.find("www.") {
            out.push_str(&name[..start]);
            out.push_str(URL);
            return;
        }
        out.push_str(name);
        rest = suffix;
    }
}

/// Replaces each run of [`LONG_NUMBER_DIGITS`] or more digits, which may hold spaces, dots,
/// dashes, and parentheses and may start with `+` or `(`.
fn replace_numbers(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let mut first = index;
        while first < chars.len() && matches!(chars[first], '+' | '(') {
            first += 1;
        }
        if !chars.get(first).is_some_and(char::is_ascii_digit) {
            let end = first.max(index + 1);
            out.extend(&chars[index..end]);
            index = end;
            continue;
        }
        let (mut end, mut digits) = (first, 0);
        for (position, c) in chars.iter().enumerate().skip(first) {
            if c.is_ascii_digit() {
                digits += 1;
                end = position + 1;
            } else if !matches!(c, ' ' | '.' | '-' | '(' | ')') {
                break;
            }
        }
        if digits >= LONG_NUMBER_DIGITS {
            out.push_str(NUMBER);
        } else {
            out.extend(&chars[index..end]);
        }
        index = end;
    }
    out
}

/// The first 8 bytes, big-endian, of the SHA-256 of the words joined by spaces.
fn shingle_hash(words: &[&str; 3]) -> u64 {
    let digest = Sha256::digest(words.join(" "));
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first)
}

/// Bit `i` is set when more of the hashes have it set than not; a tie gives 0.
fn simhash(hashes: impl Iterator<Item = u64>) -> u64 {
    let mut balance = [0_i32; 64];
    for hash in hashes {
        for (bit, total) in balance.iter_mut().enumerate() {
            *total += if hash >> bit & 1 == 1 { 1 } else { -1 };
        }
    }
    balance
        .iter()
        .enumerate()
        .filter(|(_, total)| **total > 0)
        .fold(0, |fingerprint, (bit, _)| fingerprint | 1 << bit)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn resume(words: usize) -> String {
        (0..words)
            .map(|i| format!("word{i}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn near_duplicate_max_hamming_is_3() {
        assert_eq!(NEAR_DUPLICATE_MAX_HAMMING, 3);
        assert!(is_near_duplicate(0, 0b111));
        assert!(!is_near_duplicate(0, 0b1111));
    }

    #[test]
    fn min_shingles_is_50() {
        assert_eq!(MIN_SHINGLES, 50);
        assert_eq!(fingerprint(&resume(51)), None);
        assert!(fingerprint(&resume(52)).is_some());
        // Repeated text adds no distinct shingle.
        assert_eq!(fingerprint(&"one two three ".repeat(100)), None);
    }

    #[test]
    fn near_duplicate_window_days_is_30() {
        assert_eq!(NEAR_DUPLICATE_WINDOW_DAYS, 30);
    }

    #[test]
    fn resume_cluster_min_candidates_is_3() {
        assert_eq!(RESUME_CLUSTER_MIN_CANDIDATES, 3);
    }

    #[test]
    fn network_burst_min_candidates_is_5() {
        assert_eq!(NETWORK_BURST_MIN_CANDIDATES, 5);
    }

    #[test]
    fn network_burst_window_minutes_is_10() {
        assert_eq!(NETWORK_BURST_WINDOW_MINUTES, 10);
    }

    #[test]
    fn application_burst_min_applications_is_10() {
        assert_eq!(APPLICATION_BURST_MIN_APPLICATIONS, 10);
    }

    #[test]
    fn application_burst_window_minutes_is_60() {
        assert_eq!(APPLICATION_BURST_WINDOW_MINUTES, 60);
    }

    #[test]
    fn cluster_max_members_is_500() {
        assert_eq!(CLUSTER_MAX_MEMBERS, 500);
    }

    #[test]
    fn addresses_and_long_numbers_become_one_word() {
        for (text, normalized) in [
            ("Mail: Ada@Example.test.", "mail: xemailx ."),
            ("<a.b+c@mail.example.org>", "< xemailx >"),
            ("see https://example.test/cv?x=1", "see xurlx"),
            ("linkedin.com/in/ada", "xurlx"),
            ("call +55 (11) 98888-7777 now", "call xnumberx now"),
            ("tel:(21)3333.4444", "tel: xnumberx"),
            ("5 years, 2019 - 2022", "5 years, xnumberx"),
            ("in 2019 with 12 people", "in 2019 with 12 people"),
            ("ＦＵＬＬ\n\n width", "full width"),
            ("ci/cd and @home", "ci/cd and @home"),
            ("a@one.test,b@two.test", "xemailx , xemailx"),
            ("https://one.test,project", "xurlx ,project"),
            ("www.one.test;www.two.test", "xurlx ; xurlx"),
            ("((++project", "((++project"),
        ] {
            assert_eq!(normalize(text), normalized, "{text}");
        }
    }

    #[test]
    fn adjacent_addresses_leave_the_same_words_and_fingerprint_as_separate_addresses() {
        let body = resume(80);
        let joined = format!("a@one.test,b@two.test https://one.test,project {body}");
        let separated = format!("c@three.test d@four.test https://two.test project {body}");
        assert_eq!(fingerprint(&joined), fingerprint(&separated));
        assert_ne!(fingerprint(&joined), None);
        let punctuation = "(+".repeat(50_000);
        assert_eq!(normalize(&punctuation), punctuation);
    }

    #[test]
    fn simhash_takes_the_majority_of_each_bit_and_a_tie_gives_zero() {
        assert_eq!(simhash([0b11, 0b01, 0b01].into_iter()), 0b01);
        assert_eq!(simhash([0b10, 0b01].into_iter()), 0);
    }

    #[test]
    fn a_shingle_hashes_to_the_start_of_its_sha256() {
        let digest = Sha256::digest(b"a b c");
        assert_eq!(shingle_hash(&["a", "b", "c"]).to_be_bytes(), digest[..8]);
    }

    proptest! {
        #[test]
        fn hamming_is_a_distance(a in any::<u64>(), b in any::<u64>()) {
            prop_assert_eq!(hamming(a, a), 0);
            prop_assert_eq!(hamming(a, b), hamming(b, a));
            prop_assert!(hamming(a, b) <= 64);
        }

        #[test]
        fn a_near_duplicate_pair_shares_a_band(
            a in any::<u64>(),
            flipped in prop::collection::btree_set(0_u32..64, 0..=3),
        ) {
            let b = flipped.iter().fold(a, |value, bit| value ^ (1 << bit));
            prop_assert!(is_near_duplicate(a, b));
            prop_assert!(bands(a).iter().zip(bands(b)).any(|(x, y)| *x == y));
        }

        #[test]
        fn case_spacing_and_contacts_leave_the_fingerprint_unchanged(
            user in "[a-z]{1,10}",
            digits in "[1-9][0-9]{7,10}",
            path in "[a-z0-9]{1,12}",
            upper in any::<bool>(),
            space in prop::sample::select(vec![" ", "  ", "\n", "\t \n"]),
        ) {
            let base = resume(80);
            let one = format!("name one@first.test +55 11 98888-7777 https://first.test/a {base}");
            let mut body = base.replace(' ', space);
            if upper {
                body = body.to_uppercase();
            }
            let other = format!(
                "name {user}@second.test ({digits}) https://second.test/{path} {body}"
            );
            prop_assert_eq!(fingerprint(&one), fingerprint(&other));
        }
    }
}
