import type { Locator, Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppDriver } from "./support/app-test";
import { expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";
import { type CreatedUser, OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

async function choose(page: Page, trigger: string, option: string) {
  await page.getByTestId(trigger).click();
  await page.getByTestId(option).click();
}

async function expectInsideDialog(dialog: Locator, control: Locator) {
  await expect(control).toBeVisible();
  const bounds = await dialog.boundingBox();
  const box = await control.boundingBox();
  if (!bounds || !box) throw new Error("The intake dialog or control is missing.");
  expect(box.x).toBeGreaterThanOrEqual(bounds.x);
  expect(box.y).toBeGreaterThanOrEqual(bounds.y);
  expect(box.x + box.width).toBeLessThanOrEqual(bounds.x + bounds.width);
  expect(box.y + box.height).toBeLessThanOrEqual(bounds.y + bounds.height);
  await expect(control).toBeInViewport({ ratio: 1 });
}

async function expectUncheckedBoundary(checkbox: Locator) {
  await expect(checkbox).toBeEnabled();
  await expect(checkbox).not.toBeChecked();
  const ratio = await checkbox.evaluate((element) => {
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = 1;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    if (!context) throw new Error("No canvas context for contrast measurement.");
    const luminance = () => {
      const [r, g, b] = Array.from(context.getImageData(0, 0, 1, 1).data).map((value) => {
        const s = value / 255;
        return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * (r ?? 0) + 0.7152 * (g ?? 0) + 0.0722 * (b ?? 0);
    };
    const paint = (color: string) => {
      context.fillStyle = color;
      context.fillRect(0, 0, 1, 1);
    };
    const ancestors: Element[] = [];
    for (let parent = element.parentElement; parent; parent = parent.parentElement) ancestors.unshift(parent);
    paint("white");
    for (const ancestor of ancestors) paint(getComputedStyle(ancestor).backgroundColor);
    const surrounding = luminance();
    const style = getComputedStyle(element);
    if (style.borderTopStyle === "none" || Number.parseFloat(style.borderTopWidth) === 0) return 1;
    paint(style.backgroundColor);
    paint(style.borderTopColor);
    const boundary = luminance();
    return (Math.max(surrounding, boundary) + 0.05) / (Math.min(surrounding, boundary) + 0.05);
  });
  expect(ratio, "unchecked control boundary contrast against surrounding surface").toBeGreaterThanOrEqual(3);
}

async function drag(page: Page, handle: Locator, target: Locator) {
  await handle.scrollIntoViewIfNeeded();
  const start = await handle.boundingBox();
  const end = await target.boundingBox();
  if (!start || !end) throw new Error("Pipeline drag target or handle is missing.");
  await page.mouse.move(start.x + start.width / 2, start.y + start.height / 2);
  await page.mouse.down();
  await page.mouse.move(start.x + start.width / 2 - 12, start.y + start.height / 2, { steps: 2 });
  await page.mouse.move(end.x + 16, end.y + 16, { steps: 12 });
  await page.mouse.up();
}

async function openJob(app: AppDriver, unit: string, recruiter: CreatedUser, approver: CreatedUser) {
  const { page } = app;
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const jobs = new URL(`v1/business-units/${unit}/jobs`, app.monitor.apiBase).toString();
  await signInAs(page, origin, recruiter);
  app.signedIn();
  const draft = {
    title: "Pipeline test role",
    contract_type: "clt",
    location_city: "Campinas",
    location_subdivision_code: "BR-SP",
    description: "Build reliable software for the recruiting team.",
    requirements_json: { criteria: [{ name: "Software development", weight: 100 }] },
  } satisfies Schema["CreateJob"];
  const created = await page.request.post(jobs, { headers, data: draft });
  expect(created.status(), "create pipeline job").toBe(201);
  const { id }: Schema["JobBody"] = await created.json();
  const url = `${jobs}/${id}`;
  const submitted = await page.request.post(`${url}/submit`, { headers });
  expect(submitted.status(), "submit the ready job").toBe(200);
  const submittedJob: Schema["JobBody"] = await submitted.json();
  const approvalId = submittedJob.pending_approval?.id;
  expect(approvalId, "approval ID").toBeTruthy();
  await signInAs(page, origin, approver);
  const approval = await page.request.post(`${url}/approve`, { headers, data: { approval_id: approvalId } });
  expect(approval.status(), "approve the pipeline job").toBe(200);
  await signInAs(page, origin, recruiter);
  const stageResponse = await page.request.get(`${url}/stages`);
  expect(stageResponse.status()).toBe(200);
  const pipeline: Schema["PipelineStages"] = await stageResponse.json();
  const stage = (key: Schema["PipelineStageDefaultKey"]) => {
    const match = pipeline.items.find((item) => item.default_key === key);
    if (!match) throw new Error(`Job has no ${key} stage.`);
    return match.id;
  };
  return { id, url, path: `/jobs/${id}/pipeline`, stage };
}

test("recruiters intake and move applications, manage stages, and reconcile stale moves", async ({
  app,
  page,
  browser,
  account,
  appLocale,
  appTheme,
}, info) => {
  test.setTimeout(180_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const second = await browser.newContext({ baseURL: app.monitor.appOrigin, colorScheme: appTheme });
  try {
    const unit = await owner.createUnit(`Pipeline ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("pipeline-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const peer = await owner.createUser("pipeline-peer", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const approver = await owner.createUser("pipeline-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const interviewer = await owner.createUser("pipeline-interviewer", "member", [
      { business_unit_id: unit, role: "interviewer" },
    ]);
    const candidateEmail = `pipeline-candidate-${randomUUID()}@recruiting-team-with-a-long-mail-domain.example.test`;
    const candidate = await owner.createCandidate(unit, {
      fullName: "Jordan Example",
      email: candidateEmail,
      locale: appLocale,
    });
    const job = await openJob(app, unit, recruiter, approver);
    const applied = page.getByTestId(`pipeline-column-${job.stage("applied")}`);
    const screening = page.getByTestId(`pipeline-column-${job.stage("screening")}`);
    const card = (id: string) => page.getByTestId(`pipeline-card-${id}`);
    const moveTo = async (surface: Page, id: string, to: string) => {
      await choose(surface, `pipeline-move-${id}`, `pipeline-move-${id}-${to}`);
    };

    await app.open("/pipeline");
    await page.getByTestId(`pipeline-job-${job.id}`).click();
    await expect(page).toHaveURL(job.path);
    await expect(applied.getByRole("heading")).toHaveText(app.t("pipeline.stages.applied"));
    await page.getByTestId("pipeline-add-candidate").click();
    const dialog = page.getByTestId("pipeline-intake-dialog");
    const originalViewport = page.viewportSize();
    if (!originalViewport) throw new Error("The browser has no configured viewport.");
    const select = page.getByTestId("pipeline-candidate-select");
    const createCandidate = page.getByTestId("pipeline-create-candidate");
    const submit = page.getByTestId("pipeline-intake-submit");
    await choose(page, "pipeline-candidate-select", `pipeline-candidate-option-${candidate}`);
    await expect(select).toContainText(candidateEmail);
    for (const viewport of [
      { width: 1440, height: 900 },
      { width: 1024, height: 768 },
      { width: 768, height: 768 },
      { width: 390, height: 600 },
    ]) {
      await page.setViewportSize(viewport);
      await animationsFinished(page);
      for (const control of [page.getByTestId("pipeline-candidate-search"), select, createCandidate, submit]) {
        await expectInsideDialog(dialog, control);
        await expect(control).toBeEnabled();
      }
      await createCandidate.click({ trial: true });
      await submit.click({ trial: true });
      await page.screenshot({ path: info.outputPath(`pipeline-intake-${viewport.width}.png`) });
    }
    await submit.click();
    await page.setViewportSize(originalViewport);
    await expect(applied.getByText("Jordan Example", { exact: true })).toBeVisible();

    await page.getByTestId("pipeline-add-candidate").click();
    await page.getByTestId("pipeline-create-candidate").click();
    await page.getByTestId("field-candidate-full-name").fill("Morgan Example");
    await page.getByTestId("field-candidate-email").fill(uniqueEmail(account, "pipeline-new"));
    await page.getByTestId("candidate-create-submit").click();
    await expect(applied.getByText("Morgan Example", { exact: true })).toBeVisible();

    const boardResponse = await page.request.get(`${job.url}/pipeline`);
    expect(boardResponse.status()).toBe(200);
    const initial: Schema["PipelineBoard"] = await boardResponse.json();
    const first = initial.stages.flatMap((column) => column.items).find((item) => item.candidate.id === candidate);
    const next = initial.stages
      .flatMap((column) => column.items)
      .find((item) => item.candidate.full_name === "Morgan Example");
    if (!first || !next) throw new Error("Intake did not create both applications.");
    const selection = card(first.id).getByTestId(`pipeline-select-${first.id}`);
    await expectUncheckedBoundary(selection);
    await selection.focus();
    await page.keyboard.press("Space");
    await expect(selection).toBeChecked();
    await page.keyboard.press("Space");
    await expect(selection).not.toBeChecked();
    await drag(page, page.getByTestId(`drag-${first.id}`), screening);
    await expect(screening.getByTestId(`pipeline-card-${first.id}`)).toBeVisible();
    const keyboardHandle = page.getByTestId(`drag-${next.id}`);
    await expect(keyboardHandle).toBeEnabled();
    await keyboardHandle.focus();
    await expect(keyboardHandle).toBeFocused();
    await page.keyboard.press("Space");
    await expect(page.getByRole("status").filter({ hasText: app.t("pipeline.pickedUp") })).toHaveCount(1);
    await expect(page.getByTestId("pipeline-drag-overlay")).toBeVisible();
    await page.keyboard.press("ArrowRight");
    await expect(
      page
        .getByRole("status")
        .filter({ hasText: app.t("pipeline.targetStage", { stage: app.t("pipeline.stages.screening") }) }),
    ).toHaveCount(1);
    await page.keyboard.press("Space");
    await expect(screening.getByTestId(`pipeline-card-${next.id}`)).toBeVisible();
    await expect(page.getByTestId(`drag-${next.id}`)).not.toHaveAttribute("aria-disabled", "true");
    await page.reload();
    for (const item of [first, next]) {
      await expect(screening.getByTestId(`pipeline-card-${item.id}`)).toBeVisible();
      await page.getByTestId(`application-open-${item.id}`).click();
      await expect(page.getByTestId("pipeline-history-entry")).toHaveCount(2);
      await page.keyboard.press("Escape");
      await expect(page.getByTestId("pipeline-application-sheet")).toBeHidden();
    }

    const other = await second.newPage();
    await signInAs(other, app.monitor.appOrigin, peer);
    await page.getByTestId("pipeline-stage-settings").click();
    const stagesUrl = `${job.url}/stages`;
    const dropFirstCreateResponse = (url: URL) => url.toString() === stagesUrl;
    await page.route(dropFirstCreateResponse, async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      const saved = await route.fetch({ maxRetries: 0 });
      expect(saved.status()).toBe(201);
      await route.fulfill({
        status: 503,
        contentType: "application/problem+json",
        json: { type: "urn:talvoro:problem:outcome-unknown", title: "Outcome Unknown", status: 503 },
      });
    });
    await page.getByTestId("pipeline-stage-add").click();
    await page.getByTestId("pipeline-stage-name").fill("Technical test");
    await choose(page, "pipeline-stage-after", `pipeline-stage-after-${job.stage("screening")}`);
    app.monitor.expectErrorResponse({ url: stagesUrl, status: 503 });
    await page.getByTestId("pipeline-stage-save").click();
    await expect(page.getByTestId("pipeline-stage-error")).toHaveText(app.t("pipeline.error.stageCreateUncertain"));
    await page.unroute(dropFirstCreateResponse);
    await page.reload();
    await page.getByTestId("pipeline-stage-add").click();
    await expect(page.getByTestId("pipeline-stage-error")).toHaveText(app.t("pipeline.error.stageCreateUncertain"));
    await expect(page.getByTestId("pipeline-stage-name")).toHaveValue("Technical test");
    await expect(page.getByTestId("pipeline-stage-after")).toContainText(app.t("pipeline.stages.screening"));
    const replay = page.waitForResponse(
      (response) => response.url() === stagesUrl && response.request().method() === "POST",
    );
    await page.getByTestId("pipeline-stage-save").click();
    expect((await replay).status()).toBe(200);
    const stages = page.getByRole("listitem").filter({ has: page.getByTestId(/^pipeline-stage-rename-/) });
    const added = stages.filter({ hasText: "Technical test" });
    await expect(added).toHaveCount(1);
    const audit = await owner.readJobAudit(job.id, "pipeline.stage_created");
    expect(audit.items).toHaveLength(1);
    expect(audit.next_cursor).toBeNull();
    await added.getByTestId(/^pipeline-stage-rename-/).click();
    await page.getByTestId("pipeline-stage-name").fill("Technical exercise");
    await page.getByTestId("pipeline-stage-save").click();
    await expect(stages.nth(1).getByRole("heading")).toHaveText(app.t("pipeline.stages.screening"));
    await expect(stages.nth(2).getByRole("heading")).toHaveText("Technical exercise");

    const renamed = stages.filter({ hasText: "Technical exercise" });
    const row = await renamed.getAttribute("data-testid");
    if (!row) throw new Error("The new stage has no identifier.");
    const stageUrl = `${stagesUrl}/${row.replace("pipeline-stage-", "")}`;
    await renamed.getByTestId(/^pipeline-stage-reorder-/).click();
    await choose(page, "pipeline-stage-after", "pipeline-stage-after-first");
    await page.getByTestId("pipeline-stage-save").click();
    await expect(stages.first().getByRole("heading")).toHaveText("Technical exercise");

    const headers = { Origin: app.monitor.appOrigin };
    const savedEmail = await other.request.patch(stageUrl, {
      headers,
      data: { entry_automations: [{ type: "send_candidate_email", subject: "Stage update", body: "Thank you." }] },
    });
    expect(savedEmail.status()).toBe(200);
    await page.reload();
    await renamed.getByTestId(/^pipeline-stage-automation-/).click();
    await expect(page.getByTestId("pipeline-automation-subject-0")).toHaveValue("Stage update");
    const removedEmail = await other.request.patch(stageUrl, { headers, data: { entry_automations: [] } });
    expect(removedEmail.status()).toBe(200);
    await page.getByTestId("pipeline-automation-add").click();
    await choose(page, "pipeline-automation-type-1", "pipeline-automation-users-1");
    const recipient = page.getByTestId(`pipeline-automation-recipient-1-${peer.id}`);
    await expect(recipient).toBeVisible();
    await animationsFinished(page);
    await expectUncheckedBoundary(recipient);
    await page.screenshot({ path: info.outputPath("pipeline-recipient.png") });
    await recipient.click();
    app.monitor.expectErrorResponse({ url: stageUrl, status: 409 });
    await page.getByTestId("pipeline-automation-save").click();
    await expect(page.getByTestId("pipeline-stage-error")).toHaveText(app.t("pipeline.error.automationChanged"));
    await expect(page.getByTestId("pipeline-automation-save")).toBeDisabled();
    await page.getByTestId("pipeline-automation-reload").click();
    await expect(page.getByTestId("pipeline-automation-subject-0")).toHaveCount(0);
    await expect(page.getByTestId("pipeline-automation-reload")).toHaveCount(0);
    await page.getByTestId("pipeline-automation-add").click();
    await choose(page, "pipeline-automation-type-0", "pipeline-automation-users-0");
    await page.getByTestId(`pipeline-automation-recipient-0-${peer.id}`).click();
    await page.getByTestId("pipeline-automation-save").click();
    await expect(page.getByTestId("pipeline-automation-dialog")).toBeHidden();
    await page.reload();
    await renamed.getByTestId(/^pipeline-stage-automation-/).click();
    await expect(page.getByTestId(`pipeline-automation-recipient-0-${peer.id}`)).toBeChecked();
    const savedList: Schema["PipelineStages"] = await (await other.request.get(stagesUrl)).json();
    const updated = savedList.items.find(({ id }) => stageUrl.endsWith(id));
    expect(updated?.entry_automations).toEqual([{ id: expect.any(String), type: "notify_users", user_ids: [peer.id] }]);
    await page.getByTestId("pipeline-automation-cancel").click();

    await page.getByTestId(`pipeline-stage-archive-${job.stage("screening")}`).click();
    app.monitor.expectErrorResponse({ url: `${stagesUrl}/${job.stage("screening")}/archive`, status: 409 });
    await page.getByTestId("pipeline-stage-save").click();
    await expect(page.getByTestId("pipeline-stage-error")).toHaveText(app.t("pipeline.error.stageHasApplications"));
    await page.getByTestId("pipeline-stage-cancel").click();
    await renamed.getByTestId(/^pipeline-stage-archive-/).click();
    await page.getByTestId("pipeline-stage-save").hover();
    await animationsFinished(page);
    expect(await findContrastFailures(page, '[data-testid="pipeline-stage-archive-dialog"]')).toEqual([]);
    await page.getByTestId("pipeline-stage-save").click();
    await expect(page.getByTestId(row)).toContainText(app.t("pipeline.settings.archived"));
    await expect(page.getByTestId(row).getByTestId(/^pipeline-stage-archive-/)).toHaveCount(0);
    await page.getByTestId("pipeline-settings-back").click();
    await expect(screening.getByTestId(`pipeline-card-${first.id}`)).toBeVisible();
    await page.screenshot({ path: info.outputPath("pipeline-board.png") });

    await other.goto(job.path);
    if (appLocale !== "en-US") {
      await choose(other, "locale-switcher", `locale-option-${appLocale}`);
    }
    await expect(other.locator("html")).toHaveAttribute("lang", appLocale);
    await expect(
      other.getByTestId(`pipeline-column-${job.stage("screening")}`).getByTestId(`pipeline-card-${first.id}`),
    ).toBeVisible();
    for (const item of [first, next]) await card(item.id).getByTestId(`pipeline-select-${item.id}`).click();
    await choose(page, "pipeline-bulk-move", `pipeline-bulk-to-${job.stage("rejected")}`);
    const rejected = page.getByTestId(`pipeline-column-${job.stage("rejected")}`);
    await expect(rejected.getByTestId(/^pipeline-card-/)).toHaveCount(2);
    await expect(page.getByTestId("pipeline-bulk-move")).toHaveCount(0);

    const conflict = other.waitForResponse((response) =>
      response.url().endsWith(`/applications/${first.id}/move-stage`),
    );
    await moveTo(other, first.id, job.stage("interview"));
    expect((await conflict).status()).toBe(409);
    await expect(other.getByTestId("pipeline-move-error")).toContainText(app.t("pipeline.error.stageConflict"));
    await expect(
      other.getByTestId(`pipeline-column-${job.stage("rejected")}`).getByTestId(`pipeline-card-${first.id}`),
    ).toBeVisible();

    await app.open(`/candidates/${candidate}`);
    await expect(page.getByTestId(`candidate-application-${first.id}`)).toBeVisible();
    await page.getByTestId("candidate-add-to-job").click();
    await choose(page, "pipeline-open-job-select", `pipeline-open-job-${job.id}`);
    app.monitor.expectErrorResponse({ url: `${job.url}/applications`, status: 409 });
    await page.getByTestId("candidate-add-to-job-submit").click();
    await page.getByTestId("pipeline-existing-application").click();
    await expect(page.getByTestId("pipeline-application-sheet")).toBeVisible();

    await signInAs(page, app.monitor.appOrigin, approver);
    await page.goto(job.path);
    await expect(page.getByTestId("pipeline-board")).toBeVisible();
    await expect(page.getByTestId("pipeline-stage-settings")).toHaveCount(0);
    await page.goto(`${job.path}/settings`);
    await expect(page.getByTestId("forbidden-page")).toBeVisible();

    await signInAs(page, app.monitor.appOrigin, interviewer);
    await app.open(`/jobs/${job.id}`);
    await expect(page.getByTestId("job-pipeline-link")).toHaveCount(0);
    await expect(page.getByTestId("nav-pipeline")).toHaveCount(0);
    await page.goto(job.path);
    await expect(page.getByTestId("forbidden-page")).toBeVisible();
  } finally {
    await second.close();
    await owner.dispose();
  }
});

function seedVolume(organization: string, unit: string, job: string, stage: string, user: string) {
  // The input IDs come from the isolated test tenant's API. psql variables quote them as literals.
  const database = process.env.DATABASE_URL;
  if (!database) throw new Error("Pipeline volume E2E requires a dedicated test database.");
  const parsed = new URL(database);
  execFileSync(
    "psql",
    [
      "-X",
      "-q",
      "-v",
      "ON_ERROR_STOP=1",
      "-v",
      `organization=${organization}`,
      "-v",
      `unit=${unit}`,
      "-v",
      `job=${job}`,
      "-v",
      `stage=${stage}`,
      "-v",
      `actor=${user}`,
    ],
    {
      env: {
        ...process.env,
        PGHOST: parsed.hostname,
        PGPORT: parsed.port || "5432",
        PGDATABASE: parsed.pathname.slice(1),
        PGUSER: decodeURIComponent(parsed.username),
        PGPASSWORD: decodeURIComponent(parsed.password),
      },
      input: `
      BEGIN;
      SELECT set_config('talvoro.organization_id', :'organization', true);
      WITH rows AS (
        SELECT gen_random_uuid() AS id, n, timestamptz '2026-01-01 00:00:00+00' + n * interval '1 second' AS entered
        FROM generate_series(1, 2000) AS n
      ), made AS (
        INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, created_by,
          last_activity_at, retention_until, created_at)
        SELECT id, :'organization', :'unit', 'Volume Candidate ' || n,
          'volume-' || n || '@example.test', jsonb_build_object('kind', 'user', 'id', :'actor'::uuid),
          entered, now() + interval '1 year', entered FROM rows
        RETURNING id, created_at
      )
      INSERT INTO applications (id, organization_id, business_unit_id, job_id, candidate_id,
        current_stage_id, stage_entered_at, source, created_by, created_at, updated_at)
      SELECT gen_random_uuid(), :'organization', :'unit', :'job', id, :'stage', created_at, 'staff',
        jsonb_build_object('kind', 'user', 'id', :'actor'::uuid), created_at, created_at FROM made;
      COMMIT;
    `,
      stdio: ["pipe", "ignore", "pipe"],
    },
  );
}

test("scrolls and keyboard-navigates a 2,000-application column within the card-node limit", async ({
  app,
  page,
  account,
}) => {
  test.setTimeout(150_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const unit = await owner.createUnit(`Volume ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("volume-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const approver = await owner.createUser("volume-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const job = await openJob(app, unit, recruiter, approver);
    const response = await page.request.get(app.monitor.sessionUrl());
    expect(response.status()).toBe(200);
    const me: Schema["Me"] = await response.json();
    seedVolume(me.organization.id, unit, job.id, job.stage("applied"), recruiter.id);

    await app.open(job.path);
    const applied = job.stage("applied");
    const column = page.getByTestId(`pipeline-column-${applied}`);
    const scroll = page.getByTestId(`pipeline-scroll-${applied}`);
    const cards = column.getByTestId(/^pipeline-card-/);
    const controls = column.getByTestId(/^application-open-/);
    await expect(controls.first()).toBeVisible();
    const initial = await cards.count();
    expect(initial).toBeLessThanOrEqual(40);
    await controls.first().focus();
    for (let index = 0; index < initial; index++) await page.keyboard.press("ArrowDown");
    await expect(column.getByRole("button", { name: `Volume Candidate ${initial + 1}`, exact: true })).toBeFocused();

    for (let index = 1; index <= 40; index++) {
      if (index > 1)
        await expect.poll(() => scroll.evaluate((node) => node.scrollHeight)).toBeGreaterThanOrEqual(index * 50 * 88);
      await scroll.evaluate((node) => {
        node.scrollTop = node.scrollHeight;
      });
      const pageEnd = column.getByText(`Volume Candidate ${index * 50}`, { exact: true });
      await expect(pageEnd).toBeVisible();
      await expect(pageEnd).toBeInViewport();
      expect(await cards.count()).toBeLessThanOrEqual(40);
    }
    const last = cards.filter({ hasText: "Volume Candidate 2000" });
    const screening = page.getByTestId(`pipeline-column-${job.stage("screening")}`);
    await drag(page, last.getByTestId(/^drag-/), screening);
    await expect(screening.getByText("Volume Candidate 2000", { exact: true })).toBeVisible();
  } finally {
    await owner.dispose();
  }
});
