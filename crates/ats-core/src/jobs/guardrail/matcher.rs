//! The word-token matcher of the legal guardrail (ADR 0005 §4): no regular expressions, no new
//! dependency.
//!
//! 1. **Normalize** each input character: drop it when it does not show, that is when it is a
//!    default-ignorable code point (a soft hyphen, a zero-width space or joiner, a variation
//!    selector, a tag, ...), a control character other than the white space controls (tab,
//!    line feed, vertical tab, form feed, carriage return, next line), a format character
//!    (general category Cf), or one of U+FFF0 to U+FFF8. The white space controls separate
//!    words. Otherwise
//!    take its compatibility decomposition (NFKD, which also folds fullwidth and mathematical
//!    letters and digits to their plain forms), fold a look-alike letter to its Latin letter
//!    (step 1a), lowercase it, and drop every combining mark and every character that does not show.
//!    Each output character remembers the input character it came from, so a match maps back to
//!    the original text.
//!    1a. **Fold look-alike letters.** A letter from another script that looks like a Latin letter
//!    (a Cyrillic e in "Men", a Greek omicron in "only", ...) must not hide a phrase: fold it
//!    to that Latin letter for matching only. The fold is the curated skeleton table below, in
//!    the style of Unicode UTS #39: a letter is in it when its confusables skeleton is one
//!    Latin letter, or the Greek letters whose glyph is that Latin letter. This is folding for
//!    matching, not a finding of its own: a mixed-script word gets no finding unless the
//!    folded word is a phrase word. A word that also has a Latin letter in the original text
//!    (before the fold) and still holds a character that is neither a Latin letter nor an
//!    ASCII digit (a non-Latin letter the table does not fold, or a digit or numeral of
//!    another script) gets [`MIXED_SCRIPT_WILDCARD`] in that character's place, which matches
//!    any one letter of a phrase word, the first word of a phrase included. An ASCII `0` or
//!    `1` in a word that has a letter likewise folds to `o` or `l`; a word of digits only is
//!    left alone, so `{number}` still matches it. A word with no Latin letter in the original
//!    text gets no wildcard, even when a letter of it folds to Latin: its remaining letters
//!    stay as they are, so text wholly in another script is flagged only when its folded form
//!    is a phrase word run, as an ordinary wholly Cyrillic sentence is not.
//! 2. **Tokenize** into words: maximal runs of alphanumeric output characters. Everything else
//!    separates words. An input character that normalizes to nothing (a combining mark or a
//!    character that is dropped) joins the word it is in instead of splitting it, so
//!    `m<U+00AD>en` is the word `men`.
//!    2a. **Read twice where a dropped character can also separate.** A control or format
//!    character that is not default-ignorable, or one of U+FFF0 to U+FFF8, can stand inside a
//!    word or between two, and some are visible. A text that holds one is read with all of them
//!    joining, with all of them separating, and with only the visible format characters
//!    separating ([`readings`]). A phrase found in any reading is found.
//!    2b. **Read each hidden character on its own** (ADR 0005 §4, matcher rule 9). The job
//!    guardrail does not use those readings: it splits the text into pieces at each soft
//!    character (a dropped character that is not default-ignorable, or a zero-width space),
//!    and its search joins or separates the pieces at each of them, independently of every
//!    other one ([`Pieces`]).
//! 3. A **phrase** is normalized and tokenized the same way. It matches a run of consecutive
//!    words equal to its words, so matching is whole-word, case-insensitive, accent-insensitive,
//!    and blind to the spaces, hyphens and punctuation between words.
//! 4. The phrase token `{number}` matches any word made only of numeric characters after step 1
//!    ([`char::is_numeric`]: the decimal digits of every script, such as Arabic-Indic digits, and the few other
//!    numerals NFKD leaves as they are).
//! 5. The phrase token `{end}` (ADR 0005 §7) matches no word. As the last token it adds one
//!    condition to the match: after the phrase's last matched word, the normalized text holds
//!    no letter or digit before the next terminator (`?`, `!`, `.`, `;`, `:`, or a line break)
//!    or the end of the field. [`Word::terminator_after`] records, per word, whether such a
//!    terminator stands between it and the next word.

use std::collections::HashMap;
use std::marker::PhantomData;

use unicode_normalization::char::{decompose_compatible, is_combining_mark};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

/// The version of the matching rules above. Raise it whenever they change: it is part of
/// `rules_version` (ADR 0005 §4).
///
/// - 1: canonical decomposition; `{number}` matches ASCII digits only.
/// - 2: default-ignorable code points join a word; compatibility decomposition; `{number}`
///   matches the digits of every script.
/// - 3: a phrase that starts with `{number}` is also found for a word of non-ASCII digits.
/// - 4: look-alike letters fold to their Latin letters, and an unmapped non-Latin letter in a
///   word that also has a Latin letter matches any one letter of a phrase word.
/// - 5: the wildcard also matches in the first word of a phrase, and a digit or numeral of
///   another script in a word that also has a Latin letter matches any one letter of a phrase
///   word. A word of digits only is unchanged, so `{number}` still matches it.
/// - 6: the wildcard is decided by a Latin letter in the original word, before the fold, so a
///   word wholly in another script gets no wildcard even when a letter of it folds to Latin;
///   the capital Greek iota and the capital Cyrillic i fold to `i`, like their lowercase
///   forms.
/// - 7: the phrase token `{end}` anchors a phrase to the end of its question or sentence
///   (ADR 0005 §7).
/// - 8: control characters other than the white space controls, format characters and U+FFF0
///   to U+FFF8 join a word, and are also read as a word boundary.
/// - 9: the job guardrail joins or separates at each soft character on its own, and the
///   zero-width space is soft.
pub const MATCHER_VERSION: u32 = 9;

/// The character a word carries where a character that is neither a Latin letter nor an
/// ASCII digit stands in a word that also has a Latin letter (step 1a): a non-Latin letter
/// the skeleton table does not fold, or a digit or numeral of another script. It is the
/// replacement character, which the tokenizer never produces as a word character, so it
/// cannot collide with text.
pub const MIXED_SCRIPT_WILDCARD: char = '\u{FFFD}';

/// The placeholder a phrase uses for any whole number.
pub const NUMBER_PLACEHOLDER: &str = "{number}";

/// The placeholder a phrase ends with to anchor it to the end of its question or sentence
/// (ADR 0005 §7).
pub const END_PLACEHOLDER: &str = "{end}";

/// One word of a checked text, with where it is in the original.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    /// The normalized word: lowercase, without combining marks, with look-alike letters
    /// folded to Latin and any remaining character that is neither a Latin letter nor an
    /// ASCII digit of a mixed-script word replaced by [`MIXED_SCRIPT_WILDCARD`].
    pub text: String,
    /// UTF-16 offset of the first input character of the word.
    pub start_utf16: usize,
    /// UTF-16 offset just past the last input character of the word, including any combining
    /// marks that follow it.
    pub end_utf16: usize,
    /// The same range in bytes of the original UTF-8 text.
    pub start_byte: usize,
    pub end_byte: usize,
    /// Whether a terminator (step 5) stands in the normalized text between this word and the
    /// next word, or after it at the end of the field.
    pub terminator_after: bool,
}

/// One token of a phrase.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PhraseToken {
    /// A normalized word, compared for equality.
    Word(String),
    /// `{number}`: any word made only of numeric characters.
    Number,
    /// `{end}`: no word; as the last token it anchors the phrase (step 5). [`matches_at`]
    /// decides it from the words around the match, never from one word alone, so this token
    /// matches no word by itself.
    End,
}

