// Synthetic pipeline HTTP responses for UI tests before the live routes are available.

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];
type Stage = Schema["PipelineStage"];
type Card = Schema["PipelineApplicationCard"];
type Application = Schema["PipelineApplication"];
type ColumnPage = Schema["PipelineApplicationPage"];
type Transition = Schema["PipelineTransition"];

const initialTime = "2026-01-01T00:00:00Z";
const timestampStart = -210_866_803_200_000_000n; // PostgreSQL's minimum timestamp.
const timestampEnd = 253_402_207_201_000_000n; // Exclusive upper bound of the backend timestamp type.

type CardPosition = { micros: bigint; idHex: string };

function position(card: Card): CardPosition {
  return {
    micros: BigInt(Date.parse(card.stage_entered_at)) * 1000n,
    idHex: card.id.replaceAll("-", ""),
  };
}

function comparePositions(left: CardPosition, right: CardPosition): number {
  if (left.micros !== right.micros) return left.micros < right.micros ? -1 : 1;
  if (left.idHex === right.idHex) return 0;
  return left.idHex < right.idHex ? -1 : 1;
}

function encodeCursor({ micros, idHex }: CardPosition): string {
  const bytes = Buffer.alloc(24);
  bytes.writeBigInt64BE(micros);
  bytes.write(idHex, 8, "hex");
  return bytes.toString("base64url");
}

function decodeCursor(cursor: string): CardPosition | null {
  if (cursor.length !== 32 || /[^A-Za-z0-9_-]/.test(cursor)) return null;
  const bytes = Buffer.from(cursor, "base64url");
  const micros = bytes.readBigInt64BE();
  if (micros < timestampStart || micros >= timestampEnd) return null;
  return { micros, idHex: bytes.subarray(8).toString("hex") };
}

