import type { Board, Stage } from "@/lib/pipeline/api";
import { stageTones } from "@/lib/pipeline/stage-tone";

export type DefaultStageKey = NonNullable<Stage["default_key"]>;
/** A column of the flow: a default stage of every pipeline, or "other" for the stages a team added. */
export type FlowKey = DefaultStageKey | "other";
export type StageCount = { id: string; key: FlowKey; count: number; tone: string };
export type FlowColumn = { key: FlowKey; count: number; tone: string };

/** The journey, in order. The rejected are not part of it: the flow shows who is still moving. */
const FLOW: readonly { key: FlowKey; tone: string }[] = [
  { key: "applied", tone: "var(--stage-1)" },
  { key: "screening", tone: "var(--stage-2)" },
  { key: "interview", tone: "var(--stage-3)" },
  { key: "other", tone: "var(--stage-6)" },
  { key: "offer", tone: "var(--stage-4)" },
  { key: "hired", tone: "var(--stage-hired)" },
];

/** One board's stages in board order, without the rejected. */
export function stageCounts(board: Pick<Board, "stages">): StageCount[] {
  const tones = stageTones(board.stages.map(({ stage }) => stage));
  return board.stages
    .filter(({ stage }) => stage.category !== "rejected")
    .map(({ stage, application_count }) => ({
      id: stage.id,
      key: stage.default_key ?? (stage.category === "hired" ? "hired" : "other"),
      count: application_count,
      tone: tones.get(stage.id) ?? "var(--stage-1)",
    }));
}

/** The applications of several boards by default stage. "Other" is a column only when it holds someone. */
export function combineFlow(boards: readonly (readonly StageCount[])[]): FlowColumn[] {
  const totals = new Map<FlowKey, number>();
  for (const stage of boards.flat()) totals.set(stage.key, (totals.get(stage.key) ?? 0) + stage.count);
  return FLOW.map(({ key, tone }) => ({ key, tone, count: totals.get(key) ?? 0 })).filter(
    ({ key, count }) => key !== "other" || count > 0,
  );
}

export const RIBBON_HEIGHT = 100;
/** The width of one column, and the part of it where the ribbon keeps its height. */
export const RIBBON_STEP = 100;
const FLAT = 30;
/** An empty stage still shows a hairline, so the ribbon never breaks. */
const HAIRLINE = 1.5;

const round = (value: number) => Math.round(value * 100) / 100;

/**
 * The ribbon as one closed SVG path: flat over each column's number, as high as its count, then a curve
 * to the next one. Heights are linear in the count.
 */
export function ribbonPath(counts: readonly number[]): string {
  const largest = Math.max(1, ...counts);
  const middle = RIBBON_HEIGHT / 2;
  const halves = counts.map((count) => Math.max(HAIRLINE, (count / largest) * RIBBON_HEIGHT) / 2);
  const width = counts.length * RIBBON_STEP;
  /** One edge, left to right; `side` is -1 for the upper and 1 for the lower. */
  const edge = (side: -1 | 1) =>
    halves.map((half, index) => {
      const left = index * RIBBON_STEP;
      const y = round(middle + side * half);
      const next = halves[index + 1];
      return next === undefined
        ? { left, y, flat: width, nextY: y }
        : { left, y, flat: left + FLAT, nextY: round(middle + side * next) };
    });
  const bend = (flat: number) => (flat + Math.ceil(flat / RIBBON_STEP) * RIBBON_STEP) / 2;
  const upper = edge(-1).map(({ left, y, flat, nextY }) =>
    flat === width ? `H${width}` : `H${flat}C${bend(flat)} ${y} ${bend(flat)} ${nextY} ${left + RIBBON_STEP} ${nextY}`,
  );
  const lower = edge(1)
    .toReversed()
    .map(({ left, y, flat, nextY }) =>
      flat === width ? `V${y}H${left}` : `C${bend(flat)} ${nextY} ${bend(flat)} ${y} ${flat} ${y}H${left}`,
    );
  return `M0 ${round(middle - (halves[0] ?? 0))}${upper.join("")}${lower.join("")}Z`;
}

/** Where the ribbon has each column's own colour, in the same units; between two of them it blends. */
export function ribbonStops(tones: readonly string[]): { offset: number; tone: string }[] {
  const width = tones.length * RIBBON_STEP;
  return tones.flatMap((tone, index) => {
    const left = index * RIBBON_STEP;
    return [
      { offset: round(left / width), tone },
      { offset: round((left + FLAT) / width), tone },
    ];
  });
}
