import createClient from "openapi-fetch";
import { expect, test } from "vitest";

import { pipelineFixtureIds as ids, pipelineFixture } from "../e2e/support/pipeline";
import type { components, paths } from "../src/lib/api-types.gen";

const unit = { business_unit_id: ids.businessUnit };
const job = { ...unit, job_id: ids.job };
const application = { ...unit, application_id: ids.application };

function client() {
  return createClient<paths>({
    baseUrl: "https://example.test",
    fetch: pipelineFixture(),
  });
}

test("the board, column page, and application history agree after a move", async () => {
  const api = client();
  const move = await api.POST("/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage", {
    params: { path: application },
    body: { from_stage_id: ids.applied, expected_revision: 0, to_stage_id: ids.interview },
  });
  expect(move.data?.stage_id).toBe(ids.interview);
  expect(move.data?.history.map((transition) => transition.from_stage_id)).toEqual([ids.applied, null]);

  const board = await api.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline", {
    params: { path: job, query: { limit_per_stage: 1 } },
  });
  const column = board.data?.stages.find((column) => column.stage.id === ids.interview);
  expect(column?.application_count).toBe(1);
  expect(column?.items.map((card) => card.id)).toEqual([ids.application]);

  const page = await api.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", {
    params: { path: job, query: { stage_id: ids.interview, limit: 1 } },
  });
  expect(page.data).toEqual({ items: column?.items, next_cursor: null });
  expect(page.data?.items[0]).not.toHaveProperty("history");
});

test("a stale bulk move leaves all applications in place", async () => {
  const api = client();
  const added = await api.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", {
    params: { path: job },
    body: { candidate_id: "10000000-0000-4000-8000-000000000099" },
  });
  expect(added.response.status).toBe(201);
  if (!added.data) throw new Error("Expected an application");

  const move = await api.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage", {
    params: { path: job },
    body: {
      to_stage_id: ids.interview,
      items: [
        { application_id: added.data.id, from_stage_id: ids.applied, expected_revision: 0 },
        { application_id: ids.application, from_stage_id: ids.offer, expected_revision: 0 },
      ],
    },
  });
  expect(move.response.status).toBe(409);
  expect(move.error).toMatchObject({
    type: "urn:talvoro:problem:stage-conflict",
    items: [{ application_id: ids.application, current_stage_id: ids.applied, revision: 0 }],
  });

  const first = await api.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", {
    params: { path: job, query: { stage_id: ids.applied, limit: 1 } },
  });
  expect(first.data?.items.map((card) => card.id)).toEqual([ids.application]);
  const cursor = first.data?.next_cursor;
  expect(cursor).toBeTypeOf("string");
  if (!cursor) throw new Error("Expected a continuation cursor");
  const last = await api.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", {
    params: { path: job, query: { stage_id: ids.applied, cursor, limit: 1 } },
  });
  expect(last.data?.items.map((card) => card.id)).toEqual([added.data.id]);
  expect(last.data?.next_cursor).toBeNull();
});

test("stage settings preserve explicit null and keep archived stages off the board", async () => {
  const api = client();
  const stage = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}";
  const stages = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages";
  const changed = await api.PATCH(stage, {
    params: { path: { ...job, stage_id: ids.screening } },
    body: { name: "Review", after_stage_id: null },
  });
  expect(changed.data?.name).toBe("Review");
  const reset = await api.PATCH(stage, {
    params: { path: { ...job, stage_id: ids.screening } },
    body: { name: null },
  });
  expect(reset.data?.name).toBeNull();
  const archived = await api.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive", {
    params: { path: { ...job, stage_id: ids.screening } },
  });
  expect(archived.data?.archived_at).toBeTypeOf("string");
  const active = await api.GET(stages, { params: { path: job } });
  expect(active.data?.items.map((item) => item.id)).not.toContain(ids.screening);
  const all = await api.GET(stages, {
    params: { path: job, query: { include_archived: true } },
  });
  expect(all.data?.items.map((item) => item.id)).toContain(ids.screening);
});

test("duplicate intake returns the existing application ID through the generated client", async () => {
  const duplicate = await client().POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", {
    params: { path: job },
    body: { candidate_id: ids.candidate },
  });
  expect(duplicate.response.status).toBe(409);
  expect(duplicate.error?.type).toBe("urn:talvoro:problem:application-exists");
  const existingId: string | undefined =
    duplicate.error && "application_id" in duplicate.error ? duplicate.error.application_id : undefined;
  expect(existingId).toBe(ids.application);
});