function id(number: number): string {
  return `10000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
}

/** The height of a board card row, which the virtualized journeys count with. */
export const CARD_HEIGHT = 164;

export const pipelineFixtureIds = {
  businessUnit: id(1),
  job: id(2),
  candidate: id(3),
  application: id(4),
  applied: id(5),
  screening: id(6),
  interview: id(7),
  offer: id(8),
  hired: id(9),
  rejected: id(10),
};

const ids = pipelineFixtureIds;
const activeStage = (stage: Stage) => stage.category === "active" && stage.archived_at === null;
const validLimit = (limit: number) => Number.isInteger(limit) && limit >= 1 && limit <= 100;
const scope = `/v1/business-units/${ids.businessUnit}`;
const jobPath = `/jobs/${ids.job}`;

function problem(status: number, code: string, fields?: Record<string, unknown>) {
  return Response.json(
    { type: `urn:talvoro:problem:${code}`, title: code, detail: code, status, ...fields },
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

function stage(
  stageId: string,
  category: Stage["category"],
  defaultKey: Stage["default_key"],
  position: string,
  name: string | null = null,
): Stage {
  return {
    id: stageId,
    job_id: ids.job,
    category,
    default_key: defaultKey,
    name,
    position,
    entry_automations: [],
    has_scorecard_template: defaultKey === "interview",
    archived_at: null,
    created_at: initialTime,
    updated_at: initialTime,
  };
}

function card(applicationId: string, candidateId: string, stageId: string, enteredAt: string): Card {
  return {
    id: applicationId,
    job_id: ids.job,
    candidate: {
      id: candidateId,
      full_name: "Example Candidate",
      email: "candidate@example.test",
      anonymized: false,
    },
    stage_id: stageId,
    source: "staff",
    revision: 0,
    stage_entered_at: enteredAt,
    created_at: enteredAt,
    scorecards: { requested: 0, submitted: 0 },
    fit: { status: "not_scored", score: null, score_100: null, tier: null, reason: "no_consent" },
    unconfirmed: false,
    confirmed_after_move: false,
    authenticity_warning: false,
  };
}

/** One independent scenario. IDs, dates, and responses repeat for the same requests. */
export function pipelineFixture(applicationCount = 1, screeningCount = 0) {
  let sequence = 20;
  const nextId = () => id(sequence++);
  let clock = Date.parse(initialTime);
  const tick = () => new Date(++clock).toISOString();
  const stages = [
    stage(ids.applied, "active", "applied", "C"),
    stage(ids.screening, "active", "screening", "O"),
    stage(ids.interview, "active", "interview", "b"),
    stage(ids.offer, "active", "offer", "n"),
    stage(ids.hired, "hired", "hired", "x"),
    stage(ids.rejected, "rejected", "rejected", "y"),
  ];
  const application = card(ids.application, ids.candidate, ids.applied, initialTime);
  const applications = new Map<string, Application>([
    [
      application.id,
      {
        ...application,
        automation_runs: [],
        intake: null,
        source: "staff" as const,
        resume_document_id: null,
        distance: null,
        masked_fields: [],
        history: [transition(null, ids.applied, null, initialTime)],
      },
    ],
  ]);
  for (let index = 1; index < applicationCount + screeningCount; index++) {
    const destination = index < applicationCount ? ids.applied : ids.screening;
    const item = card(id(10_000 + index), id(20_000 + index), destination, tick());
    item.candidate.full_name = `Candidate ${index + 1}`;
    applications.set(item.id, {
      ...item,
      automation_runs: [],
      intake: null,
      source: "staff" as const,
      resume_document_id: null,
      distance: null,
      masked_fields: [],
      history: [transition(null, destination, null, item.created_at)],
    });
  }

  function transition(from: string | null, to: string, bulkMove: string | null, movedAt: string): Transition {
    return {
      id: nextId(),
      from_stage_id: from,
      to_stage_id: to,
      moved_by: { kind: "user", id: id(11) },
      moved_at: movedAt,
      bulk_move_id: bulkMove,
    };
  }

  function move(app: Application, target: string, bulkMove: string | null, movedAt: string): Application {
    const moved = {
      ...app,
      stage_id: target,
      revision: app.revision + 1,
      stage_entered_at: movedAt,
      history: [transition(app.stage_id, target, bulkMove, movedAt), ...app.history],
    };
    applications.set(app.id, moved);
    return moved;
  }

  function place(item: Stage, after: string | null): boolean {
    const active = stages.filter((stage) => stage.id !== item.id && activeStage(stage));
    const previous = active.findIndex((stage) => stage.id === after);
    if (after !== null && previous < 0) return false;
    active.splice(previous + 1, 0, item);
    const fixed = stages.filter((stage) => stage.category !== "active" || stage.archived_at !== null);
    // The fixture keeps the ordering deterministic without using production position logic.
    for (const [index, stage] of active.entries()) {
      stage.position = `${String(index + 1).padStart(2, "0")}V`;
    }
    stages.splice(0, stages.length, ...active, ...fixed);
    return true;
  }

  function cardsIn(stageId: string): Card[] {
    return [...applications.values()]
      .filter((application) => application.stage_id === stageId)
      .map(
        ({
          history: _,
          automation_runs: _runs,
          intake: _intake,
          distance: _distance,
          masked_fields: _masked,
          ...card
        }) => card,
      )
      .sort((left, right) => comparePositions(position(left), position(right)));
  }

  function page(items: Card[], limit: number, cursor: null): ColumnPage;
  function page(items: Card[], limit: number, cursor: string | null): ColumnPage | null;
  function page(items: Card[], limit: number, cursor: string | null): ColumnPage | null {
    const after = cursor === null ? null : decodeCursor(cursor);
    if (cursor !== null && after === null) return null;
    const remaining = after === null ? items : items.filter((item) => comparePositions(position(item), after) > 0);
    const visible = remaining.slice(0, limit);
    const end = visible.at(-1);
    return {
      items: visible,
      next_cursor: end && remaining.length > limit ? encodeCursor(position(end)) : null,
    };
  }

  return async (request: Request): Promise<Response> => {
    const url = new URL(request.url);
    if (!url.pathname.startsWith(`${scope}/`)) return problem(404, "not-found");
    const path = url.pathname.slice(scope.length);
    const method = request.method;

    if (path === `${jobPath}/intake-drops`) {
      return Response.json({
        items: [],
        confirmation_email_ceiling_reached_at: null,
      } satisfies Schema["JobIntakeDrops"]);
    }
    if (path === `${jobPath}/stages`) {
      if (method === "GET") {
        const includeArchived = url.searchParams.get("include_archived") === "true";
        return Response.json({
          items: stages.filter((stage) => includeArchived || stage.archived_at === null),
        } satisfies Schema["PipelineStages"]);
      }
      if (method === "POST") {
        const body: Schema["CreatePipelineStage"] = await request.json();
        if (stages.filter(activeStage).length >= 20) return problem(409, "pipeline-conflict");
        const item = stage(nextId(), "active", null, "V", body.name);
        if (!place(item, body.after_stage_id ?? null)) return problem(422, "validation-failed");
        return Response.json(item, { status: 201 });
      }
    }

    const stagePath = `${jobPath}/stages/`;
    if (path.startsWith(stagePath)) {
      const [stageId, action] = path.slice(stagePath.length).split("/");
      const item = stages.find((stage) => stage.id === stageId);
      if (!item) return problem(404, "not-found");
      if (method === "PATCH" && action === undefined) {
        const body: Schema["UpdatePipelineStage"] = await request.json();
        const entries = body.entry_automations?.filter((entry) => entry.type !== "send_assessment");
        if (entries?.length !== body.entry_automations?.length) return problem(422, "validation-failed");
        if (body.name === null && item.default_key === null) return problem(422, "validation-failed");
        if ("after_stage_id" in body) {
          if (item.category !== "active" || item.archived_at !== null) {
            return problem(409, "pipeline-conflict");
          }
          if (!place(item, body.after_stage_id ?? null)) return problem(422, "validation-failed");
        }
        if (body.name !== undefined) item.name = body.name;
        if (entries !== undefined) {
          item.entry_automations = entries.map((automation) => ({
            ...automation,
            id: automation.id ?? nextId(),
          }));
        }
        return Response.json(item);
      }
      if (method === "POST" && action === "archive") {
        if (
          item.category !== "active" ||
          cardsIn(item.id).length > 0 ||
          (activeStage(item) && stages.filter(activeStage).length === 1)
        ) {
          return problem(409, "pipeline-conflict");
        }
        item.archived_at = initialTime;
        return Response.json(item);
      }
    }

    if (path === `${jobPath}/pipeline/events` && method === "GET") {
      // The contract fixture has no publisher. HTTP 204 ends an EventSource.
      return new Response(null, { status: 204 });
    }
    if (path === `${jobPath}/pipeline` && method === "GET") {
      const limit = Number(url.searchParams.get("limit_per_stage") ?? 50);
      if (!validLimit(limit)) return problem(422, "validation-failed");
      return Response.json({
        // The opaque position of the board read; the fixture has no event history.
        events_position: "fixture-events-position",
        job: { id: ids.job, title: "Example job", status: "open" },
        stages: stages
          .filter((stage) => stage.archived_at === null)
          .map((stage) => {
            const items = cardsIn(stage.id);
            return {
              stage,
              application_count: items.length,
              ...page(items, limit, null),
            };
          }),
      } satisfies Schema["PipelineBoard"]);
    }

    if (path === `${jobPath}/applications`) {
      if (method === "GET") {
        const stageId = url.searchParams.get("stage_id");
        if (!stageId) return problem(422, "validation-failed");
        if (!stages.some((stage) => stage.id === stageId)) return problem(404, "not-found");
        const limit = Number(url.searchParams.get("limit") ?? 50);
        if (!validLimit(limit)) return problem(422, "validation-failed");
        const result = page(cardsIn(stageId), limit, url.searchParams.get("cursor"));
        return result ? Response.json(result) : problem(400, "malformed-request");
      }
      if (method === "POST") {
        const body: Schema["CreatePipelineApplication"] = await request.json();
        const existing = [...applications.values()].find(
          (application) => application.candidate.id === body.candidate_id,
        );
        if (existing) {
          return problem(409, "application-exists", {
            application_id: existing.id,
          } satisfies Required<Pick<Schema["PipelineIntakeConflict"], "application_id">>);
        }
        const first = stages.find(activeStage);
        if (!first) return problem(409, "pipeline-not-ready");
        const enteredAt = tick();
        const newCard = card(nextId(), body.candidate_id, first.id, enteredAt);
        const created = {
          ...newCard,
          automation_runs: [],
          intake: null,
          source: "staff" as const,
          resume_document_id: null,
          distance: null,
          masked_fields: [],
          history: [transition(null, first.id, null, enteredAt)],
        };
        applications.set(created.id, created);
        return Response.json(created satisfies Application, { status: 201 });
      }
    }

    if (path === `${jobPath}/applications/move-stage` && method === "POST") {
      const body: Schema["MovePipelineApplications"] = await request.json();
      const target = stages.find((stage) => stage.id === body.to_stage_id);
      if (!target) return problem(422, "validation-failed");
      if (target.archived_at !== null) return problem(409, "pipeline-conflict");
      const distinct = new Set(body.items.map((item) => item.application_id));
      if (body.items.length < 1 || body.items.length > 100 || distinct.size !== body.items.length) {
        return problem(422, "validation-failed");
      }
      const moving: Application[] = [];
      const stale: Schema["StalePipelineApplication"][] = [];
      for (const item of body.items) {
        const app = applications.get(item.application_id);
        if (!app) return problem(422, "validation-failed");
        if (
          app.stage_id === target.id ||
          app.stage_id !== item.from_stage_id ||
          app.revision !== item.expected_revision
        ) {
          stale.push({ application_id: app.id, current_stage_id: app.stage_id, revision: app.revision });
        }
        moving.push(app);
      }
      if (stale.length > 0) return problem(409, "stage-conflict", { items: stale });
      const bulkMoveId = nextId();
      const movedAt = tick();
      return Response.json({
        bulk_move_id: bulkMoveId,
        items: moving.map((application) => move(application, target.id, bulkMoveId, movedAt)),
      } satisfies Schema["BulkStageMove"]);
    }

    const [, scorecardsOf] = /^\/applications\/([^/]+)\/scorecards$/.exec(path) ?? [];
    if (scorecardsOf && method === "GET") {
      const app = applications.get(scorecardsOf);
      if (!app) return problem(404, "not-found");
      return Response.json({
        application_id: app.id,
        candidate: { id: app.candidate.id, full_name: app.candidate.full_name ?? null },
        job: { id: app.job_id, title: "Pipeline test role" },
        stages: [],
      } satisfies Schema["ApplicationScorecards"]);
    }

    const [, applicationId, action] = /^\/applications\/([^/]+)(?:\/(move-stage))?$/.exec(path) ?? [];
    if (applicationId) {
      const app = applications.get(applicationId);
      if (!app) return problem(404, "not-found");
      if (method === "GET" && !action) return Response.json(app);
      if (method === "POST" && action === "move-stage") {
        const body: Schema["MovePipelineApplication"] = await request.json();
        const target = stages.find((stage) => stage.id === body.to_stage_id);
        if (!target || body.from_stage_id === target.id) return problem(422, "validation-failed");
        if (target.archived_at !== null) return problem(409, "pipeline-conflict");
        if (app.stage_id !== body.from_stage_id || app.revision !== body.expected_revision) {
          return problem(409, "stage-conflict", { current_stage_id: app.stage_id, revision: app.revision });
        }
        return Response.json(move(app, target.id, null, tick()));
      }
    }

    const [, candidateId] = /^\/candidates\/([^/]+)\/applications$/.exec(path) ?? [];
    if (candidateId && method === "GET") {
      const result = [...applications.values()]
        .filter((application) => application.candidate.id === candidateId)
        .map(
          ({
            history: _,
            automation_runs: _runs,
            intake: _intake,
            distance: _distance,
            masked_fields: _masked,
            ...card
          }) => card,
        );
      return Response.json({ items: result } satisfies Schema["CandidateApplications"]);
    }

    return problem(404, "not-found");
  };
}

const unscoredFit: Schema["FitEvaluation"] = {
  status: "not_scored",
  reason: "no_resume",
  score: null,
  score_100: null,
  tier: null,
  subscores: null,
  fit_raw: null,
  settings: null,
  criteria: [],
  resume_parse_id: null,
  ai_audit_entry_id: null,
  evaluated_at: null,
  distance: null,
  explanation: null,
};

/** Intercept pipeline requests only, leaving every other fixture and real request alone. */
export async function installPipelineFixture(page: Page, fetchPipeline = pipelineFixture()) {
  const matcher =
    /^\/v1\/business-units\/[^/]+\/(?:jobs\/[^/]+\/(?:pipeline|stages|applications|intake-drops)(?:\/.*)?|applications\/[^/]+(?:\/move-stage|\/scorecards)?|candidates\/[^/]+\/applications)$/;
  // The board reads the spam summary with the same mocked session as the pipeline.
  await page.route(
    (url) => /^\/v1\/business-units\/[^/]+\/jobs\/[^/]+\/spam-summary$/.test(url.pathname),
    (route) =>
      route.fulfill({
        json: { open_clusters: 0, applications_in_open_clusters: 0, can_review: false } satisfies Schema["SpamSummary"],
      }),
  );
  // The application drawer also reads the resume parses: answer that none exist.
  await page.route(
    (url) => /^\/v1\/business-units\/[^/]+\/candidates\/[^/]+\/resume-parses$/.test(url.pathname),
    (route) => route.fulfill({ json: { latest_parse_id: null, items: [] } satisfies Schema["ResumeParseList"] }),
  );
  // The application drawer also reads the fit: answer that there is none.
  await page.route(
    (url) => /^\/v1\/business-units\/[^/]+\/applications\/[^/]+\/fit$/.test(url.pathname),
    (route) => route.fulfill({ json: unscoredFit }),
  );
  await page.route(
    (url) => matcher.test(url.pathname),
    async (route) => {
      const request = route.request();
      const response = await fetchPipeline(
        new Request(request.url(), {
          method: request.method(),
          body: request.postData(),
        }),
      );
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: await response.text(),
      });
    },
  );
}
