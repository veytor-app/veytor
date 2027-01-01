//! The DISC instrument `talvoro-disc-v1` and its calculator (spec §6, ADR 0013 §A5).
//!
//! Every value is an integer in hundredths of a percentage point. The statements' texts live in the
//! locale bundles under `assessments.disc.v1.<statement_id>`; only opaque IDs are here.
//!
//! `frontend/src/lib/disc.ts` is a second, independent implementation, and both reproduce
//! `tests/fixtures/disc_reference_v1.csv`. A change of the formula changes the sheet and the
//! instrument version.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use Dimension::{C, D, I, S};

/// The number of blocks of the instrument.
pub const BLOCK_COUNT: usize = 24;

/// The total of the four shares of a vector: 100.00 %.
const WHOLE: u32 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension {
    D,
    I,
    S,
    C,
}

/// Four statements, one of each dimension, in their fixed order.
#[derive(Debug)]
pub struct Block {
    pub id: &'static str,
    pub statement_ids: [&'static str; 4],
    /// The dimension of the statement at the same position.
    pub dimensions: [Dimension; 4],
}

#[derive(Debug)]
pub struct Instrument {
    pub id: &'static str,
    pub blocks: [Block; BLOCK_COUNT],
}

const fn block(
    id: &'static str,
    statement_ids: [&'static str; 4],
    dimensions: [Dimension; 4],
) -> Block {
    Block {
        id,
        statement_ids,
        dimensions,
    }
}

#[rustfmt::skip]
pub const INSTRUMENT_V1: Instrument = Instrument {
    id: "talvoro-disc-v1",
    blocks: [
        block("b01", ["b01s1", "b01s2", "b01s3", "b01s4"], [S, C, D, I]),
        block("b02", ["b02s1", "b02s2", "b02s3", "b02s4"], [C, S, I, D]),
        block("b03", ["b03s1", "b03s2", "b03s3", "b03s4"], [C, I, S, D]),
        block("b04", ["b04s1", "b04s2", "b04s3", "b04s4"], [C, S, D, I]),
        block("b05", ["b05s1", "b05s2", "b05s3", "b05s4"], [D, C, I, S]),
        block("b06", ["b06s1", "b06s2", "b06s3", "b06s4"], [D, S, C, I]),
        block("b07", ["b07s1", "b07s2", "b07s3", "b07s4"], [I, S, D, C]),
        block("b08", ["b08s1", "b08s2", "b08s3", "b08s4"], [S, I, C, D]),
        block("b09", ["b09s1", "b09s2", "b09s3", "b09s4"], [S, D, C, I]),
        block("b10", ["b10s1", "b10s2", "b10s3", "b10s4"], [C, D, I, S]),
        block("b11", ["b11s1", "b11s2", "b11s3", "b11s4"], [I, C, S, D]),
        block("b12", ["b12s1", "b12s2", "b12s3", "b12s4"], [I, D, C, S]),
        block("b13", ["b13s1", "b13s2", "b13s3", "b13s4"], [C, D, S, I]),
        block("b14", ["b14s1", "b14s2", "b14s3", "b14s4"], [D, I, C, S]),
        block("b15", ["b15s1", "b15s2", "b15s3", "b15s4"], [S, I, D, C]),
        block("b16", ["b16s1", "b16s2", "b16s3", "b16s4"], [D, C, S, I]),
        block("b17", ["b17s1", "b17s2", "b17s3", "b17s4"], [D, I, S, C]),
        block("b18", ["b18s1", "b18s2", "b18s3", "b18s4"], [C, I, D, S]),
        block("b19", ["b19s1", "b19s2", "b19s3", "b19s4"], [I, D, S, C]),
        block("b20", ["b20s1", "b20s2", "b20s3", "b20s4"], [S, D, I, C]),
        block("b21", ["b21s1", "b21s2", "b21s3", "b21s4"], [S, C, I, D]),
        block("b22", ["b22s1", "b22s2", "b22s3", "b22s4"], [D, S, I, C]),
        block("b23", ["b23s1", "b23s2", "b23s3", "b23s4"], [I, C, D, S]),
        block("b24", ["b24s1", "b24s2", "b24s3", "b24s4"], [I, S, C, D]),
    ],
};

/// A valid answer to one block: the statements picked as most and as least like the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockAnswer {
    most: Dimension,
    least: Dimension,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum AnswerError {
    #[error("the instrument has no such block")]
    UnknownBlock,
    #[error("the statement is not part of the block")]
    UnknownStatement,
    #[error("the same statement cannot be both most and least")]
    SameStatement,
}

impl Instrument {
    /// Validates the two statement IDs picked in a block.
    pub fn answer(
        &self,
        block_id: &str,
        most: &str,
        least: &str,
    ) -> Result<BlockAnswer, AnswerError> {
        let block = self
            .blocks
            .iter()
            .find(|block| block.id == block_id)
            .ok_or(AnswerError::UnknownBlock)?;
        let dimension = |statement: &str| {
            block
                .statement_ids
                .iter()
                .zip(block.dimensions)
                .find_map(|(id, dimension)| (*id == statement).then_some(dimension))
                .ok_or(AnswerError::UnknownStatement)
        };
        let answer = BlockAnswer {
            most: dimension(most)?,
            least: dimension(least)?,
        };
        // A block holds one statement of each dimension.
        if answer.most == answer.least {
            return Err(AnswerError::SameStatement);
        }
        Ok(answer)
    }
}

/// Four shares in hundredths that add up to 10,000.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscVector {
    pub d: u16,
    pub i: u16,
    pub s: u16,
    pub c: u16,
}

impl DiscVector {
    fn values(self) -> [u16; 4] {
        [self.d, self.i, self.s, self.c]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum NormalizeError {
    #[error("a weight is above 10,000")]
    WeightTooLarge,
    #[error("the weights add up to zero")]
    ZeroSum,
}

/// The vector of a complete answer set, one answer per block.
pub fn calculate(answers: &[BlockAnswer; BLOCK_COUNT]) -> DiscVector {
    // Start at 24 per dimension, so the shifted score never goes below zero.
    let mut shifted = [BLOCK_COUNT as u32; 4];
    for answer in answers {
        shifted[answer.most as usize] += 1;
        shifted[answer.least as usize] -= 1;
    }
    apportion(shifted)
}

/// Scales any four weights of at most 10,000, with a positive sum, to shares of 10,000.
pub fn normalize(weights: [u32; 4]) -> Result<DiscVector, NormalizeError> {
    if weights.iter().any(|&weight| weight > WHOLE) {
        return Err(NormalizeError::WeightTooLarge);
    }
    if weights == [0; 4] {
        return Err(NormalizeError::ZeroSum);
    }
    Ok(apportion(weights))
}

/// Largest remainder method, ties in the order D, I, S, C. The weights are each at most 10,000
/// and have a positive sum.
fn apportion(weights: [u32; 4]) -> DiscVector {
    let total: u32 = weights.iter().sum();
    let mut shares = weights.map(|weight| weight * WHOLE / total);
    let remainders = weights.map(|weight| weight * WHOLE % total);
    let mut order = [0, 1, 2, 3];
    // A stable sort keeps D, I, S, C among equal remainders.
    order.sort_by(|&a, &b| remainders[b].cmp(&remainders[a]));
    let left = WHOLE - shares.iter().sum::<u32>();
    for index in order.into_iter().take(left as usize) {
        shares[index] += 1;
    }
    let [d, i, s, c] = shares.map(|share| share as u16);
    DiscVector { d, i, s, c }
}

/// The Euclidean distance in hundredths of a percentage point, rounded half up, for two vectors
/// that each add up to 10,000. At most 14,143.
pub fn distance(profile: DiscVector, ideal: DiscVector) -> u16 {
    let squares: u64 = profile
        .values()
        .into_iter()
        .zip(ideal.values())
        .map(|(a, b)| u64::from(a.abs_diff(b)).pow(2))
        .sum();
    let root = squares.isqrt();
    // (root + 0.5)^2 is root^2 + root + 0.25.
    let rounded = root + u64::from(squares - root * root > root);
    rounded as u16
}
