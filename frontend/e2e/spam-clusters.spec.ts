// ATS-016 S5 (spec §9, criterion 5): the spam cluster banner and the bulk review, against the real
// intake, detector, and review API.

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import {
  type Applicant,
  confirmByEmail,
  createActiveUnit,
  createOpenJob,
  fastApply,
  publishSite,
  visitorOnPhone,
} from "./support/career-journey";
import { pdfResume, RESUME_MARKER } from "./support/resume-files";
import { OwnerApi, signInAs, uniqueEmail } from "./support/team-api";

type Schema = components["schemas"];

// Keep enough shared experience for all three copies to stay within three SimHash bits
// of each other when the names change. Only the name, email and phone differ.
const COPIED = [
  "Senior software engineer with nine years of experience building payment platforms",
  "Designed event driven services that process several million transactions every day",
  "Led a team of five engineers through a migration from a monolith to small services",
  "Reduced the cost of the data warehouse by rewriting the nightly aggregation jobs",
  "Mentored new colleagues and wrote the runbooks the on call rotation still follows",
  "Skills include Rust TypeScript PostgreSQL Kafka Kubernetes Terraform and observability",
  "Bachelor degree in computer science with a thesis on distributed consensus protocols",
  "Speaks English and Portuguese and enjoys reviewing designs before any code is written",
  "Designed a reconciliation service to match bank statements with merchant payouts",
  "Built a replay tool for support teams to trace failed payments across regions",
  "Introduced contract tests for the settlement API and the accounting integration",
  "Worked with finance to reconcile daily balances and investigate discrepancies",
  "Automated rollbacks for deployments that exceeded the agreed error budget",
  "Presented a workshop on debugging production incidents using distributed traces",
  "Reviewed database migrations for safe deployment during peak shopping periods",
  "Maintained a catalogue of service owners and their operational responsibilities",
  "Documented a recovery plan for the payments team and led quarterly exercises",
  "Partnered with the security team to review access to sensitive transaction data",
  "Coached engineers on performance testing and interpreting service metrics",
  "Managed a phased rollout of new payment methods to international customers",
  "Built a dashboard to track settlement delays by provider and currency",
  "Published a guide to investigating mismatches between orders and invoices",
];

const UNRELATED = [
  "Pastry chef who has run the morning bake of a neighbourhood shop for six years",
  "Plans the weekly menu with local growers and keeps the cost of every recipe written",
  "Trained four apprentices in laminated doughs chocolate work and food safety rules",
  "Opened a second counter and doubled the number of orders served before nine",
  "Holds a culinary diploma and a certificate in allergen management for small kitchens",
];

// The detector reads only successful text parses. The fake provider needs its marker and
// the parse needs the applicant's consent to AI scoring.
const resume = (name: string, email: string, phone: string, lines: string[]) => ({
  name: "resume.pdf",
  mimeType: "application/pdf",
  buffer: pdfResume([RESUME_MARKER, name, email, phone, ...lines]),
});

