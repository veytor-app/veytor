import { describe, expect, it } from "vitest";

import type { Board, Stage } from "@/lib/pipeline/api";

import { combineFlow, ribbonPath, ribbonStops, stageCounts } from "./flow";

function board(stages: [Stage["default_key"], Stage["category"], number][]): Pick<Board, "stages"> {
  return {
    stages: stages.map(([default_key, category, application_count], index) => ({
      application_count,
      items: [],
      next_cursor: null,
      stage: {
        id: `stage-${index}`,
        job_id: "job",
        name: default_key ? null : "Take-home",
        default_key,
        category,
        position: String(index),
        archived_at: null,
        created_at: "",
        updated_at: "",
        entry_automations: [],
        has_scorecard_template: false,
      },
    })) as unknown as Board["stages"],
  };
}

describe("the Overview's flow", () => {
  it("leaves the rejected out and keeps the board's order", () => {
    const counts = stageCounts(
      board([
        ["applied", "active", 5],
        [null, "active", 2],
        ["hired", "hired", 1],
        ["rejected", "rejected", 9],
      ]),
    );
    expect(counts.map(({ key, count }) => [key, count])).toEqual([
      ["applied", 5],
      ["other", 2],
      ["hired", 1],
    ]);
  });

  it("adds up the boards by default stage", () => {
    const flow = combineFlow([
      stageCounts(board([["applied", "active", 5]])),
      stageCounts(
        board([
          ["applied", "active", 3],
          ["offer", "active", 1],
        ]),
      ),
    ]);
    expect(flow.map(({ key, count }) => [key, count])).toEqual([
      ["applied", 8],
      ["screening", 0],
      ["interview", 0],
      ["offer", 1],
      ["hired", 0],
    ]);
  });

  it("shows the stages a team added only when they hold someone", () => {
    const flow = combineFlow([stageCounts(board([[null, "active", 2]]))]);
    expect(flow.find(({ key }) => key === "other")?.count).toBe(2);
    expect(combineFlow([]).some(({ key }) => key === "other")).toBe(false);
  });

  it("draws heights in proportion to the counts", () => {
    expect(ribbonPath([10, 5])).toBe("M0 0H30C65 0 65 25 100 25H200V75H100C65 75 65 100 30 100H0Z");
  });

  it("draws an empty pipeline as a hairline", () => {
    expect(ribbonPath([0, 0])).toBe(
      "M0 49.25H30C65 49.25 65 49.25 100 49.25H200V50.75H100C65 50.75 65 50.75 30 50.75H0Z",
    );
  });

  it("holds each stage's colour under its number", () => {
    expect(ribbonStops(["a", "b"])).toEqual([
      { offset: 0, tone: "a" },
      { offset: 0.15, tone: "a" },
      { offset: 0.5, tone: "b" },
      { offset: 0.65, tone: "b" },
    ]);
  });
});
