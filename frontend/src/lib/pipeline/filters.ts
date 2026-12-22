import type { BoardFilters } from "./api";

export const ENTERED_PRESETS = ["over-7d", "over-14d", "over-30d", "under-7d", "under-30d"] as const;
export const SCORECARD_STATUSES = ["pending", "complete", "none"] as const;
export const MIN_SEARCH_LENGTH = 3;

export type EnteredPreset = (typeof ENTERED_PRESETS)[number];
/** The state of the search and filter controls, as it lives in the URL query string. */
export type PipelineView = {
  q?: string | undefined;
  stage?: string | undefined;
  entered?: EnteredPreset | undefined;
  scorecards?: (typeof SCORECARD_STATUSES)[number] | undefined;
};

/** Mirrors the server rule: a run of 3 letters or digits once accents are folded away. */
export function searchable(term: string) {
  return /[\p{L}\p{N}]{3,}/u.test(term.normalize("NFD").replace(/\p{M}/gu, ""));
}

export function activeSearch(view: PipelineView) {
  const q = view.q?.trim();
  return q && searchable(q) ? q : undefined;
}

export function isFiltered(view: PipelineView) {
  return Boolean(view.q || view.stage || view.entered || view.scorecards);
}

const MINUTE = 60_000;
const DAY = 86_400_000;

/** Request parameters of a view. Time presets resolve to a timestamp rounded to the minute. */
export function requestFilters(view: PipelineView, now: number): BoardFilters {
  const filters: BoardFilters = {};
  const q = activeSearch(view);
  if (q) filters.q = q;
  if (view.scorecards) filters.scorecards = view.scorecards;
  if (view.entered) {
    const [direction, days] = view.entered.split("-");
    const instant = new Date(Math.floor(now / MINUTE) * MINUTE - Number.parseInt(days ?? "0", 10) * DAY).toISOString();
    if (direction === "over") filters.entered_before = instant;
    else filters.entered_after = instant;
  }
  return filters;
}

export function hasRequestFilters(filters: BoardFilters) {
  return Object.keys(filters).length > 0;
}