test("a recruiter reviews a suspected spam cluster and rejects the selected applications", async ({
  app,
  account,
  browser,
}, info) => {
  test.setTimeout(420_000);
  const { page } = app;
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    const unit = await createActiveUnit(app, owner);
    const job = await createOpenJob(app, unit, "Payments Engineer");
    const site = await publishSite(app, unit);
    const recruiter = await owner.createUser("spam-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);

    const names = ["Copy Candidate One", "Copy Candidate Two", "Copy Candidate Three", "Genuine Candidate"];
    for (const [index, name] of names.entries()) {
      const email = uniqueEmail(account, `spam-${index}`);
      const applicant: Applicant = { name, contact: { email } };
      const visitor = await visitorOnPhone(browser, app, info);
      try {
        await visitor.page.goto(site);
        await visitor.page.getByRole("link", { name: job.title }).click();
        await fastApply(visitor.page, app, applicant, {
          resume: resume(name, email, `+1415555010${index}`, index < 3 ? COPIED : UNRELATED),
          aiScoring: true,
        });
        await confirmByEmail(visitor.page, app, email, 1);
      } finally {
        await visitor.close();
      }
    }

    const origin = app.monitor.appOrigin;
    const api = (path: string) => new URL(path, app.monitor.apiBase).toString();
    const pipeline = `/jobs/${job.id}/pipeline`;
    const banner = page.getByTestId("spam-banner");
    const message = app.t("spam.banner.message_other", {
      count: "3",
      clusters: app.t("spam.banner.clusters_one", { count: "1" }),
    });

    await signInAs(page, origin, recruiter);
    await app.open(pipeline);
    // Detection is a background job: the board is read again until it has run.
    await expect(async () => {
      await page.reload();
      await expect(banner).toContainText(message, { timeout: 5_000 });
    }).toPass({ timeout: 90_000 });

    const stages: Schema["PipelineStages"] = await (
      await page.request.get(api(`v1/business-units/${unit}/jobs/${job.id}/stages`))
    ).json();
    const stage = (key: Schema["PipelineStageDefaultKey"]) => stages.items.find((item) => item.default_key === key)?.id;

    await page.getByTestId("spam-banner-review").click();
    await expect(page.getByTestId("spam-row")).toHaveCount(1);
    await page.getByTestId("spam-row-open").click();
    const rows = page.getByTestId("spam-members").locator("tbody tr");
    await expect(rows).toHaveCount(3);
    await expect(page.getByTestId("spam-members").getByRole("checkbox", { checked: true })).toHaveCount(0);
    for (const value of await page.getByTestId("spam-member-similarity").allTextContents()) {
      expect(Number.parseInt(value, 10)).toBeGreaterThanOrEqual(95);
    }
    const applications: string[] = [];
    for (const row of await rows.all()) {
      applications.push((await row.getAttribute("data-testid"))?.replace("spam-member-", "") ?? "");
    }
    const [first, second, unselected] = applications;
    await page.getByTestId(`spam-select-${first}`).click();
    await page.getByTestId(`spam-select-${second}`).click();
    await page.getByTestId("spam-reject").click();
    await expect(page.getByTestId("spam-confirm")).toContainText(
      app.t("spam.confirm.rejectTitle_other", { count: "2" }),
    );
    await page.screenshot({ path: info.outputPath("confirm.png") });
    await page.getByTestId("spam-confirm-accept").click();
    await expect(page.getByTestId("spam-review-done")).toContainText(app.t("spam.done.rejected_other", { count: "2" }));
    await expect(page.getByTestId("spam-cluster-status")).toHaveText(app.t("spam.statuses.confirmed_spam"));

    await app.open(pipeline);
    const column = (key: Schema["PipelineStageDefaultKey"]) => page.getByTestId(`pipeline-column-${stage(key)}`);
    await expect(column("rejected").getByTestId(`pipeline-card-${first}`)).toBeVisible();
    await expect(column("rejected").getByTestId(`pipeline-card-${second}`)).toBeVisible();
    await expect(column("applied").getByTestId(`pipeline-card-${unselected}`)).toBeVisible();
    await expect(column("applied").getByText("Genuine Candidate")).toBeVisible();
    await expect(banner).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});

test("a hiring manager is told of the cluster and offered no review", async ({ app, account, browser }, info) => {
  test.setTimeout(420_000);
  const { page } = app;
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    const unit = await createActiveUnit(app, owner);
    const job = await createOpenJob(app, unit, "Data Engineer");
    const site = await publishSite(app, unit);
    const manager = await owner.createUser("spam-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    for (const index of [0, 1, 2]) {
      const name = `Manager View ${index}`;
      const email = uniqueEmail(account, `spam-manager-view-${index}`);
      const visitor = await visitorOnPhone(browser, app, info);
      try {
        await visitor.page.goto(site);
        await visitor.page.getByRole("link", { name: job.title }).click();
        await fastApply(
          visitor.page,
          app,
          { name, contact: { email } },
          {
            resume: resume(name, email, `+1415555020${index}`, COPIED),
            aiScoring: true,
          },
        );
        await confirmByEmail(visitor.page, app, email, 1);
      } finally {
        await visitor.close();
      }
    }
    await signInAs(page, app.monitor.appOrigin, manager);
    await app.open(`/jobs/${job.id}/pipeline`);
    await expect(async () => {
      await page.reload();
      await expect(page.getByTestId("spam-banner-ask")).toBeVisible({ timeout: 5_000 });
    }).toPass({ timeout: 90_000 });
    await expect(page.getByTestId("spam-banner-review")).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});
