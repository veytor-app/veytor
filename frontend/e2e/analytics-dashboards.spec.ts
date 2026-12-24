import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { analyticsAccountFor } from "./support/accounts";
import { test as base, expect } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { openJob } from "./support/pipeline-job";
import { seedSources } from "./support/pipeline-seed";
import { OwnerApi, uniqueEmail } from "./support/team-api";

type Schema = components["schemas"];

const test = base.extend({
  // biome-ignore lint/correctness/noEmptyPattern: Playwright reads a fixture's dependencies from this pattern; it has none.
  account: async ({}, use, info) => {
    await use(analyticsAccountFor(info.project.name));
  },
});

const WIDTHS = [1440, 1024, 768, 390];

async function expectText(page: Page, expected: Record<string, string>) {
  for (const [testId, text] of Object.entries(expected)) {
    await expect(page.getByTestId(testId), testId).toHaveText(text);
  }
}

test("dashboards show the exact numbers of a known history, list the applications behind a bar, and refresh", async ({
  app,
  page,
  account,
  appLocale,
  appTheme,
}, info) => {
  test.setTimeout(240_000);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const percent = (value: string) => `${appLocale === "pt-BR" ? value.replace(".", ",") : value}%`;
  const owner = await OwnerApi.signIn(origin, account);
  try {
    // Two jobs, six applications from three sources, their moves, one hire, and one rejection.
    const unit = await owner.createUnit("Analytics unit");
    const recruiter = await owner.createUser("analytics-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const approver = await owner.createUser("analytics-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const first = await openJob(app, unit, recruiter, approver);
    const second = await openJob(app, unit, recruiter, approver);
    const unitUrl = first.url.slice(0, first.url.indexOf("/jobs/"));

    const history = [
      { key: "ada", job: first, source: "staff", moves: ["interview"] },
      { key: "bia", job: first, source: "career_site", moves: ["screening"] },
      { key: "caio", job: first, source: "referral", moves: ["interview", "offer", "hired"] },
      { key: "dora", job: first, source: "referral", moves: ["rejected"] },
      { key: "enzo", job: second, source: "staff", moves: ["interview"] },
      { key: "flor", job: second, source: "career_site", moves: [] },
    ] as const;
    const ids: Record<string, string> = {};
    const revisions: Record<string, number> = {};
    const move = async (job: typeof first, id: string, from: string, to: string, revision: number) => {
      const moved = await page.request.post(`${unitUrl}/applications/${id}/move-stage`, {
        headers,
        data: {
          from_stage_id: job.stage(from as Schema["PipelineStageDefaultKey"]),
          to_stage_id: job.stage(to as Schema["PipelineStageDefaultKey"]),
          expected_revision: revision,
        } satisfies Schema["MovePipelineApplication"],
      });
      expect(moved.status(), `move to ${to}`).toBe(200);
      return ((await moved.json()) as Schema["PipelineApplication"]).revision;
    };
    for (const person of history) {
      const candidate = await owner.createCandidate(unit, {
        fullName: `${person.key} Example`,
        email: uniqueEmail(account, `analytics-${person.key}`),
        locale: appLocale,
      });
      const added = await page.request.post(`${person.job.url}/applications`, {
        headers,
        data: { candidate_id: candidate },
      });
      expect(added.status(), `add ${person.key}`).toBe(201);
      let { id, revision }: Schema["PipelineApplication"] = await added.json();
      ids[person.key] = id;
      let from = "applied";
      for (const to of person.moves) {
        revision = await move(person.job, id, from, to, revision);
        from = to;
      }
      revisions[person.key] = revision;
    }
    seedSources(
      await owner.organizationId(),
      history.map(({ key, source }) => ({ id: ids[key] ?? "", source })),
    );

    await app.signIn();
    await page.clock.install();
    await app.open("/analytics");

    // Executive: screening was reached by four (an interview counts for it), interview by three.
    await expectText(page, {
      "analytics-value-open_jobs": "2",
      "analytics-value-applications_received": "6",
      "analytics-value-hires": "1",
      "analytics-reached-applied": "6",
      "analytics-reached-screening": "4",
      "analytics-reached-interview": "3",
      "analytics-reached-offer": "1",
      "analytics-reached-hired": "1",
      "analytics-rate-applied": percent("66.67"),
      "analytics-rate-screening": percent("75.00"),
      "analytics-rate-interview": percent("33.33"),
      "analytics-rate-offer": percent("100.00"),
    });
    await expect(page.getByTestId("analytics-updated")).toBeVisible();
    await expectLocalizedStrings(page, appLocale);

    // The funnel's drill-down lists exactly the applications of the bar, by keyboard.
    const interview = page.getByTestId("analytics-bar-interview");
    const rows = page.getByTestId(/^analytics-application-/);
    const listed = async (keys: string[]) => {
      await expect(page.getByTestId("analytics-drilldown-total")).toHaveText(String(keys.length));
      await expect(rows).toHaveCount(keys.length);
      for (const key of keys) {
        await expect(page.getByTestId(`analytics-application-${ids[key]}`)).toBeVisible();
      }
    };
    await interview.focus();
    await page.keyboard.press("Enter");
    await listed(["ada", "caio", "enzo"]);
    await animationsFinished(page);
    expect(await findContrastFailures(page), `drill-down contrast in ${appTheme}`).toEqual([]);
    await page.screenshot({ path: info.outputPath("analytics-drilldown.png") });
    await page.getByTestId("analytics-measure-did_not_move_on").click();
    await listed(["ada", "enzo"]);
    await page.getByTestId("analytics-measure-moved_on").click();
    await listed(["caio"]);
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("analytics-drilldown")).toBeHidden();
    await expect(interview).toBeFocused();

    // A chart's table view holds the same values.
    await page.getByTestId("analytics-view-funnel").click();
    await expect(page.getByTestId("analytics-cell-funnel-interview")).toHaveText("3");
    await page.getByTestId("analytics-view-funnel").click();

    // A new move appears without a reload, at the next 60-second refresh.
    await move(second, ids.flor ?? "", "applied", "interview", revisions.flor ?? 0);
    await page.clock.runFor(61_000);
    await expect(page.getByTestId("analytics-reached-interview")).toHaveText("4");

    // A refresh that fails keeps the last numbers and says that they are not current.
    const executive = /\/v1\/analytics\/dashboards\/executive/;
    app.monitor.expectErrorResponse({ url: executive, status: 503 });
    await page.route(executive, (route) => route.fulfill({ status: 503 }));
    await expect(async () => {
      await page.clock.runFor(61_000);
      await expect(page.getByTestId("analytics-stale")).toBeVisible({ timeout: 1_000 });
    }).toPass();
    await expect(page.getByTestId("analytics-reached-interview")).toHaveText("4");
    await page.unroute(executive);
    await page.getByTestId("analytics-stale-retry").click();
    await expect(page.getByTestId("analytics-stale")).toBeHidden();

    for (const width of WIDTHS) {
      await page.setViewportSize({ width, height: 900 });
      await animationsFinished(page);
      expect(await findContrastFailures(page), `contrast at ${width} in ${appTheme}`).toEqual([]);
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
      await page.screenshot({ path: info.outputPath(`analytics-executive-${width}.png`), fullPage: true });
    }
    await page.setViewportSize({ width: 1280, height: 900 });

    // Jobs and funnel: the table, then one job's own funnel.
    await page.getByTestId("analytics-tab-jobs_funnel").click();
    await expectText(page, {
      [`analytics-value-jobs-${first.id}-applications`]: "4",
      [`analytics-value-jobs-${first.id}-hires`]: "1",
      [`analytics-value-jobs-${first.id}-passthrough_to_interview`]: percent("50.00"),
      [`analytics-value-jobs-${second.id}-applications`]: "2",
      [`analytics-value-jobs-${second.id}-hires`]: "0",
      [`analytics-value-jobs-${second.id}-passthrough_to_interview`]: percent("100.00"),
    });
    await page.getByTestId(`analytics-job-${second.id}`).click();
    await expect(page).toHaveURL(new RegExp(`job=${second.id}`));
    await expect(page.getByTestId("analytics-reached-applied")).toHaveText("2");
    await expect(page.getByTestId("analytics-reached-interview")).toHaveText("2");
    await page.screenshot({ path: info.outputPath("analytics-jobs.png"), fullPage: true });

    await page.getByTestId("analytics-tab-sourcing").click();
    await expectText(page, {
      "analytics-value-sources-staff-applications": "2",
      "analytics-value-sources-staff-reached_interview": "2",
      "analytics-value-sources-staff-hires": "0",
      "analytics-value-sources-staff-conversion_rate": percent("0.00"),
      "analytics-value-sources-career_site-applications": "2",
      "analytics-value-sources-career_site-reached_interview": "1",
      "analytics-value-sources-referral-applications": "2",
      "analytics-value-sources-referral-hires": "1",
      "analytics-value-sources-referral-conversion_rate": percent("50.00"),
      "analytics-value-sources-referral-share_of_hires": percent("100.00"),
    });
    await page.getByTestId("analytics-cell-sources-referral-applications").click();
    await listed(["caio", "dora"]);
    await page.getByTestId("analytics-drilldown-close").click();
    await page.screenshot({ path: info.outputPath("analytics-sourcing.png"), fullPage: true });

    await page.getByTestId("analytics-tab-talent_privacy").click();
    await expectText(page, {
      "analytics-value-talent_pool_size": "0",
      "analytics-value-legal_holds": "0",
      "analytics-value-anonymized": "0",
      "analytics-value-retention_backlog": "0",
      "analytics-value-object_deletion_backlog": "0",
      "analytics-value-consents-ai_scoring-active": "0",
      "analytics-value-privacy_requests-erasure-open": "0",
    });
    await expect(page.getByTestId("analytics-units")).toHaveCount(0);
    await animationsFinished(page);
    expect(await findContrastFailures(page), `privacy contrast in ${appTheme}`).toEqual([]);
    await page.screenshot({ path: info.outputPath("analytics-privacy.png"), fullPage: true });

    // The period lives in the URL, and a range over 366 days is refused before any request.
    await page.getByTestId("analytics-period-30").click();
    await expect(page).toHaveURL(/period=30/);
    await page.getByTestId("analytics-period-custom").click();
    await page.getByTestId("analytics-from").fill("2024-01-01");
    await page.getByTestId("analytics-to").fill("2025-06-01");
    await page.getByTestId("analytics-apply").click();
    await expect(page.getByTestId("analytics-period-error")).toHaveText(app.t("analytics.periodProblem.tooLong"));
  } finally {
    await owner.dispose();
  }
});
