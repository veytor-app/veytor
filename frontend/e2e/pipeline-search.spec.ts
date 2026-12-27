import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { animationsFinished } from "./support/audits";
import { openJob } from "./support/pipeline-job";
import { seedApplications } from "./support/pipeline-seed";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

async function choose(page: Page, trigger: string, option: string) {
  await page.getByTestId(trigger).click();
  await page.getByTestId(option).click();
}

test("recruiters search and filter a board, share the view, and clear it in one action", async ({
  app,
  page,
  account,
  appLocale,
}, info) => {
  test.setTimeout(180_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const unit = await owner.createUnit(`Search ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("search-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const approver = await owner.createUser("search-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const job = await openJob(app, unit, recruiter, approver);
    const people = [
      { name: "Jos\u00e9 \u00c1lvarez", key: "jose" },
      { name: "Maria Souza", key: "maria" },
      { name: "Ana Lima", key: "ana" },
    ];
    const applications = new Map<string, string>();
    for (const person of people) {
      const candidate = await owner.createCandidate(unit, {
        fullName: person.name,
        email: uniqueEmail(account, `search-${person.key}`),
        locale: appLocale,
      });
      const response = await page.request.post(`${job.url}/applications`, {
        headers: { Origin: app.monitor.appOrigin },
        data: { candidate_id: candidate },
      });
      expect(response.status(), `add ${person.name}`).toBe(201);
      const created: Schema["PipelineApplication"] = await response.json();
      applications.set(person.key, created.id);
    }
    const session = await page.request.get(app.monitor.sessionUrl());
    const me: Schema["Me"] = await session.json();
    seedApplications(me.organization.id, [
      { id: applications.get("ana") ?? "", daysInStage: 20 },
      { id: applications.get("maria") ?? "", daysInStage: 2, scorecardsRequested: 1 },
      { id: applications.get("jose") ?? "", daysInStage: 2 },
    ]);

    const applied = job.stage("applied");
    const column = page.getByTestId(`pipeline-column-${applied}`);
    const count = page.getByTestId(`pipeline-count-${applied}`);
    const card = (key: string) => page.getByTestId(`pipeline-card-${applications.get(key)}`);
    const matched = (found: number) => app.t("pipeline.search.matched", { matched: String(found), total: "3" });

    await app.open(job.path);
    await expect(column.getByTestId(/^pipeline-card-/)).toHaveCount(3);
    await expect(count).toHaveText("3");

    // An accented name found with the letters typed without accents.
    await page.getByTestId("pipeline-search").fill("jo");
    await expect(page.getByTestId("pipeline-search-hint")).toHaveText(app.t("pipeline.search.tooShort"));
    await page.getByTestId("pipeline-search").fill("jose alvarez");
    await expect(page).toHaveURL(/q=jose/);
    await expect(card("jose")).toBeVisible();
    await expect(column.getByTestId(/^pipeline-card-/)).toHaveCount(1);
    await expect(count).toHaveText(matched(1));
    await expect(page.getByTestId(`pipeline-no-match-${job.stage("screening")}`)).toHaveText(
      app.t("pipeline.search.noMatch"),
    );
    const original = page.viewportSize();
    if (!original) throw new Error("The browser has no configured viewport.");
    for (const viewport of [
      { width: 1440, height: 900 },
      { width: 1024, height: 768 },
      { width: 768, height: 768 },
      { width: 390, height: 800 },
    ]) {
      await page.setViewportSize(viewport);
      await animationsFinished(page);
      for (const control of ["pipeline-search", "pipeline-filter-entered", "pipeline-clear-all"]) {
        await expect(page.getByTestId(control)).toBeVisible();
      }
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
      expect(overflow, `page overflow at ${viewport.width}px`).toBeLessThanOrEqual(0);
      await page.screenshot({ path: info.outputPath(`pipeline-search-${viewport.width}.png`) });
    }
    await page.setViewportSize(original);

    // One action clears the search, the field, and the URL.
    await page.getByTestId("pipeline-clear-all").click();
    await expect(page.getByTestId("pipeline-search")).toHaveValue("");
    await expect(page).not.toHaveURL(/q=/);
    await expect(column.getByTestId(/^pipeline-card-/)).toHaveCount(3);
    await expect(count).toHaveText("3");

    // Time in stage, then the scorecard status, combine.
    await choose(page, "pipeline-filter-entered", "pipeline-filter-entered-over-14d");
    await expect(column.getByTestId(/^pipeline-card-/)).toHaveCount(1);
    await expect(card("ana")).toBeVisible();
    await expect(count).toHaveText(matched(1));
    await choose(page, "pipeline-filter-entered", "pipeline-filter-entered-any");
    await choose(page, "pipeline-filter-scorecards", "pipeline-filter-scorecards-pending");
    await expect(column.getByTestId(/^pipeline-card-/)).toHaveCount(1);
    await expect(card("maria")).toBeVisible();
    await expect(count).toHaveText(matched(1));
    await choose(page, "pipeline-filter-entered", "pipeline-filter-entered-over-14d");
    await expect(column.getByTestId(/^pipeline-card-/)).toHaveCount(0);
    await expect(page.getByTestId(`pipeline-no-match-${applied}`)).toHaveText(app.t("pipeline.search.noMatch"));
    await expect(count).toHaveText(matched(0));

    // The URL carries the view: a reload gives the same one.
    await page.reload();
    await expect(page.getByTestId("pipeline-board")).toBeVisible();
    await expect(page.getByTestId(`pipeline-no-match-${applied}`)).toBeVisible();
    await expect(page.getByTestId("pipeline-filter-entered")).toContainText(
      app.t("pipeline.filters.enteredOptions.over-14d"),
    );
    await expect(page.getByTestId("pipeline-filter-scorecards")).toContainText(
      app.t("pipeline.filters.scorecardOptions.pending"),
    );

    // A one-column scope filters that column and leaves the others whole.
    await choose(page, "pipeline-filter-entered", "pipeline-filter-entered-any");
    await choose(page, "pipeline-filter-scorecards", "pipeline-filter-scorecards-any");
    await choose(page, "pipeline-filter-column", `pipeline-filter-column-${applied}`);
    await page.getByTestId("pipeline-search").fill("souza");
    await expect(column.getByTestId(/^pipeline-card-/)).toHaveCount(1);
    await expect(card("maria")).toBeVisible();
    await expect(page.getByTestId(`pipeline-count-${job.stage("screening")}`)).toHaveText("0");

    await page.getByTestId("pipeline-clear-all").click();
    await expect(page).not.toHaveURL(/q=|stage=|entered=|scorecards=/);
    await expect(column.getByTestId(/^pipeline-card-/)).toHaveCount(3);

    // Keyboard: the controls are reachable in order.
    await page.getByTestId("pipeline-search").focus();
    await page.keyboard.press("Tab");
    await expect(page.getByTestId("pipeline-filter-column")).toBeFocused();
  } finally {
    await owner.dispose();
  }
});

test("hides the search field for a viewer who cannot search and keeps the filters", async ({
  app,
  page,
  account,
}, info) => {
  test.setTimeout(120_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const unit = await owner.createUnit(`Search ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("search-reviewer", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const approver = await owner.createUser("search-approver", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const job = await openJob(app, unit, recruiter, approver);
    // The Community masker always reveals, so the viewer's capability is mocked: any `q` is refused.
    await page.route(
      (url) => url.pathname.endsWith(`/v1/business-units/${unit}/jobs/${job.id}/pipeline`) && url.searchParams.has("q"),
      (route) =>
        route.fulfill({
          status: 422,
          contentType: "application/problem+json",
          body: JSON.stringify({
            type: "urn:talvoro:problem:validation-failed",
            title: "Validation failed",
            status: 422,
            errors: [{ pointer: "/q", message: "Search is not available.", code: "search.unavailable" }],
          }),
        }),
    );
    app.monitor.expectErrorResponse({ url: new RegExp(`/jobs/${job.id}/pipeline\\?.*q=`), status: 422 });
    await app.open(`${job.path}?q=maria`);
    await expect(page.getByTestId("pipeline-board")).toBeVisible();
    await expect(page.getByTestId("pipeline-search")).toHaveCount(0);
    await expect(page).not.toHaveURL(/q=/);
    const refused = page.getByTestId("pipeline-search-unavailable");
    await expect(refused).toHaveText(app.t("pipeline.search.unavailable"));
    await page.screenshot({ path: info.outputPath("search-unavailable.png") });
    await expect(page.getByTestId("pipeline-filter-entered")).toBeVisible();
    await expect(page.getByTestId("pipeline-filter-scorecards")).toBeVisible();
    await choose(page, "pipeline-filter-scorecards", "pipeline-filter-scorecards-none");
    await expect(page).toHaveURL(/scorecards=none/);
    await expect(refused).toHaveText(app.t("pipeline.search.unavailableFiltered"));
    // The refusal belongs to the page load, not to the browser tab: a viewer who may search gets the field back.
    await page.unrouteAll({ behavior: "ignoreErrors" });
    await page.reload();
    await expect(page.getByTestId("pipeline-board")).toBeVisible();
    await expect(page.getByTestId("pipeline-search")).toBeVisible();
    await expect(refused).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});