impl PhraseToken {
    pub(crate) fn matches(&self, word: &str) -> bool {
        match self {
            // A wildcard in the checked word (step 1a) matches the one phrase letter in
            // its place; the words must still have the same number of characters.
            Self::Word(expected) => {
                expected.chars().count() == word.chars().count()
                    && expected
                        .chars()
                        .zip(word.chars())
                        .all(|(want, got)| want == got || got == MIXED_SCRIPT_WILDCARD)
            }
            Self::Number => !word.is_empty() && word.chars().all(char::is_numeric),
            Self::End => false,
        }
    }
}

/// Whether `c` is a default-ignorable code point (Unicode `Default_Ignorable_Code_Point`):
/// a character a renderer shows as nothing, such as a soft hyphen, a zero-width space, a
/// zero-width joiner, a bidirectional control, a variation selector, a filler, or a tag.
pub fn is_default_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Whether the matcher drops `c` (step 1), so that it does not split the word it is in.
fn is_dropped(c: char) -> bool {
    is_default_ignorable(c)
        || (c.is_control() && !c.is_whitespace())
        || c.general_category() == GeneralCategory::Format
        || matches!(c, '\u{FFF0}'..='\u{FFF8}')
}

/// Whether `c` is dropped although it ended a word before matcher version 8: a control or
/// format character that is not default-ignorable, or one of U+FFF0 to U+FFF8. A text that holds
/// one is also read with it as a word boundary ([`readings`]).
fn is_boundary_too(c: char) -> bool {
    is_dropped(c) && !is_default_ignorable(c)
}

/// Whether `c` is a format character a reader can see: the Arabic number and end-of-ayah
/// signs, the Syriac abbreviation mark, the Kaithi number signs and the interlinear annotation
/// characters.
fn is_visible_format(c: char) -> bool {
    matches!(
        c,
        '\u{0600}'..='\u{0605}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
    )
}

