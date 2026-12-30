// ATS-016 S5: the spam pages' refusals, which the live journey cannot bring about on demand. The
// spam routes answer from this file; the unit, the job, and the sign-in are real.

import type { Page, Route } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";
import { createActiveUnit, createOpenJob } from "./support/career-journey";
import { OwnerApi } from "./support/team-api";

type Schema = components["schemas"];

const id = (number: number) => `40000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
const CLUSTER = id(900);
const at = "2026-01-05T09:00:00Z";

function members(job: { id: string; title: string }): Schema["SpamClusterMember"][] {
  return ["Alexandra Example-Montgomery", "Bernardo Exemplo dos Santos", null].map((name, index) => ({
    application_id: id(index + 1),
    applied_at: at,
    candidate: { id: id(index + 101), display_name: name },
    current_stage: { id: id(200), name: null, default_key: "applied", category: "active" },
    job,
    outcome: null,
    reasons: ["near_duplicate_resume", "network_burst"],
    revision: 1,
    similarity: index === 2 ? null : 61 + index,
    source: "career_site",
  }));
}

function cluster(job: { id: string; title: string }): Schema["SpamCluster"] {
  return {
    id: CLUSTER,
    status: "open",
    reasons: ["near_duplicate_resume", "network_burst"],
    revision: 4,
    member_count: 3,
    candidate_count: 3,
    job_count: 1,
    jobs: [job],
    first_member_at: at,
    last_member_at: at,
    reviewed_at: null,
  };
}

const problem = (route: Route, status: number, body: Record<string, unknown>) =>
  route.fulfill({
    status,
    contentType: "application/problem+json",
    body: JSON.stringify({ title: "Refused", status, ...body }),
  });

async function fits(page: Page, name: string, path: (file: string) => string) {
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    await animationsFinished(page);
    expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)).toBeLessThanOrEqual(0);
    await page.screenshot({ path: path(`${name}-${width}.png`), fullPage: true });
  }
  await page.setViewportSize({ width: 1280, height: 720 });
}

test("the spam pages keep the reviewer's place through every refusal", async ({ app, account, page }, info) => {
  test.setTimeout(240_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    const unit = await createActiveUnit(app, owner);
    const job = await createOpenJob(app, unit, "Senior Platform Reliability Engineer");
    const entry = { id: job.id, title: job.title };
    let answer: { status: number; body: Record<string, unknown> } = { status: 200, body: {} };
    let gone = false;
    const reviews: Schema["ReviewSpamCluster"][] = [];
    const base = `**/v1/business-units/${unit}`;
    const detail = new URL(`v1/business-units/${unit}/spam-clusters/${CLUSTER}`, app.monitor.apiBase).href;
    await page.route(`${base}/jobs/${job.id}/spam-summary`, (route) =>
      route.fulfill({ json: { open_clusters: 1, applications_in_open_clusters: 3, can_review: true } }),
    );
    await page.route(`${base}/spam-clusters?**`, (route) =>
      route.fulfill({ json: { items: [cluster(entry)], next_cursor: null } }),
    );
    await page.route(`${base}/spam-clusters/${CLUSTER}**`, (route) => {
      if (gone) return problem(route, 404, { type: "urn:talvoro:problem:not-found" });
      const next = new URL(route.request().url()).searchParams.has("cursor");
      return route.fulfill({
        json: {
          cluster: cluster(entry),
          members: next ? members(entry).slice(2) : members(entry).slice(0, 2),
          next_cursor: next ? null : "second-page",
        },
      });
    });
    await page.route(`${base}/spam-clusters/${CLUSTER}/review`, (route) => {
      reviews.push(route.request().postDataJSON());
      return problem(route, answer.status, answer.body);
    });

    await app.open(`/jobs/${job.id}/pipeline`);
    await expect(page.getByTestId("spam-banner")).toBeVisible();
    await fits(page, "board", (file) => info.outputPath(file));
    await page.getByTestId("spam-banner-review").click();
    await expect(page.getByTestId("spam-row")).toHaveCount(1);
    await fits(page, "list", (file) => info.outputPath(file));
    await page.getByTestId("spam-row-open").click();
    await expect(page.getByTestId("spam-members").getByRole("checkbox", { checked: true })).toHaveCount(0);
    await expect(page.getByTestId("spam-reject")).toBeDisabled();
    await fits(page, "cluster", (file) => info.outputPath(file));
    expect(await findContrastFailures(page)).toEqual([]);
    const firstRow = page.getByTestId(`spam-member-${id(1)}`);
    const name = await firstRow.getByTestId(`spam-open-${id(1)}`).boundingBox();
    const jobCell = await firstRow.getByRole("cell").nth(2).boundingBox();
    expect(name && jobCell && name.x + name.width <= jobCell.x).toBe(true);

    const checked = page.getByTestId("spam-members").getByRole("checkbox", { checked: true });
    await page.getByTestId("spam-select-all").click();
    await expect(checked).toHaveCount(2);
    await page.getByTestId("spam-members-more").click();
    await expect(page.getByTestId(`spam-select-${id(3)}`)).toHaveAttribute("aria-checked", "false");
    await expect(checked).toHaveCount(2);
    await page.getByTestId("spam-select-none").click();
    await expect(checked).toHaveCount(0);

    const dismiss = page.getByTestId("spam-dismiss");
    await dismiss.click();
    await page.getByTestId("spam-confirm-cancel").click();
    await expect(dismiss).toBeFocused();
    expect(reviews).toHaveLength(0);

    const confirm = async () => {
      await expect(page.getByTestId("spam-confirm")).toBeVisible();
      await animationsFinished(page);
      await page.getByTestId("spam-confirm-accept").click();
    };
    const refuse = async (status: number, body: Record<string, unknown>, message: string) => {
      answer = { status, body };
      app.monitor.expectErrorResponse({ url: `${detail}/review`, status });
      await page.getByTestId("spam-select-all").click();
      await page.getByTestId("spam-reject").click();
      await confirm();
      await expect(page.getByTestId("spam-review-error")).toContainText(message);
      await expect(page.getByTestId("spam-members").getByRole("checkbox", { checked: true })).toHaveCount(0);
    };
    await refuse(409, { type: "urn:talvoro:problem:spam-cluster-changed", revision: 5 }, app.t("spam.errors.changed"));
    await refuse(
      409,
      {
        type: "urn:talvoro:problem:stage-conflict",
        items: [{ application_id: id(1), current_stage_id: id(201), revision: 2 }],
      },
      "Alexandra Example-Montgomery",
    );
    await refuse(
      409,
      { type: "urn:talvoro:problem:offer-live", offers: [{ application_id: id(2) }] },
      "Bernardo Exemplo dos Santos",
    );
    const stale = page.getByTestId("spam-review-stale");
    const offers = page.getByTestId("spam-review-offers");
    await expect(stale).toHaveCount(0);
    await expect(offers).toContainText(app.t("spam.errors.offerLive"));
    await refuse(
      409,
      {
        type: "urn:talvoro:problem:stage-conflict",
        items: [1, 2].map((index) => ({ application_id: id(index), current_stage_id: id(201), revision: 2 })),
        offers: [{ application_id: id(2) }, { application_id: id(3) }],
      },
      app.t("spam.errors.stageConflict"),
    );
    await expect(stale).toContainText("Alexandra Example-Montgomery, Bernardo Exemplo dos Santos");
    await expect(offers).toContainText(app.t("spam.errors.offerLive"));
    await expect(offers).toContainText(`Bernardo Exemplo dos Santos, ${app.t("pipeline.maskedCandidate")}`);
    await expect(stale).not.toContainText(app.t("pipeline.maskedCandidate"));
    await expect(offers).not.toContainText("Alexandra Example-Montgomery");
    await fits(page, "mixed-refusal", (file) => info.outputPath(file));
    expect(await findContrastFailures(page)).toEqual([]);
    await refuse(410, { type: "urn:talvoro:problem:candidate-anonymized" }, app.t("spam.errors.anonymized"));
    expect(reviews[0]).toMatchObject({ decision: "confirm_spam", revision: 4 });
    expect(reviews[0]?.reject).toHaveLength(3);

    gone = true;
    app.monitor.expectErrorResponse({ url: `${detail}/review`, status: 404 });
    app.monitor.expectErrorResponse({ url: detail, status: 404 });
    answer = { status: 404, body: { type: "urn:talvoro:problem:not-found" } };
    await dismiss.click();
    await confirm();
    await expect(page.getByTestId("spam-cluster-gone")).toContainText(app.t("spam.cluster.gone.title"));
    expect(reviews).toHaveLength(6);
    expect(reviews.at(-1)).toEqual({ decision: "dismiss", revision: 4, reject: [] });
  } finally {
    await owner.dispose();
  }
});
