import * as fc from "fast-check";
import { describe, expect, it } from "vitest";

import enUS from "@/locales/en-US.json";
import ptBR from "@/locales/pt-BR.json";

import { calculate, type DiscVector, type DiscWeights, distance, INSTRUMENT_V1, normalize } from "./disc";
import { readFileSync } from "node:fs";

const sheet = readFileSync(
  new URL("../../../crates/ats-core/tests/fixtures/disc_reference_v1.csv", import.meta.url),
  "utf8",
);

/** Each block takes any of its 12 ordered pairs of different statements. */
const picks = fc.array(
  fc.tuple(fc.nat(3), fc.integer({ min: 1, max: 3 })).map(([most, step]) => [most, (most + step) % 4] as const),
  { minLength: 24, maxLength: 24 },
);

const answersOf = (chosen: ReadonlyArray<readonly [number, number]>) =>
  INSTRUMENT_V1.blocks.map((block, index) => {
    const [most, least] = chosen[index] ?? [0, 1];
    return { most: block.statements[most]?.id ?? "", least: block.statements[least]?.id ?? "" };
  });

// Small values make ties and zeros common.
const weight = fc.oneof(fc.nat(4), fc.nat(10_000));
const weights = fc.tuple(weight, weight, weight, weight).filter((w) => w.some((value) => value > 0));

const valuesOf = (v: DiscVector): DiscWeights => [v.d, v.i, v.s, v.c];

/** The sum of the four values as written with two decimals, added as decimal digits. */
const writtenSum = (v: DiscVector) => {
  const cents = valuesOf(v).reduce((sum, value) => sum + BigInt((value / 100).toFixed(2).replace(".", "")), 0n);
  return `${cents / 100n}.${String(cents % 100n).padStart(2, "0")}`;
};

const expectShares = (vector: DiscVector) => {
  for (const value of valuesOf(vector)) {
    expect(Number.isInteger(value) && value >= 0 && value <= 10_000).toBe(true);
  }
  expect(vector.d + vector.i + vector.s + vector.c).toBe(10_000);
  expect(writtenSum(vector)).toBe("100.00");
};

describe("the DISC calculator", () => {
  it("gives four shares that add up to 100.00 for every answer set", () => {
    fc.assert(fc.property(picks, (chosen) => expectShares(calculate(answersOf(chosen)))));
  });

  it("gives four shares that add up to 100.00 for every weight vector, and keeps them", () => {
    fc.assert(
      fc.property(weights, (w) => {
        const vector = normalize(w);
        if (!vector) throw new Error("valid weights were refused");
        expectShares(vector);
        const total = w[0] + w[1] + w[2] + w[3];
        valuesOf(vector).forEach((value, index) => {
          expect(Math.abs(total * value - 10_000 * (w[index] ?? 0))).toBeLessThan(total);
        });
        expect(normalize(valuesOf(vector))).toEqual(vector);
      }),
    );
  });

  it("measures a symmetric distance that is zero only between equal vectors", () => {
    fc.assert(
      fc.property(weights, weights, (first, second) => {
        const a = normalize(first) as DiscVector;
        const b = normalize(second) as DiscVector;
        const measured = distance(a, b);
        expect(distance(b, a)).toBe(measured);
        expect(measured === 0).toBe(valuesOf(a).join() === valuesOf(b).join());
        expect(measured).toBeLessThanOrEqual(14_143);
        expect(measured).toBe(Math.round(Math.hypot(a.d - b.d, a.i - b.i, a.s - b.s, a.c - b.c)));
      }),
    );
  });

  it("refuses weights it cannot scale", () => {
    expect(normalize([0, 0, 0, 0])).toBeNull();
    expect(normalize([10_001, 0, 0, 0])).toBeNull();
    expect(normalize([-1, 2, 0, 0])).toBeNull();
    expect(normalize([1.5, 0, 0, 0])).toBeNull();
  });

  it("never computes a partial or invalid profile", () => {
    const complete = answersOf(Array.from({ length: 24 }, () => [0, 1] as const));
    expect(() => calculate(complete.slice(1))).toThrow();
    expect(() => calculate(complete.with(0, { most: "b01s1", least: "b01s1" }))).toThrow();
    expect(() => calculate(complete.with(0, { most: "b02s1", least: "b01s1" }))).toThrow();
  });

  it("reproduces every row of the reference sheet", () => {
    const rows = sheet.trim().split("\n").slice(1);
    expect(rows).toHaveLength(100);
    for (const row of rows) {
      const [name, pairs = "", ...rest] = row.split(",");
      const answers = pairs.split(" ").map((pair) => {
        const [most = "", least = ""] = pair.split(":");
        return { most, least };
      });
      const [d = 0, i = 0, s = 0, c = 0, pd, pi, ps, pc, measured] = rest.map(Number);
      const vector = calculate(answers);
      expect(normalize([d, i, s, c]), `row ${name}`).toEqual({ d, i, s, c });
      expect(vector, `row ${name}`).toEqual({ d: pd, i: pi, s: ps, c: pc });
      expect(distance(vector, { d, i, s, c }), `row ${name}`).toBe(measured);
    }
  });

  it("has a text for every statement in both languages", () => {
    const ids = INSTRUMENT_V1.blocks.flatMap((block) => block.statements.map((statement) => statement.id)).sort();
    for (const bundle of [enUS, ptBR]) {
      expect(Object.keys(bundle.assessments.disc.v1).sort()).toEqual(ids);
    }
  });
});