/// The look-alike letters and the Latin letter each folds to (step 1a), sorted by the letter
/// folded. A curated subset of the Unicode confusables skeleton (UTS #39), with no new
/// dependency: a letter is listed when its skeleton is one Latin letter (combining marks in
/// the skeleton dropped, as step 1 drops them), when its skeleton is a Latin small capital,
/// the kra, the epsilon with bar, pi, or the turned w, or for the Greek letters whose glyph
/// is the Latin letter shown. Letters NFKD already folds to ASCII (fullwidth, mathematical)
/// are not listed.
const CONFUSABLES: &[(char, char)] = &[
    ('\u{00D0}', 'd'),
    ('\u{00D8}', 'o'),
    ('\u{00F8}', 'o'),
    ('\u{00FE}', 'p'),
    ('\u{0110}', 'd'),
    ('\u{0111}', 'd'),
    ('\u{0126}', 'h'),
    ('\u{0127}', 'h'),
    ('\u{0131}', 'i'),
    ('\u{0138}', 'k'),
    ('\u{0141}', 'l'),
    ('\u{0142}', 'l'),
    ('\u{014B}', 'n'),
    ('\u{0166}', 't'),
    ('\u{0167}', 't'),
    ('\u{0180}', 'b'),
    ('\u{0182}', 'b'),
    ('\u{0183}', 'b'),
    ('\u{0184}', 'b'),
    ('\u{0189}', 'd'),
    ('\u{018B}', 'd'),
    ('\u{018C}', 'd'),
    ('\u{018D}', 'g'),
    ('\u{0191}', 'f'),
    ('\u{0192}', 'f'),
    ('\u{0196}', 'l'),
    ('\u{0197}', 'l'),
    ('\u{0199}', 'k'),
    ('\u{019A}', 'l'),
    ('\u{019D}', 'n'),
    ('\u{019E}', 'n'),
    ('\u{019F}', 'o'),
    ('\u{01A5}', 'p'),
    ('\u{01A6}', 'r'),
    ('\u{01AB}', 't'),
    ('\u{01AD}', 't'),
    ('\u{01AE}', 't'),
    ('\u{01B4}', 'y'),
    ('\u{01B5}', 'z'),
    ('\u{01B6}', 'z'),
    ('\u{01BD}', 's'),
    ('\u{01BF}', 'p'),
    ('\u{01C0}', 'l'),
    ('\u{01E4}', 'g'),
    ('\u{01E5}', 'g'),
    ('\u{0224}', 'z'),
    ('\u{0225}', 'z'),
    ('\u{0237}', 'j'),
    ('\u{023C}', 'c'),
    ('\u{023E}', 't'),
    ('\u{0244}', 'u'),
    ('\u{0246}', 'e'),
    ('\u{0247}', 'e'),
    ('\u{0248}', 'j'),
    ('\u{0249}', 'j'),
    ('\u{024C}', 'r'),
    ('\u{024D}', 'r'),
    ('\u{024E}', 'y'),
    ('\u{024F}', 'y'),
    ('\u{0251}', 'a'),
    ('\u{0253}', 'b'),
    ('\u{0256}', 'd'),
    ('\u{0257}', 'd'),
    ('\u{025B}', 'e'),
    ('\u{025F}', 'j'),
    ('\u{0260}', 'g'),
    ('\u{0261}', 'g'),
    ('\u{0263}', 'y'),
    ('\u{0266}', 'h'),
    ('\u{0268}', 'i'),
    ('\u{0269}', 'i'),
    ('\u{026A}', 'i'),
    ('\u{026B}', 'l'),
    ('\u{026D}', 'l'),
    ('\u{026F}', 'w'),
    ('\u{0272}', 'n'),
    ('\u{0273}', 'n'),
    ('\u{0275}', 'o'),
    ('\u{027C}', 'r'),
    ('\u{027D}', 'r'),
    ('\u{0282}', 's'),
    ('\u{0284}', 'f'),
    ('\u{028B}', 'u'),
    ('\u{028F}', 'y'),
    ('\u{0290}', 'z'),
    ('\u{02A0}', 'q'),
    ('\u{037F}', 'j'),
    ('\u{0391}', 'a'),
    ('\u{0392}', 'b'),
    ('\u{0395}', 'e'),
    ('\u{0396}', 'z'),
    ('\u{0397}', 'h'),
    ('\u{0398}', 'o'),
    ('\u{0399}', 'i'),
    ('\u{039A}', 'k'),
    ('\u{039C}', 'm'),
    ('\u{039D}', 'n'),
    ('\u{039F}', 'o'),
    ('\u{03A1}', 'p'),
    ('\u{03A4}', 't'),
    ('\u{03A5}', 'y'),
    ('\u{03A7}', 'x'),
    ('\u{03B1}', 'a'),
    ('\u{03B2}', 'b'),
    ('\u{03B3}', 'y'),
    ('\u{03B4}', 'd'),
    ('\u{03B5}', 'e'),
    ('\u{03B7}', 'n'),
    ('\u{03B8}', 'o'),
    ('\u{03B9}', 'i'),
    ('\u{03BA}', 'k'),
    ('\u{03BC}', 'u'),
    ('\u{03BD}', 'v'),
    ('\u{03BF}', 'o'),
    ('\u{03C0}', 'n'),
    ('\u{03C1}', 'p'),
    ('\u{03C2}', 'c'),
    ('\u{03C3}', 'o'),
    ('\u{03C4}', 't'),
    ('\u{03C5}', 'u'),
    ('\u{03C7}', 'x'),
    ('\u{03C9}', 'w'),
    ('\u{03D1}', 'o'),
    ('\u{03D2}', 'y'),
    ('\u{03D6}', 'n'),
    ('\u{03DC}', 'f'),
    ('\u{03ED}', 'o'),
    ('\u{03F0}', 'k'),
    ('\u{03F1}', 'p'),
    ('\u{03F2}', 'c'),
    ('\u{03F3}', 'j'),
    ('\u{03F4}', 'o'),
    ('\u{03F5}', 'e'),
    ('\u{03F8}', 'p'),
    ('\u{03F9}', 'c'),
    ('\u{03FA}', 'm'),
    ('\u{0404}', 'e'),
    ('\u{0405}', 's'),
    ('\u{0406}', 'i'),
    ('\u{0408}', 'j'),
    ('\u{0410}', 'a'),
    ('\u{0411}', 'b'),
    ('\u{0412}', 'b'),
    ('\u{0415}', 'e'),
    ('\u{041A}', 'k'),
    ('\u{041C}', 'm'),
    ('\u{041D}', 'h'),
    ('\u{041E}', 'o'),
    ('\u{0420}', 'p'),
    ('\u{0421}', 'c'),
    ('\u{0422}', 't'),
    ('\u{0423}', 'y'),
    ('\u{0425}', 'x'),
    ('\u{042C}', 'b'),
    ('\u{0430}', 'a'),
    ('\u{0432}', 'b'),
    ('\u{0433}', 'r'),
    ('\u{0435}', 'e'),
    ('\u{043A}', 'k'),
    ('\u{043C}', 'm'),
    ('\u{043D}', 'h'),
    ('\u{043E}', 'o'),
    ('\u{043F}', 'n'),
    ('\u{0440}', 'p'),
    ('\u{0441}', 'c'),
    ('\u{0442}', 't'),
    ('\u{0443}', 'y'),
    ('\u{0445}', 'x'),
    ('\u{0448}', 'w'),
    ('\u{0454}', 'e'),
    ('\u{0455}', 's'),
    ('\u{0456}', 'i'),
    ('\u{0458}', 'j'),
    ('\u{045B}', 'h'),
    ('\u{045F}', 'u'),
    ('\u{0461}', 'w'),
    ('\u{0462}', 'b'),
    ('\u{0463}', 'b'),
    ('\u{0472}', 'o'),
    ('\u{0473}', 'o'),
    ('\u{0474}', 'v'),
    ('\u{0475}', 'v'),
    ('\u{047D}', 'w'),
    ('\u{048C}', 'b'),
    ('\u{048D}', 'b'),
    ('\u{0493}', 'r'),
    ('\u{049A}', 'k'),
    ('\u{049B}', 'k'),
    ('\u{049E}', 'k'),
    ('\u{049F}', 'k'),
    ('\u{04A2}', 'h'),
    ('\u{04A3}', 'h'),
    ('\u{04AA}', 'c'),
    ('\u{04AB}', 'c'),
    ('\u{04AC}', 't'),
    ('\u{04AD}', 't'),
    ('\u{04AE}', 'y'),
    ('\u{04AF}', 'y'),
    ('\u{04B0}', 'y'),
    ('\u{04B1}', 'y'),
    ('\u{04B2}', 'x'),
    ('\u{04BA}', 'h'),
    ('\u{04BB}', 'h'),
    ('\u{04BD}', 'e'),
    ('\u{04BF}', 'e'),
    ('\u{04C0}', 'l'),
    ('\u{04C7}', 'h'),
    ('\u{04C8}', 'h'),
    ('\u{04C9}', 'h'),
    ('\u{04CA}', 'h'),
    ('\u{04CD}', 'm'),
    ('\u{04CE}', 'm'),
    ('\u{04CF}', 'l'),
    ('\u{04E8}', 'o'),
    ('\u{04E9}', 'o'),
    ('\u{0501}', 'd'),
    ('\u{050C}', 'g'),
    ('\u{050D}', 'g'),
    ('\u{0511}', 'e'),
    ('\u{051A}', 'q'),
    ('\u{051B}', 'q'),
    ('\u{051C}', 'w'),
    ('\u{051D}', 'w'),
    ('\u{054D}', 'u'),
    ('\u{054F}', 's'),
    ('\u{0555}', 'o'),
    ('\u{0561}', 'w'),
    ('\u{0563}', 'q'),
    ('\u{0566}', 'q'),
    ('\u{0570}', 'h'),
    ('\u{0572}', 'n'),
    ('\u{0575}', 'j'),
    ('\u{0578}', 'n'),
    ('\u{057C}', 'n'),
    ('\u{057D}', 'u'),
    ('\u{0581}', 'g'),
    ('\u{0582}', 'i'),
    ('\u{0584}', 'f'),
    ('\u{0585}', 'o'),
    ('\u{05D5}', 'l'),
    ('\u{05D8}', 'v'),
    ('\u{05DF}', 'l'),
    ('\u{05E1}', 'o'),
    ('\u{10B9}', 'h'),
    ('\u{10BD}', 's'),
    ('\u{10CD}', 'z'),
    ('\u{10E7}', 'y'),
    ('\u{10FD}', 's'),
    ('\u{10FF}', 'o'),
    ('\u{13A0}', 'd'),
    ('\u{13A1}', 'r'),
    ('\u{13A2}', 't'),
    ('\u{13A4}', 'o'),
    ('\u{13A5}', 'i'),
    ('\u{13A9}', 'y'),
    ('\u{13AA}', 'a'),
    ('\u{13AB}', 'j'),
    ('\u{13AC}', 'e'),
    ('\u{13B3}', 'w'),
    ('\u{13B7}', 'm'),
    ('\u{13BB}', 'h'),
    ('\u{13BD}', 'y'),
    ('\u{13BE}', 'o'),
    ('\u{13BF}', 't'),
    ('\u{13C0}', 'g'),
    ('\u{13C2}', 'h'),
    ('\u{13C3}', 'z'),
    ('\u{13CC}', 'u'),
    ('\u{13CF}', 'b'),
    ('\u{13D2}', 'r'),
    ('\u{13D4}', 'w'),
    ('\u{13D5}', 's'),
    ('\u{13D9}', 'v'),
    ('\u{13DA}', 's'),
    ('\u{13DE}', 'l'),
    ('\u{13DF}', 'c'),
    ('\u{13E2}', 'p'),
    ('\u{13E6}', 'k'),
    ('\u{13E7}', 'd'),
    ('\u{13EB}', 'o'),
    ('\u{13F2}', 'h'),
    ('\u{13F3}', 'g'),
    ('\u{13F4}', 'b'),
    ('\u{13FB}', 'g'),
    ('\u{13FC}', 'b'),
    ('\u{16B7}', 'x'),
    ('\u{16C1}', 'l'),
    ('\u{16C5}', 'l'),
    ('\u{16D0}', 'l'),
    ('\u{16D5}', 'k'),
    ('\u{16D6}', 'm'),
    ('\u{1C82}', 'o'),
    ('\u{1C83}', 'c'),
    ('\u{1CBD}', 's'),
    ('\u{1CBF}', 'o'),
    ('\u{1D04}', 'c'),
    ('\u{1D0B}', 'k'),
    ('\u{1D0D}', 'm'),
    ('\u{1D0F}', 'o'),
    ('\u{1D11}', 'o'),
    ('\u{1D1B}', 't'),
    ('\u{1D1C}', 'u'),
    ('\u{1D20}', 'v'),
    ('\u{1D21}', 'w'),
    ('\u{1D22}', 'z'),
    ('\u{1D26}', 'r'),
    ('\u{1D28}', 'n'),
    ('\u{1D29}', 'p'),
    ('\u{1E9D}', 'f'),
    ('\u{1EFF}', 'y'),
    ('\u{2C67}', 'h'),
    ('\u{2C69}', 'k'),
    ('\u{2C6B}', 'z'),
    ('\u{2C6C}', 'z'),
    ('\u{2C82}', 'b'),
    ('\u{2C83}', 'b'),
    ('\u{2C85}', 'r'),
    ('\u{2C88}', 'e'),
    ('\u{2C89}', 'e'),
    ('\u{2C8C}', 'z'),
    ('\u{2C8D}', 'z'),
    ('\u{2C8E}', 'h'),
    ('\u{2C8F}', 'h'),
    ('\u{2C90}', 'o'),
    ('\u{2C91}', 'o'),
    ('\u{2C92}', 'l'),
    ('\u{2C93}', 'i'),
    ('\u{2C94}', 'k'),
    ('\u{2C95}', 'k'),
    ('\u{2C98}', 'm'),
    ('\u{2C99}', 'm'),
    ('\u{2C9A}', 'n'),
    ('\u{2C9B}', 'n'),
    ('\u{2C9E}', 'o'),
    ('\u{2C9F}', 'o'),
    ('\u{2CA1}', 'n'),
    ('\u{2CA2}', 'p'),
    ('\u{2CA3}', 'p'),
    ('\u{2CA4}', 'c'),
    ('\u{2CA5}', 'c'),
    ('\u{2CA6}', 't'),
    ('\u{2CA7}', 't'),
    ('\u{2CA8}', 'y'),
    ('\u{2CA9}', 'y'),
    ('\u{2CAC}', 'x'),
    ('\u{2CBD}', 'w'),
    ('\u{2CCE}', 'p'),
    ('\u{2CCF}', 'p'),
    ('\u{2CD0}', 'l'),
    ('\u{2CD1}', 'l'),
    ('\u{2D2D}', 'z'),
    ('\u{A647}', 'i'),
    ('\u{A68C}', 't'),
    ('\u{A68D}', 't'),
    ('\u{A695}', 'h'),
    ('\u{A731}', 's'),
    ('\u{A740}', 'k'),
    ('\u{A74A}', 'o'),
    ('\u{A74B}', 'o'),
    ('\u{A761}', 'w'),
    ('\u{A781}', 'l'),
    ('\u{A798}', 'f'),
    ('\u{A799}', 'f'),
    ('\u{A79F}', 'u'),
    ('\u{A7AE}', 'l'),
    ('\u{A7B2}', 'j'),
    ('\u{A7B3}', 'x'),
    ('\u{A7B4}', 'b'),
    ('\u{A7C5}', 's'),
    ('\u{A7FA}', 'w'),
    ('\u{A7FE}', 'l'),
    ('\u{AB32}', 'e'),
    ('\u{AB35}', 'f'),
    ('\u{AB3D}', 'o'),
    ('\u{AB3E}', 'o'),
    ('\u{AB47}', 'r'),
    ('\u{AB48}', 'r'),
    ('\u{AB4E}', 'u'),
    ('\u{AB52}', 'u'),
    ('\u{AB5A}', 'y'),
    ('\u{AB64}', 'a'),
    ('\u{AB70}', 'd'),
    ('\u{AB71}', 'r'),
    ('\u{AB72}', 't'),
    ('\u{AB74}', 'o'),
    ('\u{AB75}', 'i'),
    ('\u{AB7A}', 'a'),
    ('\u{AB7B}', 'j'),
    ('\u{AB7C}', 'e'),
    ('\u{AB81}', 'r'),
    ('\u{AB83}', 'w'),
    ('\u{AB87}', 'm'),
    ('\u{AB8B}', 'h'),
    ('\u{AB8E}', 'o'),
    ('\u{AB90}', 'g'),
    ('\u{AB93}', 'z'),
    ('\u{AB9B}', 'e'),
    ('\u{AB9C}', 'u'),
    ('\u{ABA2}', 'r'),
    ('\u{ABA4}', 'w'),
    ('\u{ABA9}', 'v'),
    ('\u{ABAA}', 's'),
    ('\u{ABAE}', 'l'),
    ('\u{ABAF}', 'c'),
    ('\u{ABB2}', 'p'),
    ('\u{ABB6}', 'k'),
    ('\u{ABBB}', 'o'),
];

