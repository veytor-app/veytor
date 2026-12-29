// Writes rows 13 to 100 of the DISC reference sheet from a fixed seed, with the TypeScript
// calculator. Rows 1 to 12 are worked out by hand and are kept as they are.
// Run: node scripts/disc-reference.ts

import { calculate, distance, INSTRUMENT_V1, normalize } from "../src/lib/disc.ts";
import { readFileSync, writeFileSync } from "node:fs";

const SHEET = new URL("../../crates/ats-core/tests/fixtures/disc_reference_v1.csv", import.meta.url);
const HAND_WORKED_LINES = 13; // the header and rows 1 to 12
const ROWS = 100;

/** Mulberry32: a small seeded generator, so that the sheet is the same on every run. */
function seeded(seed: number) {
  let state = seed;
  return (below: number) => {
    state = (state + 0x6d2b79f5) | 0;
    let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return Math.floor((((mixed ^ (mixed >>> 14)) >>> 0) / 4_294_967_296) * below);
  };
}

const random = seeded(20_261_229);
const lines = readFileSync(SHEET, "utf8").split("\n").slice(0, HAND_WORKED_LINES);

for (let row = HAND_WORKED_LINES; row <= ROWS; row += 1) {
  const answers = INSTRUMENT_V1.blocks.map((block) => {
    const most = random(4);
    const least = (most + 1 + random(3)) % 4;
    return { most: block.statements[most]?.id ?? "", least: block.statements[least]?.id ?? "" };
  });
  const ideal = normalize([random(10_001), random(10_001), random(10_001), random(10_001)]);
  if (!ideal) throw new Error("The seed gave an empty ideal profile.");
  const profile = calculate(answers);
  lines.push(
    [
      row,
      answers.map((answer) => `${answer.most}:${answer.least}`).join(" "),
      ideal.d,
      ideal.i,
      ideal.s,
      ideal.c,
      profile.d,
      profile.i,
      profile.s,
      profile.c,
      distance(profile, ideal),
      "Generated",
    ].join(","),
  );
}

writeFileSync(SHEET, `${lines.join("\n")}\n`);
