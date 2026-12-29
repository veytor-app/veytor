/**
 * A job's state is shown by name wherever its location is (job requisitions spec §5.1): the job
 * list, the job, the public job board, the public job page, and the career site, which uses its own
 * language. Machine-readable data keeps the code.
 */

import type { Page } from "@playwright/test";

import enUs from "../src/locales/subdivision-names/en-US/US.json" with { type: "json" };
import ptUs from "../src/locales/subdivision-names/pt-BR/US.json" with { type: "json" };
import type { E2eAccount } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { createActiveUnit, createOpenJob, publishSite } from "./support/career-journey";
import { OwnerApi } from "./support/team-api";

const CODE = "US-CA";

test("a job's state is shown by name, and as its code to machines", async ({ app, page, account }, testInfo) => {
  const names = { "en-US": enUs, "pt-BR": ptUs }[app.locale].names;
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    const unit = await createActiveUnit(app, owner);
    const job = await createOpenJob(app, unit, "Product Engineer", undefined, CODE);
    const site = await publishSite(app, unit);

    const shown = async (testId: string, name: string, screenshot: string) => {
      await expect(page.getByTestId(`${testId}-subdivision`)).toHaveText(name);
      await page.screenshot({ path: testInfo.outputPath(`${screenshot}.png`), fullPage: true });
    };

    await app.open("/jobs");
    await shown("job-row-location", names[CODE], "job-list");
    await page.getByTestId("job-row-title").click();
    await shown("job-details-location-value", names[CODE], "job-details");

    const served = await page.goto(`/careers/${account.organizationSlug}`);
    // The API renders the page, behind the same origin as the app (ADR 0025).
    expect(await served?.text()).toContain('id="server-page"');
    await shown(`careers-location-${job.id}`, names[CODE], "public-board");
    await page.getByTestId(`careers-job-link-${job.id}`).click();
    await expect(page.getByTestId("careers-job")).toBeVisible();
    await shown(`careers-location-${job.id}`, names[CODE], "public-job");
    const posting = JSON.parse((await page.getByTestId("careers-json-ld").textContent()) ?? "");
    expect(posting.jobLocation.address.addressRegion).toBe(CODE);

    // The site is written in English, whatever the visitor's language.
    await page.goto(site);
    await shown(`career-location-${job.id}`, enUs.names[CODE], "career-site");
  } finally {
    await owner.dispose();
  }
});

/** A signed-in owner with an open job in the state, and the names of the US states held until released. */
async function holdNames(app: AppDriver, page: Page, account: E2eAccount) {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const job = await createOpenJob(app, unit, "Product Engineer", undefined, CODE);
  const site = await publishSite(app, unit);

  const chunks = /\/assets\/US-[\w-]+\.js$/;
  let release = () => {};
  const released = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(chunks, async (route) => {
    await released;
    await route.continue();
  });
  const shown = (testId: string, text: string) => expect(page.getByTestId(`${testId}-subdivision`)).toHaveText(text);
  return { owner, job, site, shown, release };
}

test("staff read a job, with its state's code, while the names are loading", async ({ app, page, account }) => {
  const { owner, shown, release } = await holdNames(app, page, account);
  try {
    await app.open("/jobs");
    await shown("job-row-location", CODE);
    await page.getByTestId("job-row-title").click();
    await expect(page.getByTestId("job-details-description-text")).toBeVisible();
    await shown("job-details-location-value", CODE);

    release();
    await shown("job-details-location-value", { "en-US": enUs, "pt-BR": ptUs }[app.locale].names[CODE]);
  } finally {
    await owner.dispose();
  }
});

test("applicants read a job, with its state's code, while the names are loading", async ({ app, page, account }) => {
  const { owner, job, site, shown, release } = await holdNames(app, page, account);
  try {
    await page.goto(`/careers/${account.organizationSlug}`);
    await shown(`careers-location-${job.id}`, CODE);
    await page.goto(site);
    await shown(`career-location-${job.id}`, CODE);
    await page.goto(`/careers/${account.organizationSlug}/jobs/${job.id}`);
    await expect(page.getByTestId("careers-job")).toBeVisible();
    await shown(`careers-location-${job.id}`, CODE);

    release();
    await shown(`careers-location-${job.id}`, { "en-US": enUs, "pt-BR": ptUs }[app.locale].names[CODE]);
  } finally {
    await owner.dispose();
  }
});