/// The Latin letter `c` folds to under step 1a, or `None`.
fn skeleton_letter(c: char) -> Option<char> {
    CONFUSABLES
        .binary_search_by_key(&c, |(from, _)| *from)
        .ok()
        .map(|index| CONFUSABLES[index].1)
}

/// Whether `c` is a letter of the Latin script: ASCII, Latin-1 letters, and the Latin
/// Extended ranges. Only ever asked of output characters that are alphabetic.
fn is_latin_letter(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(
            c,
            '\u{00C0}'..='\u{024F}'
                | '\u{1E00}'..='\u{1EFF}'
                | '\u{2C60}'..='\u{2C7F}'
                | '\u{A720}'..='\u{A7FF}'
                | '\u{AB30}'..='\u{AB6F}'
        )
}

/// Finishes a word (step 1a): an ASCII `0` or `1` in a word that has a letter folds to `o` or
/// `l`; in a word that held a Latin letter in the original text (`has_latin_original`, decided
/// before the fold), every character that is neither a Latin letter nor an ASCII digit becomes
/// [`MIXED_SCRIPT_WILDCARD`], so a digit or numeral of another script standing for a letter
/// cannot hide the word either. A word with no Latin letter in the original text keeps its
/// remaining characters, even when a letter of it folded to Latin, so a word of digits only
/// still matches `{number}` and text wholly in another script is left as it is.
fn finish_word(mut word: Word, has_latin_original: bool) -> Word {
    if word.text.chars().any(|c| c.is_alphabetic()) {
        word.text = word
            .text
            .chars()
            .map(|c| match c {
                '0' => 'o',
                '1' => 'l',
                other => other,
            })
            .collect();
    }
    if has_latin_original {
        word.text = word
            .text
            .chars()
            .map(|c| {
                if c.is_ascii_digit() || (c.is_alphabetic() && is_latin_letter(c)) {
                    c
                } else {
                    MIXED_SCRIPT_WILDCARD
                }
            })
            .collect();
    }
    word
}

/// Appends the normalized form of `c` to `out` (step 1): nothing for a character that is
/// dropped ([`is_dropped`]), otherwise its compatibility decomposition with look-alike letters folded (step 1a),
/// lowercased, without combining marks and dropped characters. A combining mark
/// alone produces nothing. For each appended character, `latin` records whether the decomposed
/// character it came from was a Latin letter before the fold, so [`finish_word`] can decide the
/// mixed-script wildcard from the original word.
fn normalize_char(c: char, out: &mut Vec<char>, latin: &mut Vec<bool>) {
    if is_dropped(c) {
        return;
    }
    decompose_compatible(c, |d| {
        if let Some(folded) = skeleton_letter(d) {
            out.push(folded);
            latin.push(is_latin_letter(d));
            return;
        }
        for lower in d.to_lowercase() {
            if is_combining_mark(lower) || is_dropped(lower) {
                continue;
            }
            // The lowercased form can be the folded one when only it is in the table (the
            // match is case-insensitive, so a case pair folds together).
            out.push(skeleton_letter(lower).unwrap_or(lower));
            latin.push(is_latin_letter(d) || is_latin_letter(lower));
        }
    });
}

/// Whether `c` ends a sentence or question in the normalized text (step 5, ADR 0005 §7):
/// `?`, `!`, `.`, `;`, `:`, or a line break. Asked only of normalized output characters, so a
/// fullwidth `？`, which step 1 folds to `?`, counts.
fn is_terminator(c: char) -> bool {
    matches!(
        c,
        '?' | '!' | '.' | ';' | ':' | '\n' | '\r' | '\u{2028}' | '\u{2029}'
    )
}

/// The words of `text`, in order (steps 1 and 2), every dropped character joining its word.
pub fn words(text: &str) -> Vec<Word> {
    read(text, |_| false)
}

/// Every way to read `text` (step 2a), [`words`] first. A caller that looks for a phrase looks
/// in each of them.
pub fn readings(text: &str) -> Vec<Vec<Word>> {
    let mut readings = vec![words(text)];
    if text.chars().any(is_boundary_too) {
        for boundary in [is_boundary_too as fn(char) -> bool, is_visible_format] {
            let reading = read(text, boundary);
            if !readings.contains(&reading) {
                readings.push(reading);
            }
        }
    }
    readings
}

