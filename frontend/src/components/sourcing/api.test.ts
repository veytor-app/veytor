import { expect, it } from "vitest";

import { findSavedSequence, type Sequence, sequenceChanges } from "./api";

const saved: Sequence = {
  id: "original",
  job_id: "job",
  name: "Intro",
  status: "draft",
  locale: "en-US",
  steps: [{ id: "step", channel: "email", wait_days: 0, subject: "Hello", body: "Welcome" }],
  findings: [],
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
};

it("preserves a concurrent body edit when a second recruiter renames the draft", () => {
  const steps = saved.steps.map((step) => ({ ...step, body: "Revised" }));
  const first = sequenceChanges(saved, { ...saved, steps });
  const second = sequenceChanges(saved, { ...saved, name: "Renamed" });
  expect(first).toEqual({ steps });
  expect(second).toEqual({ name: "Renamed" });
  expect({ ...saved, ...first, ...second }).toMatchObject({ name: "Renamed", steps });
});

it("matches an uncertain create only by its unique step IDs", () => {
  const other = { ...saved, id: "other", steps: saved.steps.map((step) => ({ ...step, id: "different" })) };
  expect(findSavedSequence([other, saved], null, saved)).toBe(saved);
  expect(findSavedSequence([other], null, saved)).toBeUndefined();
  expect(findSavedSequence([saved, { ...saved, id: "duplicate" }], null, saved)).toBeUndefined();
});

it("uses the saved ID to recover a committed activation after a concurrent change", () => {
  const active: Sequence = {
    ...saved,
    status: "active",
    steps: saved.steps.map((step) => ({ ...step, body: "Updated" })),
  };
  expect(findSavedSequence([active], saved, saved)).toBe(active);
});
