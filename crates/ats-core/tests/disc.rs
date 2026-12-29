//! The DISC instrument, the properties of its calculator, and the reference sheet (spec §6.3).

use ats_core::assessments::disc::{
    AnswerError, BLOCK_COUNT, BlockAnswer, Dimension, DiscVector, INSTRUMENT_V1, NormalizeError,
    calculate, distance, normalize,
};
use proptest::prelude::*;
use std::collections::HashSet;

/// Each block takes any of its 12 ordered pairs of different statements.
fn picks() -> impl Strategy<Value = Vec<(usize, usize)>> {
    let pair = (0..4usize, 1..4usize).prop_map(|(most, step)| (most, (most + step) % 4));
    proptest::collection::vec(pair, BLOCK_COUNT)
}

fn answers(picks: &[(usize, usize)]) -> [BlockAnswer; BLOCK_COUNT] {
    std::array::from_fn(|n| {
        let block = &INSTRUMENT_V1.blocks[n];
        let (most, least) = picks[n];
        INSTRUMENT_V1
            .answer(
                block.id,
                block.statement_ids[most],
                block.statement_ids[least],
            )
            .expect("a valid pair")
    })
}

fn values(v: DiscVector) -> [u32; 4] {
    [v.d, v.i, v.s, v.c].map(u32::from)
}

/// `p_X` within one hundredth of the exact share `10,000 * w_X / sum`.
fn assert_shares(vector: DiscVector, weights: [u32; 4]) {
    let sum: i64 = weights.iter().map(|&w| i64::from(w)).sum();
    assert_eq!(values(vector).iter().sum::<u32>(), 10_000);
    for (p, w) in values(vector).into_iter().zip(weights) {
        assert!(p <= 10_000);
        assert!((sum * i64::from(p) - 10_000 * i64::from(w)).abs() < sum);
    }
}

fn weights() -> impl Strategy<Value = [u32; 4]> {
    // Small values make ties and zeros common.
    let weight = prop_oneof![0..=4u32, 0..=10_000u32];
    proptest::array::uniform4(weight).prop_filter("a positive sum", |w| w != &[0; 4])
}

proptest! {
    #[test]
    fn calculate_gives_the_shares_of_the_shifted_scores(picks in picks()) {
        let answers = answers(&picks);
        let mut shifted = [24i32; 4];
        for (n, &(most, least)) in picks.iter().enumerate() {
            let dimensions = INSTRUMENT_V1.blocks[n].dimensions;
            shifted[dimensions[most] as usize] += 1;
            shifted[dimensions[least] as usize] -= 1;
        }
        prop_assert_eq!(shifted.iter().sum::<i32>(), 96);
        let vector = calculate(&answers);
        assert_shares(vector, shifted.map(|s| s as u32));
        prop_assert_eq!(vector, calculate(&answers));
    }

    #[test]
    fn normalize_gives_shares_and_keeps_a_normalized_vector(weights in weights()) {
        let vector = normalize(weights).expect("valid weights");
        assert_shares(vector, weights);
        prop_assert_eq!(Ok(vector), normalize(weights));
        prop_assert_eq!(Ok(vector), normalize(values(vector)));
    }

    #[test]
    fn distance_is_a_rounded_euclidean_distance(a in weights(), b in weights()) {
        let a = normalize(a).expect("valid weights");
        let b = normalize(b).expect("valid weights");
        let m = u64::from(distance(a, b));
        prop_assert_eq!(m, u64::from(distance(b, a)));
        prop_assert_eq!(m == 0, a == b);
        prop_assert!(m <= 14_143);
        let squares: u64 = values(a)
            .into_iter()
            .zip(values(b))
            .map(|(x, y)| u64::from(x.abs_diff(y)).pow(2))
            .sum();
        // m - 0.5 <= sqrt(squares) < m + 0.5
        prop_assert!(4 * squares < (2 * m + 1).pow(2));
        prop_assert!(m == 0 || 4 * squares >= (2 * m - 1).pow(2));
    }
}

#[test]
fn the_largest_distance_is_between_two_corners() {
    let d = normalize([1, 0, 0, 0]).expect("valid weights");
    let i = normalize([0, 1, 0, 0]).expect("valid weights");
    assert_eq!(distance(d, i), 14_142);
}

#[test]
fn normalize_refuses_large_and_empty_weights() {
    assert_eq!(normalize([0; 4]), Err(NormalizeError::ZeroSum));
    assert_eq!(
        normalize([10_001, 0, 0, 0]),
        Err(NormalizeError::WeightTooLarge)
    );
}

