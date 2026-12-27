import type { Stage } from "./api";

/** The stage ramp, first stage to last (`tokens.css`). Values, not classes: CSS and SVG both paint them. */
const RAMP = [
  "var(--stage-1)",
  "var(--stage-2)",
  "var(--stage-3)",
  "var(--stage-4)",
  "var(--stage-5)",
  "var(--stage-6)",
] as const;

/**
 * The colour of a stage. The outcome stages have their own; the active ones are spread over the ramp
 * by their place in the pipeline, so a job with three stages and one with ten both read as a journey.
 */
export function stageTone(stage: Pick<Stage, "category">, index: number, activeCount: number): string {
  if (stage.category === "hired") return "var(--stage-hired)";
  if (stage.category === "rejected") return "var(--stage-rejected)";
  const last = RAMP.length - 1;
  // Up to six stages take the first steps in order; more are spread over the whole ramp.
  const step = activeCount <= RAMP.length ? index : Math.round((index / Math.max(1, activeCount - 1)) * last);
  return RAMP[Math.min(last, Math.max(0, step))] ?? RAMP[0];
}

/** The tone of every stage of one pipeline, by stage ID. */
export function stageTones(stages: readonly Pick<Stage, "id" | "category">[]): ReadonlyMap<string, string> {
  const active = stages.filter(({ category }) => category === "active");
  return new Map(stages.map((stage) => [stage.id, stageTone(stage, active.indexOf(stage), active.length)] as const));
}
