/**
 * DISC instrument `talvoro-disc-v1` and its calculator (assessments spec §6).
 *
 * A second implementation beside the server's, written from the specification; both reproduce the
 * reference sheet. Vectors are integers in hundredths of a percentage point that add up to 10,000.
 */

export type DiscVector = { d: number; i: number; s: number; c: number };

/** Weights or shares in the order D, I, S, C. */
export type DiscWeights = readonly [d: number, i: number, s: number, c: number];

export type DiscAnswer = { most: string; least: string };

const DIMENSIONS = ["D", "I", "S", "C"] as const;
export type DiscDimension = (typeof DIMENSIONS)[number];

/** The dimension of each statement, block by block, in the order the block shows them. */
const BLOCK_ORDERS = [
  ["SCDI", "CSID", "CISD", "CSDI", "DCIS", "DSCI"],
  ["ISDC", "SICD", "SDCI", "CDIS", "ICSD", "IDCS"],
  ["CDSI", "DICS", "SIDC", "DCSI", "DISC", "CIDS"],
  ["IDSC", "SDIC", "SCID", "DSIC", "ICDS", "ISCD"],
].flat();

export const INSTRUMENT_V1 = {
  id: "talvoro-disc-v1",
  blocks: BLOCK_ORDERS.map((order, index) => {
    const id = `b${String(index + 1).padStart(2, "0")}`;
    return {
      id,
      statements: Array.from(order, (letter, position) => ({
        id: `${id}s${position + 1}`,
        dimension: letter as DiscDimension,
      })),
    };
  }),
};

const WHOLE = 10_000;

/** Largest remainder method over weights with a positive sum; ties go to D, then I, S, C. */
function share(weights: DiscWeights): DiscVector {
  const total = weights[0] + weights[1] + weights[2] + weights[3];
  const parts = weights.map((weight, index) => {
    const remainder = (weight * WHOLE) % total;
    return { index, remainder, value: (weight * WHOLE - remainder) / total };
  });
  let left = parts.reduce((rest, part) => rest - part.value, WHOLE);
  for (const part of [...parts].sort((a, b) => b.remainder - a.remainder || a.index - b.index)) {
    if (left === 0) break;
    part.value += 1;
    left -= 1;
  }
  const [d = 0, i = 0, s = 0, c = 0] = parts.map((part) => part.value);
  return { d, i, s, c };
}

/**
 * The vector of a complete answer set: one answer per block, in the instrument's order.
 * Throws on anything else, so that a partial profile is never computed.
 */
export function calculate(answers: readonly DiscAnswer[]): DiscVector {
  if (answers.length !== INSTRUMENT_V1.blocks.length) {
    throw new Error("A DISC profile needs one answer for every block.");
  }
  const most = { D: 0, I: 0, S: 0, C: 0 };
  const least = { D: 0, I: 0, S: 0, C: 0 };
  INSTRUMENT_V1.blocks.forEach((block, index) => {
    const answer = answers[index];
    const picked = block.statements.find((statement) => statement.id === answer?.most);
    const rejected = block.statements.find((statement) => statement.id === answer?.least);
    if (!picked || !rejected || picked === rejected) {
      throw new Error(`Invalid answer for block ${block.id}.`);
    }
    most[picked.dimension] += 1;
    least[rejected.dimension] += 1;
  });
  const shifted = (dimension: DiscDimension) => most[dimension] - least[dimension] + INSTRUMENT_V1.blocks.length;
  return share([shifted("D"), shifted("I"), shifted("S"), shifted("C")]);
}

/**
 * Scales four weights to shares of 10,000. Returns `null` unless each is an integer from 0 to
 * 10,000 and their sum is positive.
 */
export function normalize(weights: DiscWeights): DiscVector | null {
  const valid = weights.every((weight) => Number.isInteger(weight) && weight >= 0 && weight <= WHOLE);
  return valid && weights.some((weight) => weight > 0) ? share(weights) : null;
}

/** The largest integer whose square is at most `value`. */
function integerSqrt(value: number): number {
  let low = 0;
  let high = value;
  while (low < high) {
    const middle = Math.ceil((low + high) / 2);
    if (middle * middle <= value) low = middle;
    else high = middle - 1;
  }
  return low;
}

/** Euclidean distance between two vectors, in hundredths, rounded half up. At most 14,143. */
export function distance(profile: DiscVector, ideal: DiscVector): number {
  const squares =
    (profile.d - ideal.d) ** 2 + (profile.i - ideal.i) ** 2 + (profile.s - ideal.s) ** 2 + (profile.c - ideal.c) ** 2;
  const root = integerSqrt(squares);
  return squares - root * root > root ? root + 1 : root;
}
