// ATS-010 S5: sending AI interviews from the application drawer. The room and synthesis routes need
// an Enterprise API with a model, so the interview routes and the edition answer from this file; the
// unit, the job, the candidate, the application and the sign-in are real.

import type { Page, Route } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { type AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";
import { createActiveUnit, createOpenJob } from "./support/career-journey";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

type Schema = components["schemas"];

const id = (number: number) => `50000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
const AI = id(1);
const at = "2026-01-05T09:00:00Z";

function interview(application: string, stage: string, changes: Partial<Schema["Interview"]> = {}) {
  return {
    id: AI,
    application_id: application,
    stage_id: stage,
    kind: "ai_autonomous_voice",
    status: "invited",
    created_at: at,
    expires_at: "2026-01-12T09:00:00Z",
    attempts: { practice_used: 1, official_used: 0, max_practice: 3, max_official: 2 },
    completed_at: null,
    duration_ms: null,
    has_transcript: false,
    interviewer: null,
    locale: "en-US",
    opted_out_at: null,
    recording: null,
    speaker_labels: [],
    synthesis: null,
    ...changes,
  } satisfies Schema["Interview"];
}

function summary(row: Schema["Interview"]): Schema["InterviewSummary"] {
  const { application_id, completed_at, created_at, duration_ms, has_transcript, interviewer, kind, stage_id, status } =
    row;
  return {
    id: row.id,
    application_id,
    completed_at,
    created_at,
    duration_ms,
    has_recording: row.recording !== null,
    has_transcript,
    interviewer,
    kind,
    stage_id,
    status,
  };
}

const problem = (route: Route, status: number, body: Record<string, unknown>) =>
  route.fulfill({
    status,
    contentType: "application/problem+json",
    body: JSON.stringify({ title: "Refused", status, ...body }),
  });

async function setup(app: AppDriver, owner: OwnerApi) {
  await app.signIn();
  const { page } = app;
  const unit = await createActiveUnit(app, owner);
  const job = await createOpenJob(app, unit, "Senior Platform Reliability Engineer");
  const candidate = await owner.createCandidate(unit, {
    fullName: "Alexandra Example-Montgomery",
    email: uniqueEmail(app.account, "ai-staff"),
    locale: app.locale,
  });
  const origin = app.monitor.appOrigin;
  const created = await page.request.post(
    new URL(`v1/business-units/${unit}/jobs/${job.id}/applications`, app.monitor.apiBase).href,
    { headers: { Origin: origin }, data: { candidate_id: candidate } },
  );
  expect(created.status()).toBe(201);
  const card: Schema["PipelineApplicationCard"] = await created.json();
  return { unit, job: job.id, application: card.id, stage: card.stage_id };
}

type Seeded = Awaited<ReturnType<typeof setup>>;

/** The interview routes over one mutable state. */
async function mockInterviews(page: Page, seeded: Seeded, edition: Schema["EditionName"] = "enterprise") {
  const state = {
    rows: [] as Schema["Interview"][],
    calls: [] as string[],
    refuse: undefined as Record<string, unknown> | undefined,
    brokenDetail: false,
  };
  await page.route("**/v1/edition", (route) => route.fulfill({ json: { edition } }));
  await page.route(`**/applications/${seeded.application}/recorded-interviews`, (route) => {
    state.calls.push("list");
    return route.fulfill({ json: { items: state.rows.map(summary) } });
  });
  await page.route(`**/applications/${seeded.application}/recorded-interviews/ai`, (route) => {
    state.calls.push("send");
    if (state.refuse) return problem(route, 409, state.refuse);
    const row = interview(seeded.application, seeded.stage);
    state.rows = [row];
    return route.fulfill({ status: 201, json: row });
  });
  await page.route(new RegExp(`/recorded-interviews/${AI}(/(resend|cancel|attempts))?$`), (route) => {
    const action = new URL(route.request().url()).pathname.split("/").at(-1);
    state.calls.push(action === AI ? "detail" : String(action));
    const row = state.rows[0];
    if (action === "attempts") return route.fulfill({ json: { items: [] } });
    if (action === AI && state.brokenDetail) return problem(route, 500, { type: "about:blank" });
    if (state.refuse && action !== AI) return problem(route, 409, state.refuse);
    if (action === "cancel" && row) state.rows = [{ ...row, status: "cancelled" }];
    return route.fulfill({ json: state.rows[0] });
  });
  return state;
}

async function openDrawer(app: AppDriver, seeded: Seeded) {
  await app.open(`/jobs/${seeded.job}/pipeline`);
  await app.page.getByTestId(`application-open-${seeded.application}`).click();
  await expect(app.page.getByTestId("recorded-interviews")).toBeVisible();
}

/** Moves the application to an interview stage with a scorecard and puts `user` on its panel. */
async function joinPanel(app: AppDriver, seeded: Seeded, user: string) {
  const { request } = app.page;
  const headers = { Origin: app.monitor.appOrigin };
  const unit = new URL(`v1/business-units/${seeded.unit}/`, app.monitor.apiBase).href;
  const application = `${unit}applications/${seeded.application}`;
  const { items }: { items: Schema["PipelineStage"][] } = await (
    await request.get(`${unit}jobs/${seeded.job}/stages`)
  ).json();
  const stage = items.find((item) => item.default_key === "interview")?.id;
  const template = await request.put(`${unit}jobs/${seeded.job}/stages/${stage}/scorecard-template`, {
    headers,
    data: { attributes: [{ id: id(10), name: "Teamwork", description: "", criterion_id: null }] },
  });
  expect(template.status()).toBe(200);
  const card: Schema["PipelineApplicationCard"] = await (await request.get(application)).json();
  const moved = await request.post(`${application}/move-stage`, {
    headers,
    data: { from_stage_id: seeded.stage, to_stage_id: stage, expected_revision: card.revision },
  });
  expect(moved.status()).toBe(200);
  const panel = await request.put(`${application}/stages/${stage}/panel`, { headers, data: { user_ids: [user] } });
  expect(panel.status()).toBe(200);
}

/** Answers `GET /v1/me` with the owner's permissions in the unit, without `removed`. */
async function without(page: Page, unit: string, removed: string[]) {
  await page.route("**/v1/me", async (route) => {
    const response = await route.fetch();
    const me: Schema["Me"] = await response.json();
    const held = me.permissions.business_units[unit] ?? [];
    me.permissions.business_units[unit] = held.filter((permission) => !removed.includes(permission));
    await route.fulfill({ response, json: me });
  });
}

/** Serves a recording with byte ranges, which a player needs to seek. */
function serveMedia(route: Route, media: Buffer) {
  const range = /bytes=(\d+)-(\d*)/.exec(route.request().headers().range ?? "");
  const start = Number(range?.[1] ?? 0);
  const end = range?.[2] ? Number(range[2]) : media.length - 1;
  return route.fulfill({
    status: range ? 206 : 200,
    body: media.subarray(start, end + 1),
    contentType: "video/webm",
    headers: {
      "accept-ranges": "bytes",
      ...(range ? { "content-range": `bytes ${start}-${end}/${media.length}` } : {}),
    },
  });
}

const confirm = async (page: Page, action: "resend" | "cancel") => {
  await page.getByTestId(`ai-${action}-${AI}`).click();
  await animationsFinished(page);
  await page.getByTestId("ai-confirm").click();
  // A dialog that is opened again while it still closes ends up under its own overlay.
  await expect(page.getByRole("alertdialog")).toHaveCount(0);
};

test("a recruiter sends, resends and cancels an AI interview", async ({ app, account, page }, info) => {
  test.setTimeout(180_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const seeded = await setup(app, owner);
    const state = await mockInterviews(page, seeded);
    await openDrawer(app, seeded);
    await expect(page.getByTestId("interview-consent")).toBeVisible();

    const api = new URL(`v1/business-units/${seeded.unit}/`, app.monitor.apiBase).href;
    const sendUrl = `${api}applications/${seeded.application}/recorded-interviews/ai`;
    // Another recruiter's invitation: the refusal is shown and the list is read again.
    state.refuse = { type: "urn:talvoro:problem:interview-already-open", interview_id: AI };
    app.monitor.expectErrorResponse({ url: sendUrl, status: 409 });
    await page.getByTestId("ai-send").click();
    await expect(page.getByTestId("ai-notice")).toHaveText(app.t("interviews.ai.duplicate"));

    state.refuse = undefined;
    await page.getByTestId("ai-send").click();
    await expect(page.getByTestId("ai-notice")).toHaveText(app.t("interviews.ai.sent"));
    const card = page.getByTestId(`ai-interview-${AI}`);
    await expect(card).toBeVisible();
    // The card is the only row of this interview, and it opens its page.
    await expect(page.getByTestId(`interview-open-${AI}`)).toHaveCount(1);
    await expect(card.getByTestId(`interview-open-${AI}`)).toBeVisible();

    for (const width of [1440, 1280, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 720 });
      await card.scrollIntoViewIfNeeded();
      await animationsFinished(page);
      expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)).toBeLessThanOrEqual(
        0,
      );
      await page.screenshot({ path: info.outputPath(`drawer-${width}.png`) });
    }
    await page.setViewportSize({ width: 1280, height: 720 });
    expect(await findContrastFailures(page, '[data-testid="pipeline-application-sheet"]')).toEqual([]);

    await confirm(page, "resend");
    await expect(page.getByTestId("ai-notice")).toHaveText(app.t("interviews.ai.resent"));

    state.refuse = { type: "urn:talvoro:problem:interview-state-conflict" };
    app.monitor.expectErrorResponse({ url: `${api}recorded-interviews/${AI}/cancel`, status: 409 });
    await confirm(page, "cancel");
    await expect(page.getByTestId("ai-notice")).toHaveText(app.t("interviews.ai.conflict"));

    state.refuse = undefined;
    await confirm(page, "cancel");
    await expect(page.getByTestId("ai-notice")).toHaveText(app.t("interviews.ai.revoked"));
    await expect(card).toContainText(app.t("interviews.ai.states.cancelled"));
    expect(state.calls.filter((call) => ["send", "resend", "cancel"].includes(call))).toEqual([
      "send",
      "send",
      "resend",
      "cancel",
      "cancel",
    ]);

    // A detail that cannot be read asks to try again, and the reload recovers.
    state.brokenDetail = true;
    app.monitor.expectErrorResponse({ url: `${api}recorded-interviews/${AI}`, status: 500 });
    await page.reload();
    await expect(page.getByTestId("ai-load-error")).toBeVisible({ timeout: 30_000 });
    await expect(page.getByTestId("ai-interview")).toHaveCount(0);
    state.brokenDetail = false;
    await page.getByTestId("ai-load-error").getByRole("button").click();
    await expect(card).toBeVisible();

    await card.getByTestId(`interview-open-${AI}`).click();
    await expect(page.getByTestId("interview-page")).toContainText(app.t("interviews.recorded.aiEnded"));
  } finally {
    await owner.dispose();
  }
});

test("who sees the controls depends on the permissions and the edition", async ({ app, account, page }) => {
  test.setTimeout(180_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const seeded = await setup(app, owner);
    const state = await mockInterviews(page, seeded);

    // `interviews.manage` alone: no read is sent, and the session's own write is shown.
    await without(page, seeded.unit, ["interviews.read"]);
    await openDrawer(app, seeded);
    await page.getByTestId("ai-send").click();
    await expect(page.getByTestId("ai-notice")).toHaveText(app.t("interviews.ai.sent"));
    await expect(page.getByTestId(`ai-interview-${AI}`)).toBeVisible();
    await expect(page.getByTestId(`interview-open-${AI}`)).toHaveCount(0);
    expect(state.calls).toEqual(["send"]);

    // A panelist keeps the list row and gets no controls.
    const me: Schema["Me"] = await (await page.request.get(new URL("v1/me", app.monitor.apiBase).href)).json();
    await joinPanel(app, seeded, String(me.user?.id));
    await page.unroute("**/v1/me");
    await without(page, seeded.unit, ["interviews.read", "interviews.manage"]);
    // The drawer is part of the address, so a reload opens it again.
    await page.reload();
    await expect(page.getByTestId(`interview-open-${AI}`)).toBeVisible();
    await expect(page.getByTestId("ai-interview")).toHaveCount(0);

    // The Community Edition has no controls.
    await page.unroute("**/v1/me");
    await page.unroute("**/v1/edition");
    // The drawer is part of the address, so a reload opens it again.
    await page.reload();
    await expect(page.getByTestId(`interview-open-${AI}`)).toBeVisible();
    await expect(page.getByTestId("ai-interview")).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});

test("a citation moves the player of an AI interview", async ({ app, account, page }) => {
  test.setTimeout(180_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const seeded = await setup(app, owner);
    const state = await mockInterviews(page, seeded);
    const attribute = id(10);
    const done = interview(seeded.application, seeded.stage, {
      status: "ready",
      has_transcript: true,
      duration_ms: 4000,
      recording: { content_type: "video/webm", size_bytes: 1000 },
    });
    state.rows = [{ ...done, synthesis: { id: id(20), status: "completed" } as never }];
    const media = await readFile(fileURLToPath(new URL("./fixtures/interview/sample.webm", import.meta.url)));
    const segments = [{ segment_id: 1, start_ms: 2000, end_ms: 3000, speaker: "candidate", text: "First point." }];
    await page.route(`**/recorded-interviews/${AI}/recording`, (route) => serveMedia(route, media));
    await page.route(`**/recorded-interviews/${AI}/transcript**`, (route) =>
      route.fulfill({ json: { segments, matches: [] } }),
    );
    await page.route(`**/recorded-interviews/${AI}/synthesis`, (route) =>
      route.fulfill({
        json: {
          id: id(20),
          status: "completed",
          truncated: false,
          template: [{ id: attribute, name: "Teamwork" }],
          items: [
            {
              attribute_id: attribute,
              suggested_rating: null,
              evidence: [
                {
                  statement: "Worked with the team.",
                  polarity: "supporting",
                  citations: [{ segment_id: 1, start_ms: 2000, end_ms: 3000, quote: "First point." }],
                },
              ],
            },
          ],
        },
      }),
    );
    // The candidate consented to the recording, as every AI interview requires.
    await page.route(/\/candidates\/[^/]+$/, async (route) => {
      const response = await route.fetch();
      const candidate: Schema["CandidateBody"] = await response.json();
      candidate.consents.interview_recording.status = "active";
      await route.fulfill({ response, json: candidate });
    });
    await openDrawer(app, seeded);
    await page.getByTestId(`interview-open-${AI}`).click();
    const player = page.getByTestId("interview-player");
    await expect.poll(() => player.evaluate((video: HTMLVideoElement) => video.readyState)).toBeGreaterThan(0);
    await page.getByTestId(`interview-citation-${attribute}-1-0-0`).click();
    await expect(page.getByTestId("segment-1")).toHaveAttribute("aria-current", "true");
    await expect.poll(() => player.evaluate((video: HTMLVideoElement) => video.currentTime)).toBe(2);
  } finally {
    await owner.dispose();
  }
});
