use proptest::prelude::*;
use unicode_normalization::UnicodeNormalization;

use super::*;

/// The normalized form of the spec, computed on the whole text at once.
fn reference(text: &str) -> String {
    let mut out = String::new();
    for char in text.nfkc() {
        if !char.is_whitespace() {
            out.push(char);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out
}

fn resume(quote: &str, start: u32, end: u32) -> Citation {
    Citation::Resume {
        page: 9,
        start,
        end,
        quote: quote.to_owned(),
    }
}

fn verify(text: &str, citation: &Citation) -> Verification {
    let pages = [PageSpan {
        page: 1,
        start: 0,
        end: text.encode_utf16().count() as u32,
    }];
    verify_quote_exists_in_source(
        &Source {
            text,
            page_map: &pages,
        },
        citation,
    )
}

/// The stored quote is the source at the stored UTF-16 span, and normalizes to the model's.
fn check_stored(text: &str, quote: &str, verification: &Verification) {
    let (Verification::Verified(citation) | Verification::Relocated(citation)) = verification
    else {
        panic!("not found: {verification:?}");
    };
    let Citation::Resume {
        start,
        end,
        quote: stored,
        ..
    } = citation
    else {
        panic!("a resume citation");
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let sliced = String::from_utf16(&units[*start as usize..*end as usize]).unwrap();
    assert_eq!(&sliced, stored);
    assert_eq!(reference(stored.trim()), reference(quote.trim()));
}

/// Characters that stress normalization: compatibility forms, combining marks, Hangul jamo,
/// characters outside the BMP and kinds of whitespace.
fn text(max: usize) -> impl Strategy<Value = String> {
    let special = prop::sample::select(vec![
        'a', 'b', 'e', 'é', ' ', '\n', '\t', '\u{a0}', '\u{2003}', '\u{301}', '\u{323}', 'ﬁ', '½',
        '\u{a8}', 'Ａ', 'ᄀ', 'ᅡ', 'ᆨ', 'が', 'ｶ', 'ﾞ', '\u{9c7}', '\u{9be}', '𝔸', '😀', '.',
    ]);
    prop::collection::vec(prop_oneof![4 => special, 1 => any::<char>()], 0..max)
        .prop_map(|chars| chars.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig { max_global_rejects: 1_000_000, ..ProptestConfig::default() })]

    #[test]
    fn segment_normalization_equals_normalizing_the_whole_text(source in text(60)) {
        let units: String = normalize(&source).iter().map(|unit| unit.char).collect();
        prop_assert_eq!(units, reference(&source));
    }

    #[test]
    fn a_quote_that_is_not_in_the_source_is_unverified(
        source in text(60), quote in text(30), start in 0_u32..80, len in 0_u32..80,
    ) {
        let found = verify(&source, &resume(&quote, start, start.saturating_add(len)));
        if reference(&source).contains(&reference(quote.trim())) {
            return Ok(());
        }
        prop_assert!(matches!(found, Verification::Unverified(_)), "{found:?}");
    }

    #[test]
    fn a_quote_of_the_source_is_found_and_stored_from_the_source(
        chars in prop::collection::vec(text(3), 24..60),
        cut in any::<(prop::sample::Index, prop::sample::Index)>(),
        spaces in prop::sample::select(vec![" ", "\n", "  \t ", "\u{a0}"]),
        claim in 0_u32..200, len in 0_u32..200,
    ) {
        let source = chars.concat();
        let units = normalize(&source);
        // A substring of the source that a reader could select: it starts and ends between two
        // segments.
        let firsts: Vec<usize> = (0..units.len()).filter(|&i| units[i].first).collect();
        prop_assume!(!firsts.is_empty());
        let first = firsts[cut.0.index(firsts.len())];
        let lasts: Vec<usize> = (first..units.len()).filter(|&i| units[i].last).collect();
        let last = lasts[cut.1.index(lasts.len())];
        let selected = slice(&source, units[first].start, units[last].end).unwrap();
        // A selection that begins with a mark on a space is not a quote: without the space,
        // the mark belongs to nothing.
        prop_assume!(
            selected.trim_start().nfkd().next().is_some_and(|c| canonical_combining_class(c) == 0)
        );
        // The same words with other whitespace between them.
        let quote = selected.split_whitespace().collect::<Vec<_>>().join(spaces);
        prop_assume!(reference(&quote).chars().count() >= MIN_QUOTE_CHARS);

        let found = verify(&source, &resume(&quote, claim, claim.saturating_add(len)));
        check_stored(&source, &quote, &found);
    }

    #[test]
    fn the_claimed_span_of_a_quote_is_verified(
        before in "[a-z😀 ]{0,20}", quote in "[A-Z][A-Z😀é]{11,30}", after in "[a-z ]{0,20}",
    ) {
        let source = format!("{before} {quote} {after}");
        let start = before.encode_utf16().count() as u32;
        // The surrounding spaces belong to the claimed span.
        let end = start + quote.encode_utf16().count() as u32 + 2;
        let found = verify(&source, &resume(&quote, start, end));
        prop_assert!(matches!(found, Verification::Verified(_)), "{found:?}");
        check_stored(&source, &quote, &found);
    }

    #[test]
    fn one_changed_character_makes_a_quote_unverified(
        quote in "[a-z]{12,40}", at in any::<prop::sample::Index>(),
    ) {
        let mut changed: Vec<char> = quote.chars().collect();
        let index = at.index(changed.len());
        changed[index] = 'Z';
        let changed: String = changed.into_iter().collect();
        let found = verify(&quote, &resume(&changed, 0, 40));
        prop_assert_eq!(found, Verification::Unverified(UnverifiedReason::NotFound));
    }
}

#[test]
fn a_later_occurrence_after_the_claimed_start_is_preferred() {
    let source = "Led the platform team. Led the platform team.";
    let start_of = |claim| match verify(source, &resume("Led the platform team", claim, claim + 5))
    {
        Verification::Relocated(Citation::Resume { start, page, .. }) => (start, page),
        other => panic!("{other:?}"),
    };
    assert_eq!(start_of(10), (23, 1));
    assert_eq!(start_of(40), (0, 1));
}

#[test]
fn the_page_is_the_one_of_the_stored_span() {
    let source = "First page text.\nBuilt payment services.";
    let pages = [(1, 0, 16), (2, 17, 40)].map(|(page, start, end)| PageSpan { page, start, end });
    let found = verify_quote_exists_in_source(
        &Source {
            text: source,
            page_map: &pages,
        },
        &resume("Built payment services", 0, 5),
    );
    assert!(
        matches!(
            found,
            Verification::Relocated(Citation::Resume {
                page: 2,
                start: 17,
                ..
            })
        ),
        "{found:?}"
    );
}

#[test]
fn short_and_transcript_quotes_are_unverified() {
    let source = "Kubernetes and Rust";
    assert_eq!(
        verify(source, &resume("Kubernetes ", 0, 11)),
        Verification::Unverified(UnverifiedReason::TooShort)
    );
    let transcript = Citation::Transcript {
        start_ms: 0,
        end_ms: 1,
        quote: source.to_owned(),
    };
    assert_eq!(
        verify(source, &transcript),
        Verification::Unverified(UnverifiedReason::NoTranscript)
    );
}

#[test]
fn a_claim_is_downgraded_whatever_its_polarity_and_a_contradicted_missing_is_dropped() {
    let source = Source {
        text: "Five years operating Kubernetes clusters.",
        page_map: &[],
    };
    let claim = |polarity, quote: Option<&str>| Claim {
        criterion_id: Uuid::nil(),
        dimension: ExplanationDimension::SkillRelevance,
        polarity,
        statement: "Statement".to_owned(),
        citation: quote.map(|quote| resume(quote, 0, 10)),
    };
    for polarity in [ClaimedPolarity::Supporting, ClaimedPolarity::Contradicting] {
        for quote in [Some("Ten years operating Kubernetes"), None] {
            let item = verify_claim(&source, claim(polarity, quote), 900).unwrap();
            assert_eq!(item.polarity, ExplanationPolarity::Unverified);
            assert_eq!(item.evidence, ExplanationEvidence::Unverified);
            assert!(item.citation.is_none());
        }
    }
    let missing =
        |similarity| verify_claim(&source, claim(ClaimedPolarity::Missing, None), similarity);
    assert!(missing(MISSING_CLAIM_MAX_SIMILARITY).is_none());
    let kept = missing(MISSING_CLAIM_MAX_SIMILARITY - 1).unwrap();
    assert_eq!(kept.polarity, ExplanationPolarity::Missing);
    assert_eq!(kept.evidence, ExplanationEvidence::None);
}