/// The words of `text` with the characters `boundary` accepts read as a space.
fn read(text: &str, boundary: fn(char) -> bool) -> Vec<Word> {
    scan(text, boundary, |_| false)
        .into_iter()
        .map(|piece| finish_word(piece.word, piece.has_latin))
        .collect()
}

/// Whether `c` is a soft character (step 2b): dropped inside a word, and able to stand
/// between two words.
fn is_soft(c: char) -> bool {
    is_boundary_too(c) || c == '\u{200B}'
}

/// A run of alphanumeric output characters that no soft character splits.
struct Piece {
    /// The run and where it is; its text is not finished ([`finish_word`]), because the
    /// look-alike rules depend on the whole word the piece is part of.
    word: Word,
    /// Whether the run held a Latin letter in the original text, before the fold.
    has_latin: bool,
    /// Whether only soft characters separate the piece from the next, so that both can be
    /// read as one word.
    soft_after: bool,
}

/// The pieces of `text` (steps 1 and 2): `boundary` characters are read as a space, and the
/// text is also split at `soft` characters.
fn scan(text: &str, boundary: fn(char) -> bool, soft: fn(char) -> bool) -> Vec<Piece> {
    let mut pieces: Vec<Piece> = Vec::new();
    // The piece being built, if the last output character was alphanumeric.
    let mut current: Option<Piece> = None;
    // Set when a soft character ended the last piece and nothing has separated it since:
    // where the piece ends if no other piece joins it, past the characters that do not show.
    let mut tail: Option<(usize, usize)> = None;
    let mut utf16 = 0;
    let mut normalized = Vec::with_capacity(4);
    let mut latin = Vec::with_capacity(4);
    for (byte, c) in text.char_indices() {
        let start_utf16 = utf16;
        utf16 += c.len_utf16();
        let end_byte = byte + c.len_utf8();
        normalized.clear();
        latin.clear();
        if soft(c) {
            if let Some(piece) = current.take() {
                pieces.push(piece);
                tail = Some((utf16, end_byte));
            } else if tail.is_some() {
                tail = Some((utf16, end_byte));
            }
            continue;
        }
        if boundary(c) {
            normalized.push(' ');
            latin.push(false);
        } else {
            normalize_char(c, &mut normalized, &mut latin);
        }
        if normalized.is_empty() {
            // A combining mark or a dropped character belongs to the word it is in,
            // and does not split it.
            if let Some(piece) = current.as_mut() {
                piece.word.end_utf16 = utf16;
                piece.word.end_byte = end_byte;
            } else if tail.is_some() {
                tail = Some((utf16, end_byte));
            }
            continue;
        }
        for (&n, &is_latin) in normalized.iter().zip(&latin) {
            if n.is_alphanumeric() {
                if tail.take().is_some()
                    && let Some(last) = pieces.last_mut()
                {
                    last.soft_after = true;
                }
                let piece = current.get_or_insert_with(|| Piece {
                    word: Word {
                        text: String::new(),
                        start_utf16,
                        end_utf16: utf16,
                        start_byte: byte,
                        end_byte,
                        terminator_after: false,
                    },
                    has_latin: false,
                    soft_after: false,
                });
                piece.has_latin |= is_latin;
                piece.word.text.push(n);
                piece.word.end_utf16 = utf16;
                piece.word.end_byte = end_byte;
            } else {
                if let Some(piece) = current.take() {
                    pieces.push(piece);
                }
                end_at(&mut pieces, tail.take());
                // Step 5: a terminator in the normalized text closes the sentence or
                // question before the next word, whatever punctuation stands between
                // the word and it.
                if is_terminator(n)
                    && let Some(last) = pieces.last_mut()
                {
                    last.word.terminator_after = true;
                }
            }
        }
    }
    if let Some(piece) = current.take() {
        pieces.push(piece);
    }
    end_at(&mut pieces, tail);
    pieces
}

/// Moves the end of the last piece to `tail`, when there is one.
fn end_at(pieces: &mut [Piece], tail: Option<(usize, usize)>) {
    if let (Some((utf16, byte)), Some(last)) = (tail, pieces.last_mut()) {
        last.word.end_utf16 = utf16;
        last.word.end_byte = byte;
    }
}

/// A text as the job guardrail searches it (step 2b): pieces that each soft character can
/// join or separate. The search does not list the readings, whose number doubles with each
/// soft character: it joins the pieces a phrase word needs, so its work grows with the text.
pub(crate) struct Pieces<'p> {
    pieces: Vec<Piece>,
    /// For each piece made only of numeric characters, the first and last piece of the run
    /// of such pieces that can be read as one number.
    numbers: Vec<Option<(usize, usize)>>,
    /// For the tokens after a `{number}` (by phrase and token) and a run of numbers (by its
    /// first piece): the furthest match of those tokens from each place after the number.
    after_number: HashMap<(*const PhraseToken, usize, usize), Vec<Option<usize>>>,
    /// The phrases' lifetime: their addresses key `after_number`.
    phrases: PhantomData<&'p PhraseToken>,
    /// The pieces and places looked at, which a test bounds.
    work: usize,
}