test("column paging resumes from the same position after the anchor moves and across columns", async () => {
  const api = client();
  const column = "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications";
  const add = await api.POST(column, {
    params: { path: job },
    body: { candidate_id: "10000000-0000-4000-8000-000000000099" },
  });
  if (!add.data) throw new Error("Expected an application");
  const first = await api.GET(column, {
    params: { path: job, query: { stage_id: ids.applied, limit: 1 } },
  });
  const anchor = first.data?.items[0];
  const cursor = first.data?.next_cursor;
  if (!anchor || !cursor) throw new Error("Expected a card and its continuation cursor");

  const move = await api.POST("/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage", {
    params: { path: application },
    body: { from_stage_id: ids.applied, expected_revision: 0, to_stage_id: ids.interview },
  });
  const remaining = await api.GET(column, {
    params: { path: job, query: { stage_id: ids.applied, cursor, limit: 1 } },
  });
  expect(remaining.response.status).toBe(200);
  expect(remaining.data?.items.map((card) => card.id)).toEqual([add.data.id]);
  expect(remaining.data?.next_cursor).toBeNull();

  const other = await api.GET(column, {
    params: { path: job, query: { stage_id: ids.interview, cursor, limit: 1 } },
  });
  expect(other.response.status).toBe(200);
  expect(other.data?.items.map((card) => card.id)).toEqual([ids.application]);
  const movedAt = other.data?.items[0]?.stage_entered_at;
  expect(Date.parse(movedAt ?? "")).toBeGreaterThan(Date.parse(anchor.stage_entered_at));
  expect(movedAt).toBe(move.data?.history[0]?.moved_at);

  const empty = await api.GET(column, {
    params: { path: job, query: { stage_id: ids.offer, cursor, limit: 1 } },
  });
  expect(empty.data).toEqual({ items: [], next_cursor: null });
});

test("bulk moves share one entry time and column paging breaks ties by application ID", async () => {
  const api = client();
  const column = "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications";
  const added = await api.POST(column, {
    params: { path: job },
    body: { candidate_id: "10000000-0000-4000-8000-000000000099" },
  });
  if (!added.data) throw new Error("Expected an application");
  const bulk = await api.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage", {
    params: { path: job },
    body: {
      to_stage_id: ids.interview,
      items: [
        { application_id: added.data.id, from_stage_id: ids.applied, expected_revision: 0 },
        { application_id: ids.application, from_stage_id: ids.applied, expected_revision: 0 },
      ],
    },
  });
  expect(bulk.response.status).toBe(200);
  expect(new Set(bulk.data?.items.map((item) => item.stage_entered_at)).size).toBe(1);

  const query = { stage_id: ids.interview, limit: 1 };
  const first = await api.GET(column, { params: { path: job, query } });
  expect(first.data?.items.map((card) => card.id)).toEqual([ids.application]);
  const cursor = first.data?.next_cursor;
  if (!cursor) throw new Error("Expected a continuation cursor");
  const second = await api.GET(column, { params: { path: job, query: { ...query, cursor } } });
  expect(second.data?.items.map((card) => card.id)).toEqual([added.data.id]);
  expect(second.data?.next_cursor).toBeNull();
});

test("column paging rejects malformed and out-of-range cursors", async () => {
  const api = client();
  const outOfRange = Buffer.from(`7fffffffffffffff${ids.application.replaceAll("-", "")}`, "hex");
  for (const cursor of ["not base64url", outOfRange.toString("base64url")]) {
    const result = await api.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", {
      params: { path: job, query: { stage_id: ids.applied, cursor } },
    });
    expect(result.response.status).toBe(400);
    expect(result.error?.type).toBe("urn:talvoro:problem:malformed-request");
  }
});

test("assessment stage inputs allow omitted IDs and expiry, while reads require the ID", () => {
  type Input = components["schemas"]["StageEntryAutomationInput"];
  type Saved = components["schemas"]["StageEntryAutomation"];
  const input = { type: "send_assessment", template_id: ids.job } satisfies Input;
  const saved = { ...input, id: ids.applied, expires_in_days: 7 } satisfies Saved;
  const patch = {
    entry_automations: [input, { ...input, passing_score: 70, advance_to_stage_id: ids.interview }],
    expected_entry_automations: [saved],
  } satisfies components["schemas"]["UpdatePipelineStage"];
  expect(patch.entry_automations[0]).not.toHaveProperty("expires_in_days");
  expect(patch.expected_entry_automations).toEqual([saved]);
});
