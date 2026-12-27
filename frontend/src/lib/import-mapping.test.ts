import { describe, expect, it } from "vitest";

import {
  assignTarget,
  initialDraft,
  mappingProblems,
  parserMapping,
  stageValuesByJob,
  toMapping,
} from "./import-mapping";
import type { ImportBatch } from "./imports";

const batch: ImportBatch = {
  available_actions: ["edit_mapping", "cancel"],
  columns: [],
  committed_at: null,
  committed_by: null,
  confirmation_version: null,
  created_at: "2026-12-27T10:00:00Z",
  created_by: "31000000-0000-4000-8000-000000000001",
  delimiter: ";",
  encoding: "windows-1252",
  expires_at: "2027-01-10T10:00:00Z",
  failure_code: null,
  finished_at: null,
  format: "csv",
  id: "31000000-0000-4000-8000-000000000002",
  mapping: null,
  mapping_revision: 0,
  preview_revision: null,
  processed_rows: 0,
  purged_at: null,
  row_count: 3,
  size_bytes: 100,
  status: "needs_mapping",
  suggested_mapping: { full_name: 0, email: 1 },
  summary: {},
};

describe("import mapping", () => {
  it("starts from the suggestions, then from the stored mapping", () => {
    expect(initialDraft(batch).fields).toEqual({ full_name: 0, email: 1 });
    const stored = { ...batch, mapping: { fields: { phone: 2 } } };
    expect(initialDraft(stored).fields).toEqual({ phone: 2 });
  });

  it("uses each target and each column once", () => {
    expect(assignTarget({ full_name: 0, email: 1 }, 2, "email")).toEqual({ full_name: 0, email: 2 });
    expect(assignTarget({ full_name: 0, email: 1 }, 1, "phone")).toEqual({ full_name: 0, phone: 1 });
    expect(assignTarget({ full_name: 0 }, 0, undefined)).toEqual({});
  });

  it("finds the rule problems", () => {
    expect(mappingProblems({})).toEqual(["mapping.identity_key_required", "mapping.name_required"]);
    expect(mappingProblems({ full_name: 0, first_name: 1, stage: 2, phone: 3 })).toEqual([
      "mapping.name_conflict",
      "mapping.stage_without_job",
    ]);
    expect(mappingProblems({ last_name: 0, linkedin_url: 1 })).toEqual([]);
  });

  it("sends only choices that still apply, and keeps stored parser overrides", () => {
    const draft = {
      fields: { email: 0, job: 1, stage: 2 },
      defaults: {},
      jobs: { Engineer: "job-1" },
      stages: { "job-1": { New: "s1" }, "job-2": { New: "s2" } },
    };
    expect(toMapping({ ...batch, mapping: { fields: {}, delimiter: "|" } }, draft)).toEqual({
      delimiter: "|",
      fields: draft.fields,
      defaults: {},
      values: { job: draft.jobs, stage: { "job-1": { New: "s1" } } },
    });
    expect(toMapping(batch, { ...draft, fields: { email: 0 } }).values).toEqual({ job: {}, stage: {} });
    expect(parserMapping(batch, { delimiter: "\t" })).toEqual({ delimiter: "\t", fields: {} });
  });

  it("groups stage values by the chosen job", () => {
    const values = [
      { value: "New", within_value: "Eng", rows: 2, first_line: 2 },
      { value: "New", within_value: "Engineer", rows: 3, first_line: 4 },
      { value: "", within_value: "Eng", rows: 1, first_line: 5 },
      { value: "Offer", within_value: "Skipped", rows: 1, first_line: 6 },
    ];
    expect(stageValuesByJob(values, { Eng: "j1", Engineer: "j1", Skipped: null })).toEqual(
      new Map([["j1", [{ value: "New", rows: 5 }]]]),
    );
  });
});
