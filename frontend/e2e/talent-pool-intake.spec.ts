// ATS-024 S9 (spec §5.4, criterion 8): joining the talent pool without a job, from the published
// site's button to the recruiter's talent pool, against the real API and Mailpit.

import type { components } from "../src/lib/api-types.gen";
import { type AppDriver, expect, test } from "./support/app-test";
import { confirmByEmail, createActiveUnit, publishSite, visitorOnPhone } from "./support/career-journey";
import { resumePdf } from "./support/talent-seed";
import { OwnerApi, uniqueEmail } from "./support/team-api";

type Schema = components["schemas"];
type Document = Schema["CareerSiteDocument"];

const CTA = {
  type: "talent_pool_cta",
  headline: "Stay in touch",
  description: "Send us your resume and we will write when a role opens.",
  button_label: "Join the talent pool",
} as const;

const withoutCta = (document: Document): Document => ({
  ...document,
  blocks: document.blocks.filter((block) => block.type !== CTA.type),
});

const withCta = (document: Document): Document => {
  const { blocks } = withoutCta(document);
  return { ...document, blocks: [...blocks, CTA] };
};

async function candidates(app: AppDriver, unit: string): Promise<Schema["CandidateList"]["items"]> {
  const url = new URL(`v1/business-units/${unit}/candidates`, app.monitor.apiBase);
  const listed = await app.page.request.get(url.toString());
  expect(listed.status()).toBe(200);
  return ((await listed.json()) as Schema["CandidateList"]).items;
}

test("a visitor joins the talent pool from the site, and the recruiter finds them once confirmed", async ({
  app,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(300_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const otherUnit = await createActiveUnit(app, owner);
  const otherPath = await publishSite(app, otherUnit, withoutCta);
  // Created last, so the recruiter's screens open on it.
  const unit = await createActiveUnit(app, owner);
  const path = await publishSite(app, unit, withCta);
  const name = "Talent Pool Candidate";
  const email = uniqueEmail(account, "talent-pool");
  const resume = await resumePdf(browser, {
    city: { postalCode: "80202", name: "Denver" },
    positions: [{ title: "Backend Engineer", start: "2020-01" }],
    skills: ["Rust"],
  });
  const visitor = await visitorOnPhone(browser, app, testInfo);
  try {
    const { page } = visitor;

    await test.step("the button leads to the form, which is sent", async () => {
      await page.goto(path);
      await page.getByTestId("career-talent-pool").click();
      await expect(page).toHaveURL(new URL(`${path}/talent-pool`, app.monitor.appOrigin).toString());
      await expect(page.getByTestId("pool-form")).toBeVisible();
      await expect(page.getByTestId("pool-form")).toContainText(app.t("jobs.poolForm.consentHint"));
      await page.getByTestId("apply-full_name").fill(name);
      await page.getByTestId("apply-email").fill(email);
      await page.getByTestId("apply-resume").setInputFiles({
        name: "resume.pdf",
        mimeType: "application/pdf",
        buffer: resume,
      });
      await expect(page.getByTestId("apply-consent-talent_pool")).not.toBeChecked();
      await expect(page.getByTestId("apply-consent-ai_scoring")).not.toBeChecked();
      await page.getByTestId("apply-consent-talent_pool").check();
      // The recruiter's talent pool holds only candidates who also allow AI evaluation.
      await page.getByTestId("apply-consent-ai_scoring").check();
      await page.getByTestId("pool-submit").click();
      await expect(page.getByTestId("apply-reference")).toBeVisible();
      await page.screenshot({ path: testInfo.outputPath("talent-pool-receipt.png"), fullPage: true });
    });

    await test.step("nothing is a candidate before the confirmation", async () => {
      expect(await candidates(app, unit)).toEqual([]);
    });

    await test.step("the emailed link confirms", async () => {
      await confirmByEmail(page, app, email, 1);
      expect(visitor.errors).toEqual([]);
    });

    await test.step("the recruiter sees the candidate in the talent pool, with the consent", async () => {
      const listed = await candidates(app, unit);
      expect(listed.map((candidate) => candidate.full_name)).toEqual([name]);
      await app.open(`/candidates/${listed[0]?.id}`);
      await expect(app.page.getByTestId("candidate-consent-talent_pool")).toHaveAttribute("data-status", "active");
      await expect(app.page.getByTestId(/^candidate-application-/)).toHaveCount(0);
      // The resume is read by a worker, and the page does not ask again by itself.
      await expect(async () => {
        await app.page.reload();
        await expect(app.page.getByTestId("candidate-talent-pool-status")).toHaveAttribute("data-status", "in", {
          timeout: 5_000,
        });
      }).toPass({ timeout: 90_000 });
      await app.page.screenshot({ path: testInfo.outputPath("talent-pool-candidate.png"), fullPage: true });

      await app.open("/talent-pool");
      await app.page.getByTestId("talent-query").fill(email);
      const found = app.page.getByTestId("talent-lookup-query").getByTestId("talent-match-link");
      // The pool's profile is built after the resume is read. Lookups share the search limit.
      await expect(async () => {
        await app.page.getByTestId("talent-lookup").click();
        await expect(found).toHaveText(name, { timeout: 2_000 });
      }).toPass({ timeout: 60_000, intervals: [2_000] });
      await app.page.screenshot({ path: testInfo.outputPath("talent-pool-lookup.png"), fullPage: true });
    });

    await test.step("a site without the block has no form on that address", async () => {
      await page.goto(`${otherPath}/talent-pool`);
      await expect(page.getByTestId("pool-not-found")).toBeVisible();
      await expect(page.getByTestId("pool-form")).toHaveCount(0);
    });
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});
