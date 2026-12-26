// What the board and the scorecard say when a write is refused for an erased candidate, or when the
// answer to a stored write is lost.

import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { type AppDriver, expect, test } from "./support/app-test";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

/** Sends the write to the server, then loses its answer. */
async function loseAnswer(app: AppDriver, url: string, status: number) {
  app.monitor.expectFailedRequest(url);
  await app.page.route(
    url,
    async (route) => {
      const saved = await route.fetch({ maxRetries: 0 });
      expect(saved.status(), "the write was stored").toBe(status);
      await route.abort("connectionreset");
    },
    { times: 1 },
  );
}

async function setUp(app: AppDriver, owner: OwnerApi, names: string[]) {
  const { page } = app;
  const headers = { Origin: app.monitor.appOrigin };
  const unit = await owner.createUnit(`Outcomes ${randomUUID().slice(0, 8)}`);
  const member = (name: string, role: "recruiter" | "hiring_manager" | "interviewer") =>
    owner.createUser(name, "member", [{ business_unit_id: unit, role }]);
  const recruiter = await member("outcomes-recruiter", "recruiter");
  const approver = await member("outcomes-manager", "hiring_manager");
  const interviewer = await member("outcomes-interviewer", "interviewer");
  const candidates: string[] = [];
  for (const fullName of names) {
    candidates.push(
      await owner.createCandidate(unit, {
        fullName,
        email: `outcomes-${randomUUID()}@example.test`,
        locale: app.locale,
      }),
    );
  }
  const job = await openJob(app, unit, recruiter, approver);
  const applications: Schema["PipelineApplication"][] = [];
  for (const candidate of candidates) {
    const created = await page.request.post(`${job.url}/applications`, { headers, data: { candidate_id: candidate } });
    expect(created.status()).toBe(201);
    applications.push(await created.json());
  }
  const unitUrl = job.url.slice(0, job.url.indexOf("/jobs/"));
  return { unit, job, unitUrl, candidates, applications, interviewer, headers };
}

const column = (page: Page, stage: string) => page.getByTestId(`pipeline-column-${stage}`);

test("a move whose answer is lost is reported as unconfirmed and the board is read again", async ({
  app,
  page,
  account,
}) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const { job, unitUrl, applications } = await setUp(app, owner, ["Jordan Example"]);
    const id = applications[0]?.id as string;
    await app.open(job.path);
    await loseAnswer(app, `${unitUrl}/applications/${id}/move-stage`, 200);
    await page.getByTestId(`pipeline-move-${id}`).click();
    await page.getByTestId(`pipeline-move-${id}-${job.stage("screening")}`).click();

    await expect(page.getByTestId("pipeline-move-error")).toHaveText(app.t("pipeline.error.moveUnconfirmed"));
    await expect(column(page, job.stage("screening")).getByTestId(`pipeline-card-${id}`)).toBeVisible();
  } finally {
    await owner.dispose();
  }
});

test("a bulk move with an erased candidate moves nothing, and that card leaves the selection", async ({
  app,
  page,
  account,
}) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const { unit, job, candidates, applications } = await setUp(app, owner, ["Jordan Example", "Morgan Example"]);
    const [erased, kept] = applications.map(({ id }) => id) as [string, string];
    await app.open(job.path);
    for (const id of [erased, kept]) await page.getByTestId(`pipeline-select-${id}`).click();
    await owner.eraseCandidate(unit, candidates[0] as string);

    const bulk = async () => {
      await page.getByTestId("pipeline-bulk-move").click();
      await page.getByTestId(`pipeline-bulk-to-${job.stage("screening")}`).click();
    };
    app.monitor.expectErrorResponse({ url: `${job.url}/applications/move-stage`, status: 410 });
    await bulk();
    await expect(page.getByTestId("pipeline-move-error")).toHaveText(app.t("pipeline.error.erasedInSelection"));
    await expect(page.getByTestId(`pipeline-select-${erased}`)).not.toBeChecked();
    await expect(page.getByTestId(`pipeline-select-${kept}`)).toBeChecked();

    await bulk();
    await expect(column(page, job.stage("screening")).getByTestId(`pipeline-card-${kept}`)).toBeVisible();
    await expect(page.getByTestId("pipeline-move-error")).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});

test("a scorecard whose answer is lost shows as submitted", async ({ app, page, account }) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const { job, unitUrl, applications, interviewer, headers } = await setUp(app, owner, ["Jordan Example"]);
    const id = applications[0]?.id as string;
    const stage = job.stage("applied");
    const template = await page.request.put(`${job.url}/stages/${stage}/scorecard-template`, {
      headers,
      data: { attributes: [{ name: "Problem solving" }] },
    });
    expect(template.status()).toBe(200);
    const panel = await page.request.put(`${unitUrl}/applications/${id}/stages/${stage}/panel`, {
      headers,
      data: { user_ids: [interviewer.id] },
    });
    expect(panel.status()).toBe(200);

    await signInAs(page, app.monitor.appOrigin, interviewer);
    await app.open("/interviews");
    await page
      .getByTestId("interviews-requested")
      .getByTestId(/^interviews-request-/)
      .click();
    await page.getByTestId("scorecard-recommendation-choice-yes").click();
    await page.getByTestId("scorecard-submit").click();
    await loseAnswer(app, `${unitUrl}/applications/${id}/stages/${stage}/scorecard`, 201);
    await page.getByTestId("scorecard-confirm").click();

    await expect(page.getByTestId(`scorecard-submission-${interviewer.id}`)).toBeVisible();
    await expect(page.getByTestId("scorecard-form")).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});