#[test]
fn an_answer_takes_two_different_statements_of_its_block() {
    let answer = |block, most, least| INSTRUMENT_V1.answer(block, most, least).map(|_| ());
    assert_eq!(answer("b01", "b01s1", "b01s2"), Ok(()));
    assert_eq!(
        answer("b25", "b01s1", "b01s2"),
        Err(AnswerError::UnknownBlock)
    );
    assert_eq!(
        answer("b01", "b02s1", "b01s2"),
        Err(AnswerError::UnknownStatement)
    );
    assert_eq!(
        answer("b01", "b01s1", "b02s2"),
        Err(AnswerError::UnknownStatement)
    );
    assert_eq!(
        answer("b01", "b01s1", "b01s1"),
        Err(AnswerError::SameStatement)
    );
}

#[test]
fn the_instrument_has_24_blocks_with_one_statement_of_each_dimension() {
    assert_eq!(INSTRUMENT_V1.id, "talvoro-disc-v1");
    let blocks = &INSTRUMENT_V1.blocks;
    assert_eq!(blocks.len(), 24);
    let block_ids: HashSet<_> = blocks.iter().map(|b| b.id).collect();
    let statement_ids: HashSet<_> = blocks.iter().flat_map(|b| b.statement_ids).collect();
    assert_eq!((block_ids.len(), statement_ids.len()), (24, 96));
    for block in blocks {
        for dimension in [Dimension::D, Dimension::I, Dimension::S, Dimension::C] {
            assert!(block.dimensions.contains(&dimension), "{}", block.id);
        }
    }
    for pair in blocks.windows(2) {
        assert_ne!(pair[0].dimensions, pair[1].dimensions, "{}", pair[1].id);
    }
}

#[test]
fn every_statement_has_a_text_in_both_bundles_and_none_names_a_dimension() {
    // Stems of the dimension names, in both languages.
    let named = [
        "dominan",
        "dominân",
        "influen",
        "influên",
        "steadi",
        "steady",
        "estabilidade",
        "estável",
        "conscien",
        "complian",
        "conformidade",
    ];
    let ids: HashSet<_> = INSTRUMENT_V1
        .blocks
        .iter()
        .flat_map(|b| b.statement_ids)
        .collect();
    for bundle in [
        include_str!("../../../frontend/src/locales/en-US.json"),
        include_str!("../../../frontend/src/locales/pt-BR.json"),
    ] {
        let bundle: serde_json::Value = serde_json::from_str(bundle).expect("a JSON bundle");
        let texts = bundle["assessments"]["disc"]["v1"]
            .as_object()
            .expect("the statement texts");
        let keys: HashSet<_> = texts.keys().map(String::as_str).collect();
        assert_eq!(keys, ids);
        for (id, text) in texts {
            let text = text.as_str().expect("a text").to_lowercase();
            assert!(!text.trim().is_empty(), "{id}");
            assert!(
                !named.iter().any(|stem| text.contains(stem)),
                "{id}: {text}"
            );
        }
    }
}

#[test]
fn the_reference_sheet_is_reproduced() {
    let mut sheet =
        csv::Reader::from_reader(include_str!("fixtures/disc_reference_v1.csv").as_bytes());
    let mut rows = 0;
    for record in sheet.records() {
        let record = record.expect("a CSV row");
        let number = |column: usize| record[column].parse::<u32>().expect("a number");
        let answers: Vec<BlockAnswer> = record[1]
            .split(' ')
            .enumerate()
            .map(|(n, pair)| {
                let (most, least) = pair.split_once(':').expect("most:least");
                INSTRUMENT_V1
                    .answer(INSTRUMENT_V1.blocks[n].id, most, least)
                    .expect("a valid answer")
            })
            .collect();
        let answers: [BlockAnswer; BLOCK_COUNT] = answers.try_into().expect("24 answers");
        let ideal = [2, 3, 4, 5].map(number);
        let ideal = normalize(ideal).expect("valid ideal");
        assert_eq!(
            values(ideal),
            [2, 3, 4, 5].map(number),
            "row {}",
            &record[0]
        );
        let vector = calculate(&answers);
        assert_eq!(
            values(vector),
            [6, 7, 8, 9].map(number),
            "row {}",
            &record[0]
        );
        assert_eq!(
            u32::from(distance(vector, ideal)),
            number(10),
            "row {}",
            &record[0]
        );
        rows += 1;
    }
    assert_eq!(rows, 100);
}