impl<'p> Pieces<'p> {
    pub(crate) fn new(text: &str) -> Self {
        let pieces = scan(text, |_| false, is_soft);
        let numeric: Vec<bool> = pieces
            .iter()
            .map(|p| PhraseToken::Number.matches(&p.word.text))
            .collect();
        let mut numbers = vec![None; pieces.len()];
        let mut first = 0;
        while first < pieces.len() {
            let mut last = first;
            if numeric[first] {
                while pieces[last].soft_after && numeric.get(last + 1) == Some(&true) {
                    last += 1;
                }
                numbers[first..=last].fill(Some((first, last)));
            }
            first = last + 1;
        }
        Self {
            pieces,
            numbers,
            after_number: HashMap::new(),
            phrases: PhantomData,
            work: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.pieces.len()
    }

    pub(crate) fn work(&self) -> usize {
        self.work
    }

    /// The words that can start at the piece `at`: that piece, and it joined with those
    /// after it while the word has at most `max_chars` characters.
    pub(crate) fn words_from(&mut self, at: usize, max_chars: usize) -> Vec<String> {
        let mut words = Vec::new();
        let mut chars = 0;
        for last in at..self.pieces.len() {
            self.work += 1;
            chars += self.pieces[last].word.text.chars().count();
            if last > at && chars > max_chars {
                break;
            }
            words.push(self.joined(at, last).text);
            if !self.pieces[last].soft_after {
                break;
            }
        }
        words
    }

    /// The word the pieces `first` to `last` are when read as one.
    fn joined(&self, first: usize, last: usize) -> Word {
        let run = &self.pieces[first..=last];
        let word = Word {
            text: run.iter().map(|p| p.word.text.as_str()).collect(),
            end_utf16: self.pieces[last].word.end_utf16,
            end_byte: self.pieces[last].word.end_byte,
            terminator_after: self.pieces[last].word.terminator_after,
            ..self.pieces[first].word
        };
        finish_word(word, run.iter().any(|p| p.has_latin))
    }

    /// The longest match of `tokens` that starts at the piece `at`, as the words it covers
    /// from the first to the last. `{number}` and `{end}` mean what they do in [`matches_at`].
    pub(crate) fn matched(&mut self, tokens: &'p [PhraseToken], at: usize) -> Option<(Word, Word)> {
        let (word_tokens, anchored) = match tokens.last() {
            Some(PhraseToken::End) => (&tokens[..tokens.len() - 1], true),
            _ => (tokens, false),
        };
        if word_tokens.is_empty() || at >= self.pieces.len() {
            return None;
        }
        let end = self.match_from(word_tokens, anchored, 0, at)?;
        Some((
            self.pieces[at].word.clone(),
            self.pieces[end - 1].word.clone(),
        ))
    }

    /// Matches `tokens[token..]` from the piece `at`: the furthest piece a match ends before.
    fn match_from(
        &mut self,
        tokens: &'p [PhraseToken],
        anchored: bool,
        token: usize,
        at: usize,
    ) -> Option<usize> {
        self.work += 1;
        let Some(next) = tokens.get(token) else {
            let ends = at == self.pieces.len() || self.pieces[at - 1].word.terminator_after;
            return (!anchored || ends).then_some(at);
        };
        match next {
            PhraseToken::Word(expected) => {
                let length = expected.chars().count();
                let mut chars = 0;
                let mut last = at;
                loop {
                    self.work += 1;
                    chars += self.pieces.get(last)?.word.text.chars().count();
                    if chars >= length || !self.pieces[last].soft_after {
                        break;
                    }
                    last += 1;
                }
                if chars != length || !next.matches(&self.joined(at, last).text) {
                    return None;
                }
                self.match_from(tokens, anchored, token + 1, last + 1)
            }
            PhraseToken::Number => {
                let (first, last) = (*self.numbers.get(at)?)?;
                let key = (tokens.as_ptr(), token, first);
                if !self.after_number.contains_key(&key) {
                    let mut furthest = None;
                    let mut from = vec![None; last - first + 1];
                    for place in (first + 1..=last + 1).rev() {
                        furthest =
                            furthest.max(self.match_from(tokens, anchored, token + 1, place));
                        from[place - first - 1] = furthest;
                    }
                    self.after_number.insert(key, from);
                }
                self.after_number[&key][at - first]
            }
            PhraseToken::End => None,
        }
    }
}

/// The tokens of a phrase (steps 3 to 5): its words, normalized like a checked text, with
/// `{number}` as [`PhraseToken::Number`] and `{end}` as [`PhraseToken::End`], in the order
/// written. Empty only when the phrase has no word, number or end token.
pub fn phrase_tokens(phrase: &str) -> Vec<PhraseToken> {
    let mut tokens = Vec::new();
    let mut rest = phrase;
    loop {
        let (at, token, placeholder) =
            match (rest.find(NUMBER_PLACEHOLDER), rest.find(END_PLACEHOLDER)) {
                (Some(number), Some(end)) if end < number => {
                    (end, PhraseToken::End, END_PLACEHOLDER)
                }
                (Some(number), _) => (number, PhraseToken::Number, NUMBER_PLACEHOLDER),
                (None, Some(end)) => (end, PhraseToken::End, END_PLACEHOLDER),
                (None, None) => {
                    tokens.extend(words(rest).into_iter().map(|w| PhraseToken::Word(w.text)));
                    break;
                }
            };
        tokens.extend(
            words(&rest[..at])
                .into_iter()
                .map(|w| PhraseToken::Word(w.text)),
        );
        tokens.push(token);
        rest = &rest[at + placeholder.len()..];
    }
    tokens
}

/// The number of tokens of `tokens` that match a word (`{end}` matches none).
pub fn word_token_count(tokens: &[PhraseToken]) -> usize {
    tokens
        .iter()
        .filter(|token| !matches!(token, PhraseToken::End))
        .count()
}

/// Whether `tokens` match the words of `words` starting at `at`. A trailing `{end}` matches
/// no word and adds the condition of step 5; an `{end}` anywhere else never matches.
pub fn matches_at(tokens: &[PhraseToken], words: &[Word], at: usize) -> bool {
    let (word_tokens, anchored) = match tokens.last() {
        Some(PhraseToken::End) => (&tokens[..tokens.len() - 1], true),
        _ => (tokens, false),
    };
    if word_tokens.is_empty() || word_tokens.iter().any(|t| matches!(t, PhraseToken::End)) {
        return false;
    }
    let Some(run) = words.get(at..at + word_tokens.len()) else {
        return false;
    };
    if !word_tokens
        .iter()
        .zip(run)
        .all(|(token, word)| token.matches(&word.text))
    {
        return false;
    }
    if !anchored {
        return true;
    }
    let last = at + word_tokens.len() - 1;
    last + 1 == words.len() || words[last].terminator_after
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(text: &str) -> Vec<String> {
        words(text).into_iter().map(|w| w.text).collect()
    }

    fn find(phrase: &str, text: &str) -> Vec<(usize, usize)> {
        let tokens = phrase_tokens(phrase);
        let word_count = tokens
            .iter()
            .filter(|t| !matches!(t, PhraseToken::End))
            .count();
        let words = words(text);
        (0..words.len())
            .filter(|&at| matches_at(&tokens, &words, at))
            .map(|at| (words[at].start_utf16, words[at + word_count - 1].end_utf16))
            .collect()
    }

    #[test]
    fn words_are_lowercase_runs_of_letters_and_digits_without_accents() {
        assert_eq!(texts("Men-only, PLEASE!"), ["men", "only", "please"]);
        assert_eq!(
            texts("Crème brûlée: 30 orders"),
            ["creme", "brulee", "30", "orders"]
        );
        assert_eq!(texts("  "), Vec::<String>::new());
        assert_eq!(texts("U.S. citizen"), ["u", "s", "citizen"]);
        assert_eq!(texts("ÉCLAIR"), ["eclair"]);
    }

    #[test]
    fn precomposed_and_decomposed_accents_match_the_same_words() {
        let precomposed = "façade piñata";
        let decomposed = "fac\u{327}ade pin\u{303}ata";
        assert_eq!(texts(precomposed), texts(decomposed));
        assert_eq!(texts(decomposed), ["facade", "pinata"]);
    }

    #[test]
    fn offsets_are_utf16_and_cover_trailing_combining_marks() {
        let text = "a 😀 cafe\u{301} x";
        let words = words(text);
        assert_eq!(words[0].start_utf16, 0);
        // The emoji takes two UTF-16 code units and is not a word.
        assert_eq!(words[1].text, "cafe");
        assert_eq!(words[1].start_utf16, 5);
        assert_eq!(words[1].end_utf16, 10);
        assert_eq!(&text[words[1].start_byte..words[1].end_byte], "cafe\u{301}");
    }

    #[test]
    fn phrases_match_whole_words_only() {
        assert_eq!(find("men only", "Women only"), []);
        assert_eq!(find("men only", "men-only roles"), [(0, 8)]);
        assert_eq!(find("men only", "For MEN, only."), [(4, 13)]);
        assert_eq!(find("young", "youngest"), []);
    }

    #[test]
    fn the_number_placeholder_matches_any_whole_number() {
        assert_eq!(find("under {number}", "applicants under 35"), [(11, 19)]);
        assert_eq!(find("under {number}", "under 1234"), [(0, 10)]);
        assert_eq!(find("under {number}", "under thirty"), []);
        assert_eq!(find("under {number}", "under 3a"), []);
        assert_eq!(
            phrase_tokens("naïve café of {number} years"),
            [
                PhraseToken::Word("naive".into()),
                PhraseToken::Word("cafe".into()),
                PhraseToken::Word("of".into()),
                PhraseToken::Number,
                PhraseToken::Word("years".into()),
            ]
        );
    }

    #[test]
    fn a_phrase_matches_with_and_without_its_accents() {
        assert_eq!(find("crème brûlée", "Order a CREME brulee"), [(8, 20)]);
        assert_eq!(find("résumé review", "resume review"), [(0, 13)]);
        assert_eq!(find("resume review", "résumé review"), [(0, 13)]);
        assert_eq!(find("naïve", "NAIVE"), [(0, 5)]);
    }

    /// Every default-ignorable code point named in [`is_default_ignorable`], one per range end.
    const IGNORABLES: [char; 30] = [
        '\u{00AD}',
        '\u{034F}',
        '\u{061C}',
        '\u{115F}',
        '\u{1160}',
        '\u{17B4}',
        '\u{17B5}',
        '\u{180B}',
        '\u{180F}',
        '\u{200B}',
        '\u{200C}',
        '\u{200D}',
        '\u{200F}',
        '\u{202A}',
        '\u{202E}',
        '\u{2060}',
        '\u{206F}',
        '\u{3164}',
        '\u{FE00}',
        '\u{FE0F}',
        '\u{FEFF}',
        '\u{FFA0}',
        '\u{1BCA0}',
        '\u{1BCA3}',
        '\u{1D173}',
        '\u{1D17A}',
        '\u{E0000}',
        '\u{E0001}',
        '\u{E007F}',
        '\u{E0FFF}',
    ];

    #[test]
    fn default_ignorable_code_points_join_the_word_they_are_in() {
        for c in IGNORABLES {
            assert!(is_default_ignorable(c), "{c:?}");
            assert_eq!(texts(&format!("m{c}en only")), ["men", "only"], "{c:?}");
            let end = 8 + 2 * c.len_utf16();
            assert_eq!(
                find("men only", &format!("m{c}en o{c}nly")),
                [(0, end)],
                "{c:?}"
            );
            assert_eq!(texts(&format!("{c}")), Vec::<String>::new(), "{c:?}");
        }
        for c in ['a', ' ', '-', '\u{301}', '\u{2028}', '\u{205F}'] {
            assert!(!is_default_ignorable(c), "{c:?}");
        }
    }

    #[test]
    fn controls_and_format_characters_join_the_word_they_are_in() {
        for c in [
            '\0',
            '\u{1}',
            '\u{8}',
            '\u{E}',
            '\u{1F}',
            '\u{7F}',
            '\u{80}',
            '\u{9F}',
            '\u{600}',
            '\u{6DD}',
            '\u{FFF0}',
            '\u{FFF8}',
            '\u{FFF9}',
            '\u{FFFB}',
            '\u{13430}',
        ] {
            assert_eq!(texts(&format!("m{c}en only")), ["men", "only"], "{c:?}");
            let end = 8 + 2 * c.len_utf16();
            assert_eq!(
                find("men only", &format!("m{c}en o{c}nly")),
                [(0, end)],
                "{c:?}"
            );
        }
    }

    #[test]
    fn white_space_controls_still_separate_words() {
        for c in ['\t', '\n', '\r', '\u{B}', '\u{C}', '\u{85}'] {
            assert_eq!(texts(&format!("men{c}only")), ["men", "only"], "{c:?}");
        }
    }

    #[test]
    fn offsets_cover_the_invisible_characters_inside_a_match() {
        // U+00AD is one UTF-16 code unit; U+E0041 (a tag) is two.
        let text = "x m\u{AD}en o\u{E0041}nly y";
        let words = words(text);
        assert_eq!(words[1].text, "men");
        assert_eq!((words[1].start_utf16, words[1].end_utf16), (2, 6));
        assert_eq!(&text[words[1].start_byte..words[1].end_byte], "m\u{AD}en");
        assert_eq!(words[2].text, "only");
        assert_eq!((words[2].start_utf16, words[2].end_utf16), (7, 13));
        assert_eq!(
            &text[words[2].start_byte..words[2].end_byte],
            "o\u{E0041}nly"
        );
        assert_eq!(find("men only", text), [(2, 13)]);
    }

    #[test]
    fn a_space_still_separates_words() {
        for space in [
            " ",
            "\u{A0}",
            "\u{2003}",
            "\u{3000}",
            "\n",
            "\t",
            "\u{200B} ",
        ] {
            assert_eq!(
                texts(&format!("men{space}only")),
                ["men", "only"],
                "{space:?}"
            );
        }
        assert_eq!(find("men only", "menonly"), []);
        assert_eq!(find("men only", "men\u{200B}only"), []);
    }

    #[test]
    fn compatibility_forms_fold_to_their_plain_letters_and_digits() {
        // Fullwidth, mathematical bold, and a ligature.
        assert_eq!(texts("\u{FF2D}\u{FF45}\u{FF4E}"), ["men"]);
        assert_eq!(texts("\u{1D426}\u{1D41E}\u{1D427}"), ["men"]);
        assert_eq!(texts("\u{FB01}ne"), ["fine"]);
        assert_eq!(find("under {number}", "UNDER \u{FF13}\u{FF15}"), [(0, 8)]);
    }

    #[test]
    fn the_number_placeholder_matches_the_digits_of_every_script() {
        // Arabic-Indic, extended Arabic-Indic, Devanagari, and mathematical digits.
        for number in [
            "\u{663}\u{665}",
            "\u{6F3}\u{6F5}",
            "\u{969}\u{96B}",
            "\u{1D7D1}\u{1D7D3}",
        ] {
            assert_eq!(
                find("under {number}", &format!("under {number}")).len(),
                1,
                "{number:?}"
            );
        }
        assert_eq!(find("under {number}", "under \u{663}a"), []);
    }

    #[test]
    fn look_alike_letters_fold_to_their_latin_letters() {
        // Cyrillic small letter ie (U+0435) for e, Cyrillic o (U+043E) and Greek omicron
        // (U+03BF) for o, Cyrillic a (U+0430) and Greek alpha (U+03B1) for a, Cyrillic er
        // (U+0440) and Greek rho (U+03C1) for p, Armenian oh (U+0585) for o, and the
        // Cherokee letter GV (U+13AC), whose glyph is a Latin E.
        assert_eq!(texts("M\u{0435}n only"), ["men", "only"]);
        assert_eq!(find("men only", "M\u{0435}n only"), [(0, 8)]);
        assert_eq!(find("men only", "Men \u{043E}nly"), [(0, 8)]);
        assert_eq!(find("men only", "Men \u{03BF}nly"), [(0, 8)]);
        assert_eq!(find("men only", "Men \u{0585}nly"), [(0, 8)]);
        assert_eq!(find("men only", "m\u{13AC}n only"), [(0, 8)]);
        assert_eq!(
            find("applicants under {number}", "\u{0430}pplicants under 35"),
            [(0, 19)]
        );
        assert_eq!(
            find("applicants under {number}", "\u{03B1}pplicants under 35"),
            [(0, 19)]
        );
        assert_eq!(texts("pr\u{0435}gnant"), ["pregnant"]);
        assert_eq!(texts("\u{03C1}regnant"), ["pregnant"]);
        assert_eq!(texts("\u{0420}regnant"), ["pregnant"]);
        // Cyrillic ka (U+043A) and te (U+0442), whose skeletons are the Latin small capitals
        // for k and t, fold to k and t.
        assert_eq!(texts("\u{043A}nockout"), ["knockout"]);
        assert_eq!(texts("tes\u{0442}"), ["test"]);
        // Cyrillic em (U+043C) folds to m, and a whole word in Coptic letters (U+2C99
        // U+2C89 U+2C9B) folds to the word it looks like.
        assert_eq!(texts("\u{043C}en only"), ["men", "only"]);
        assert_eq!(find("men only", "\u{2C99}\u{2C89}\u{2C9B} only"), [(0, 8)]);
        // ASCII digits that look like letters fold only in a word that has a letter, so a
        // number is still a number.
        assert_eq!(find("men only", "Men 0nly"), [(0, 8)]);
        assert_eq!(find("no pregnant", "n0 pregnant"), [(0, 11)]);
        assert_eq!(texts("under 30 orders"), ["under", "30", "orders"]);
        assert_eq!(find("under {number}", "under 30"), [(0, 8)]);
    }

    #[test]
    fn an_unmapped_non_latin_letter_in_a_mixed_script_word_matches_any_one_letter() {
        // Cyrillic zhe (U+0436) has no Latin skeleton in the table. In a word that also has
        // Latin letters it stands for whichever letter the phrase has in its place.
        assert_eq!(texts("m\u{0436}n only"), ["m\u{FFFD}n", "only"]);
        assert_eq!(find("men only", "m\u{0436}n only"), [(0, 8)]);
        assert_eq!(find("men only", "m\u{0436}n \u{0436}nly"), [(0, 8)]);
        // The same letter alone in a word, with no Latin letter in it, is not folded.
        assert_eq!(texts("\u{0436}"), ["\u{0436}"]);
        assert_eq!(find("men only", "\u{0436} only"), []);
    }

    #[test]
    fn a_digit_of_another_script_in_a_mixed_script_word_matches_any_one_letter() {
        // Bengali digit zero (U+09E6) for the o of "only": the word has Latin letters, so
        // the digit stands for whichever letter the phrase has in its place.
        assert_eq!(texts("Men \u{09E6}nly"), ["men", "\u{FFFD}nly"]);
        assert_eq!(find("men only", "Men \u{09E6}nly"), [(0, 8)]);
        assert_eq!(find("men only", "M\u{09E6}n only"), [(0, 8)]);
        // An ASCII digit past `1` is no letter's look-alike: it stays a digit.
        assert_eq!(texts("m3n only"), ["m3n", "only"]);
        assert_eq!(find("men only", "m3n only"), []);
        // A word of digits only, of whatever script, is unchanged, so `{number}` matches it.
        assert_eq!(
            texts("under \u{09E9}\u{09EB}"),
            ["under", "\u{09E9}\u{09EB}"]
        );
        assert_eq!(find("under {number}", "under \u{09E9}\u{09EB}"), [(0, 8)]);
        assert_eq!(
            find("under {number} years old", "under \u{663}\u{665} years old"),
            [(0, 18)]
        );
    }

    #[test]
    fn capital_look_alikes_of_i_fold_to_i() {
        // Capital Cyrillic i (U+0406) and capital Greek iota (U+0399) fold to `i`, as their
        // lowercase forms do.
        assert_eq!(texts("NO K\u{0406}DS"), ["no", "kids"]);
        assert_eq!(texts("G\u{0406}RLS ONLY"), ["girls", "only"]);
        assert_eq!(texts("AGE L\u{0406}M\u{0406}T 35"), ["age", "limit", "35"]);
        assert_eq!(texts("G\u{0399}RLS ONLY"), ["girls", "only"]);
        assert_eq!(find("no kids", "NO K\u{0406}DS"), [(0, 7)]);
        assert_eq!(find("girls only", "G\u{0399}RLS ONLY").len(), 1);
        assert_eq!(
            find("age limit {number}", "AGE L\u{0406}M\u{0406}T 35"),
            [(0, 12)]
        );
    }

    #[test]
    fn a_word_with_no_latin_letter_in_the_original_text_gets_no_wildcard() {
        // A wholly Cyrillic word in which one letter folds to Latin is not a mixed-script
        // word: its letters the fold does not cover stay as they are, so `Вход` (capital Ve,
        // kha, o, de) is `bxo` plus de, and `офис` keeps fe and i.
        assert_eq!(texts("\u{0412}\u{0445}\u{043E}\u{0434}"), ["bxo\u{0434}"]);
        assert_eq!(
            texts("\u{043E}\u{0444}\u{0438}\u{0441}"),
            ["o\u{0444}\u{0438}c"]
        );
        // The iotified e (U+0451) decomposes to the Cyrillic e and a combining diaeresis, so
        // it folds to `e`; de and the hard sign stay as they are.
        assert_eq!(
            texts("\u{041F}\u{043E}\u{0434}\u{044A}\u{0451}\u{043C}"),
            ["no\u{0434}\u{044A}em"]
        );
        // The same holds for a wholly Greek and a wholly Ukrainian word.
        assert_eq!(
            texts("\u{03BB}\u{03BF}\u{03B3}\u{03BF}\u{03C2}"),
            ["\u{03BB}oyoc"]
        );
        assert_eq!(
            texts("\u{043F}\u{0440}\u{043E}\u{0441}\u{0438}\u{043C}\u{043E}"),
            ["npoc\u{0438}mo"]
        );
        // A word that does hold a Latin letter in the original text still gets the wildcard
        // for a letter the fold does not cover.
        assert_eq!(texts("m\u{0436}n only"), ["m\u{FFFD}n", "only"]);
        assert_eq!(find("men only", "m\u{0436}n only"), [(0, 8)]);
    }

    #[test]
    fn a_phrase_without_words_has_no_tokens() {
        assert!(phrase_tokens(" - , ").is_empty());
        assert_eq!(phrase_tokens("{number}"), [PhraseToken::Number]);
    }

    #[test]
    fn the_end_anchor_matches_only_at_a_terminator_or_the_end_of_the_field() {
        assert_eq!(
            phrase_tokens("are you a parent {end}"),
            [
                PhraseToken::Word("are".into()),
                PhraseToken::Word("you".into()),
                PhraseToken::Word("a".into()),
                PhraseToken::Word("parent".into()),
                PhraseToken::End,
            ]
        );
        // The question ends there: the terminator is not part of the match.
        assert_eq!(
            find("are you a parent {end}", "Are you a parent?"),
            [(0, 16)]
        );
        assert_eq!(
            find("are you a parent {end}", "Are you a parent"),
            [(0, 16)]
        );
        assert_eq!(
            find(
                "are you a parent {end}",
                "Are you a parent? Answer yes or no."
            ),
            [(0, 16)]
        );
        for terminator in [
            "?", "!", ".", ";", ":", "\n", "\r\n", "\u{2028}", "\u{2029}",
        ] {
            assert_eq!(
                find(
                    "are you a parent {end}",
                    &format!("Are you a parent{terminator} Answer yes or no.")
                ),
                [(0, 16)],
                "{terminator:?}"
            );
        }
        // A fullwidth question mark folds to `?` under step 1 (ADR 0005 section 7).
        assert_eq!(
            find(
                "are you a parent {end}",
                "Are you a parent\u{FF1F} Answer yes or no."
            ),
            [(0, 16)]
        );
        // Punctuation with no letter or digit before the terminator does not stop the match.
        assert_eq!(
            find(
                "are you a parent {end}",
                "(Are you a parent - ?) Answer yes or no."
            ),
            [(1, 17)]
        );
        // A lawful continuation, a hyphenated continuation, and a word split by an
        // apostrophe each stop the match (ADR 0005 section 4, step 2).
        assert_eq!(
            find(
                "are you a parent {end}",
                "Are you a parent liaison with school experience?"
            ),
            []
        );
        assert_eq!(
            find(
                "are you a parent {end}",
                "Are you a parent-teacher association member?"
            ),
            []
        );
        assert_eq!(
            find(
                "do you have children {end}",
                "Do you have children's education product experience?"
            ),
            []
        );
        assert_eq!(
            find("do you have children {end}", "Do you have children?"),
            [(0, 20)]
        );
        // Without `{end}` the same continuations still match.
        assert_eq!(
            find(
                "are you a parent",
                "Are you a parent liaison with school experience?"
            ),
            [(0, 16)]
        );
    }

    #[test]
    fn the_end_anchor_after_a_number_matches_only_at_the_end() {
        assert_eq!(
            find("are you over {number} {end}", "Are you over 40?"),
            [(0, 15)]
        );
        assert_eq!(
            find(
                "are you over {number} {end}",
                "Are you over 40 years of experience?"
            ),
            []
        );
    }
}
