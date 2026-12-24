// ATS-005's verification journey in one run (spec §9 S5, criterion 6): generate, refine, publish,
// desktop and mobile rendering, the JSON-LD, the photo-resume apply in under 60 seconds, cross-job
// deduplication, and the rollback.

import { expect, test } from "./support/app-test";
import {
  confirmByEmail,
  createActiveUnit,
  createOpenJob,
  expectJobPosting,
  expectOneCandidate,
  fastApply,
  visitorOnPhone,
} from "./support/career-journey";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

test("a career site goes from a prompt to one deduplicated candidate, and rolls back", async ({
  app,
  page,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(300_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const first = await createOpenJob(app, unit, "Product Engineer");
  const second = await createOpenJob(app, unit, "Platform Engineer");

  await app.open("/settings/career-site");
  await page.getByTestId("career-prompt").fill("Create a career site for our product team.");
  await page.getByTestId("career-generate").click();
  const blocks = page.getByTestId(/^career-block-/);
  await expect(blocks.last()).toHaveAttribute("data-testid", "career-block-open_roles_board");
  const original = await page
    .getByTestId(/^career-revision-[a-f0-9-]+$/)
    .first()
    .getAttribute("data-testid");
  if (!original) throw new Error("First revision is missing.");
  await page.getByTestId("career-publish").click();
  const slug = `product-${randomUUID().slice(0, 8)}`;
  const path = `/careers/${account.organizationSlug}/${slug}`;
  await page.getByTestId("career-slug").fill(slug);
  await page.getByTestId("career-confirm-publish").click();
  await expect(page.getByTestId("career-public-link")).toBeVisible();
  await page.getByTestId("career-prompt").fill("Move open roles right below the hero");
  await page.getByTestId("career-generate").click();
  await expect(blocks.nth(1)).toHaveAttribute("data-testid", "career-block-open_roles_board");
  await page.getByTestId("career-publish").click();
  await page.getByTestId("career-confirm-publish").click();
  await expect(page.getByTestId("career-publish")).toBeDisabled();

  const applicant = { name: "Example Candidate", contact: { email: uniqueEmail(account, "journey") } };
  const visitor = await visitorOnPhone(browser, app, testInfo);
  try {
    const site = visitor.page;
    const publicBlocks = site.getByTestId(/^career-block-/);
    for (const width of [1440, 390]) {
      await site.setViewportSize({ width, height: 844 });
      await site.goto(path);
      await expect(publicBlocks.nth(1)).toHaveAttribute("data-testid", "career-block-open_roles_board");
      await expect(site.getByRole("link", { name: first.title })).toBeVisible();
      await site.screenshot({ path: testInfo.outputPath(`site-${width}.png`) });
    }
    for (const job of [first, second]) {
      await site.goto(path);
      await site.getByRole("link", { name: job.title }).click();
      await expectJobPosting(site, job);
      await fastApply(site, app, applicant);
    }
    await confirmByEmail(site, app, applicant.contact.email, 2);
    await expectOneCandidate(app, unit, applicant, [first, second]);

    await app.open("/settings/career-site");
    await page.getByTestId(original.replace("career-revision-", "career-publish-")).click();
    await page.getByTestId("career-confirm-publish").click();
    await expect(page.getByTestId(original)).toContainText(app.t("jobs.careerSite.status.published"));
    await site.goto(path);
    await expect(publicBlocks.last()).toHaveAttribute("data-testid", "career-block-open_roles_board");
    expect(visitor.errors).toEqual([]);
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});
