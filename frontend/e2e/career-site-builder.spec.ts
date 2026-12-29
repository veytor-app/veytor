import type { components } from "../src/lib/api-types.gen";
import { STORAGE_KEYS } from "../src/lib/preferences";
import type { Me } from "../src/lib/session";
import { expect, test } from "./support/app-test";
import { findContrastFailures } from "./support/audits";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";

const v2Sections = ["hiring_process", "problem_spaces", "work_model_highlight"] as const;

test("a generated career site becomes public only when published, and can be rolled back", async ({
  app,
  page,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  const visitor = await browser.newContext({
    baseURL: origin,
    colorScheme: app.theme,
    recordVideo: { dir: testInfo.outputPath("visitor-video") },
  });
  try {
    await app.signIn();
    const unitId = await owner.createUnit(`Product ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
    await app.open("/jobs");
    const me = await page.request.get(new URL("v1/me", app.monitor.apiBase).toString());
    const identity: Me = await me.json();
    await page.evaluate(({ key, value }) => localStorage.setItem(key, value), {
      key: `${STORAGE_KEYS.activeBusinessUnit}.${identity.user?.id}`,
      value: unitId,
    });
    await app.open("/jobs");
    const title = "Product Engineer";
    await page.getByTestId("job-create").click();
    await page.getByTestId("field-job-create-title").fill(title);
    await page.getByTestId("job-create-submit").click();
    await expect(page.getByTestId("job-editor")).toBeVisible();
    await page.getByTestId("field-job-department").fill("Engineering");
    const jobPath = new URL(page.url()).pathname;
    await page.getByTestId("job-save").click();
    await expect(page.getByTestId("job-save-status")).toBeVisible();
    const jobUrl = new URL(`v1/business-units/${unitId}${jobPath}`, app.monitor.apiBase).toString();
    const response = await page.request.patch(jobUrl, {
      headers: { Origin: origin },
      data: {
        description: "Build accessible software.",
        contract_type: "full_time",
        location_subdivision_code: "US-CO",
        salary_min_cents: 8000000,
        salary_max_cents: 10000000,
        salary_period: "year",
        requirements_json: { criteria: [{ id: randomUUID(), name: "Engineering", weight: 100, must_have: false }] },
      },
    });
    expect(response.status()).toBe(200);
    expect((await response.json()).department).toBe("Engineering");
    await app.open(jobPath);
    await page.getByTestId("job-submit").click();
    await page.getByTestId("job-approve").click();
    await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.open"));

    await app.open("/settings/career-site");
    await page.getByTestId("career-prompt").fill("Create a career site for our product team.");
    await page.getByTestId("career-generate").click();
    const blocks = page.getByTestId(/^career-block-/);
    await expect(blocks.last()).toHaveAttribute("data-testid", "career-block-open_roles_board");
    const first = await page
      .getByTestId(/^career-revision-[a-f0-9-]+$/)
      .first()
      .getAttribute("data-testid");
    await page.getByTestId("career-publish").click();
    const slug = `product-${randomUUID().slice(0, 8)}`;
    const path = `/careers/${account.organizationSlug}/${slug}`;
    await page.getByTestId("career-slug").fill(slug);
    await expect(page.getByTestId("career-publish-address")).toContainText(path);
    await page.getByTestId("career-confirm-publish").click();
    await expect(page.getByTestId("career-public-link")).toBeVisible();
    await page.getByTestId("career-prompt").fill("Move open roles right below the hero");
    await page.getByTestId("career-generate").click();
    await expect(blocks.nth(1)).toHaveAttribute("data-testid", "career-block-open_roles_board");
    await page.getByTestId("career-mobile").click();
    await expect(page.getByTestId("career-preview-frame")).toHaveCSS("width", "390px");
    await page.getByTestId("career-edit-document").click();
    await page.getByTestId("career-brand-color").fill("#FFFFFF");
    await page.getByTestId("career-save").click();
    await expect(page.getByTestId("career-color-adjustment")).toContainText(app.t("jobs.careerSite.adjusted"));
    await page.getByTestId("career-publish").click();
    await page.getByTestId("career-confirm-publish").click();
    await expect(page.getByTestId("career-publish")).toBeDisabled();
    await test.step("edits show in the preview before a save, and added, moved and removed sections persist", async () => {
      await app.open("/settings/career-site");
      await page.getByTestId("career-edit-document").click();
      const preview = page.getByTestId("career-preview");
      const shown = preview.getByTestId(/^career-block-/);
      const order = () => shown.evaluateAll((all) => all.map((block) => block.getAttribute("data-testid")));
      const hero = page.getByTestId("career-edit-hero");
      await hero.locator("summary").click();
      await hero.getByLabel(app.t("jobs.careerSite.fields.headline"), { exact: true }).fill("Edited, not saved");
      await expect(preview.getByTestId("career-block-hero")).toContainText("Edited, not saved");
      await expect(page.getByTestId("career-unsaved")).toBeVisible();
      await expect(page.getByTestId("career-publish")).toBeDisabled();
      // The preview takes the new color at once. A later step needs #123456 to be a change, so not that one.
      await page.getByTestId("career-brand-color").fill("#234567");
      await expect(preview.getByTestId("career-site-renderer")).toHaveAttribute("style", /--career-primary: ?#234567/);
      // The hero and the roles board cannot be removed.
      await expect(page.getByTestId("career-remove-hero")).toHaveCount(0);
      await expect(page.getByTestId("career-remove-open_roles_board")).toHaveCount(0);
      // The required texts of each v2 section are all filled, so that the server accepts the save.
      for (const type of v2Sections) {
        const present = page.getByTestId(`career-remove-${type}`);
        if (await present.count()) await present.click();
        await page.getByTestId(`career-add-${type}`).click();
        const fields = page.getByTestId(`career-edit-${type}`).locator("input[required], textarea[required]");
        const texts = (await fields.all()).map((input, index) => ({ input, text: `${type} ${index + 1}` }));
        expect(texts.length).toBeGreaterThan(1);
        for (const { input, text } of texts) await input.fill(text);
        for (const { text } of texts) await expect(preview.getByTestId(`career-block-${type}`)).toContainText(text);
      }
      // Start without a call to action, whether or not the model wrote one.
      const banner = page.getByTestId("career-remove-cta_banner");
      if (await banner.count()) await banner.click();
      await page.getByTestId("career-add-cta_banner").click();
      const added = page.getByTestId("career-edit-cta_banner");
      await added.getByLabel(app.t("jobs.careerSite.fields.headline"), { exact: true }).fill("Join the team");
      await added.getByLabel(app.t("jobs.careerSite.fields.button"), { exact: true }).fill("See open roles");
      await page.getByTestId("career-up-cta_banner").click();
      const before = await order();
      expect(before.at(-2)).toBe("career-block-cta_banner");
      await page.screenshot({ path: testInfo.outputPath("edited-unsaved.png"), fullPage: true });
      await page.getByTestId("career-save").click();
      await expect(page.getByTestId("career-unsaved")).toHaveCount(0);
      await page.reload();
      await expect(preview.getByTestId("career-block-cta_banner")).toContainText("Join the team");
      for (const type of v2Sections) {
        await expect(preview.getByTestId(`career-block-${type}`)).toContainText(`${type} 1`);
      }
      expect(await order()).toEqual(before);
      await page.getByTestId("career-edit-document").click();
      await page.getByTestId("career-remove-cta_banner").click();
      await expect(preview.getByTestId("career-block-cta_banner")).toHaveCount(0);
      await page.getByTestId("career-save").click();
      await expect(page.getByTestId("career-unsaved")).toHaveCount(0);
      await page.reload();
      await expect(preview.getByTestId("career-block-hero")).toContainText("Edited, not saved");
      await expect(preview.getByTestId("career-block-cta_banner")).toHaveCount(0);
    });
    await test.step("the talent pool section is added, edited and removed, and each save persists", async () => {
      const preview = page.getByTestId("career-preview").getByTestId("career-block-talent_pool_cta");
      const section = page.getByTestId("career-edit-talent_pool_cta");
      const fill = async (texts: readonly string[]) => {
        for (const [index, field] of (["headline", "description", "button"] as const).entries()) {
          await section.getByLabel(app.t(`jobs.careerSite.fields.${field}`), { exact: true }).fill(texts[index] ?? "");
        }
      };
      const saveAndReload = async () => {
        await page.getByTestId("career-save").click();
        await expect(page.getByTestId("career-unsaved")).toHaveCount(0);
        await page.reload();
        await expect(page.getByTestId("career-preview").getByTestId("career-block-hero")).toBeVisible();
      };
      const shows = async (texts: readonly string[]) => {
        for (const text of texts) await expect(preview).toContainText(text);
      };

      // Start without the section, whether or not the model wrote one.
      await page.getByTestId("career-edit-document").click();
      const present = page.getByTestId("career-remove-talent_pool_cta");
      if (await present.count()) await present.click();
      await page.getByTestId("career-add-talent_pool_cta").click();
      const added = ["Stay in touch", "Send us your resume.", "Send resume"];
      await fill(added);
      await saveAndReload();
      await shows(added);

      await page.getByTestId("career-edit-document").click();
      await section.locator("summary").click();
      const changed = ["Join our talent pool", "We will write when a role opens.", "Share my resume"];
      await fill(changed);
      await saveAndReload();
      await shows(changed);

      await page.getByTestId("career-edit-document").click();
      await page.getByTestId("career-remove-talent_pool_cta").click();
      await saveAndReload();
      await expect(preview).toHaveCount(0);
    });
    await test.step("leaving asks first, and only while manual edits are unsaved", async () => {
      // The browser asks on a reload or a close exactly when the page cancels this event.
      const asksOnClose = () =>
        page.evaluate(() => {
          const event = new Event("beforeunload", { cancelable: true });
          window.dispatchEvent(event);
          return event.defaultPrevented;
        });
      const dialog = page.getByTestId("career-leave");
      const color = page.getByTestId("career-brand-color");
      const edit = async () => {
        await page.getByTestId("career-edit-document").click();
        await color.fill("#123456");
      };
      const leave = () => page.getByTestId("nav-jobs").click();
      // After the save above there is nothing to lose.
      expect(await asksOnClose()).toBe(false);
      await edit();
      expect(await asksOnClose()).toBe(true);
      await leave();
      await expect(dialog).toContainText(app.t("jobs.careerSite.leave.description"));
      await page.screenshot({ path: testInfo.outputPath("leave-unsaved.png") });
      await page.getByTestId("career-leave-stay").click();
      await expect(dialog).toHaveCount(0);
      await expect(page).toHaveURL("/settings/career-site");
      await expect(color).toHaveValue("#123456");
      await page.getByTestId("career-discard").click();
      expect(await asksOnClose()).toBe(false);
      await leave();
      await expect(page).toHaveURL("/jobs");
      await app.open("/settings/career-site");
      await edit();
      await leave();
      await page.getByTestId("career-leave-confirm").click();
      await expect(page).toHaveURL("/jobs");
      // Another unit keeps the path, so the switch asks on its own.
      const otherId = await owner.createUnit(`Design ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
      await app.open("/settings/career-site");
      const switchUnit = async () => {
        await page.getByTestId("business-unit-switcher-trigger").click();
        await page.getByTestId(`business-unit-option-${otherId}`).click();
      };
      await edit();
      await switchUnit();
      await expect(dialog).toContainText(app.t("jobs.careerSite.leave.description"));
      await page.getByTestId("career-leave-stay").click();
      await expect(dialog).toHaveCount(0);
      await expect(color).toHaveValue("#123456");
      await switchUnit();
      await page.getByTestId("career-leave-confirm").click();
      await expect(dialog).toHaveCount(0);
      await expect(color).toHaveCount(0);
      expect(await asksOnClose()).toBe(false);
      await page.getByTestId("business-unit-switcher-trigger").click();
      await page.getByTestId(`business-unit-option-${unitId}`).click();
      await expect(page.getByTestId("career-public-link")).toBeVisible();
    });
    await visitor.addInitScript(
      ({ locale, theme }) => {
        localStorage.setItem("veytor.locale", locale);
        localStorage.setItem("veytor.theme", theme);
      },
      { locale: app.locale, theme: app.theme },
    );
    const publicPage = await visitor.newPage();
    const errors: string[] = [];
    publicPage.on("pageerror", (error) => errors.push(error.message));
    publicPage.on("console", (message) => {
      if (message.type() === "error") errors.push(message.text());
    });
    const publicBlocks = publicPage.getByTestId(/^career-block-/);
    for (const width of [1440, 390]) {
      await publicPage.setViewportSize({ width, height: 900 });
      await publicPage.goto(path);
      await expect(publicBlocks.nth(1)).toHaveAttribute("data-testid", "career-block-open_roles_board");
      await expect(publicPage.getByRole("link", { name: title })).toBeVisible();
      await expect(publicPage.getByTestId("app-sidebar")).toHaveCount(0);
      expect(await findContrastFailures(publicPage, "[data-testid=career-site-renderer]")).toEqual([]);
      await publicPage.screenshot({ path: testInfo.outputPath(`public-${width}.png`) });
    }
    if (!first) throw new Error("First revision is missing.");
    await page.getByTestId(first.replace("career-revision-", "career-publish-")).click();
    await page.getByTestId("career-confirm-publish").click();
    await expect(page.getByTestId(first)).toContainText(app.t("jobs.careerSite.status.published"));
    await publicPage.reload();
    await expect(publicBlocks.last()).toHaveAttribute("data-testid", "career-block-open_roles_board");
    expect(errors).toEqual([]);
    await test.step("an archived unit lets go of its unsaved edits", async () => {
      await page.getByTestId("career-edit-document").click();
      await page.getByTestId("career-brand-color").fill("#123456");
      await owner.archiveUnit(unitId);
      // The session is read again when the tab comes back into view.
      await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
      await expect(page.getByTestId("career-brand-color")).toHaveCount(0);
      await expect(page.getByTestId("career-leave")).toHaveCount(0);
      await page.getByTestId("nav-jobs").click();
      await expect(page).toHaveURL("/jobs");
    });
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});

test("an inspiration of the unit's vertical becomes the first revision, and another can replace it", async ({
  app,
  page,
  account,
}, testInfo) => {
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  try {
    await app.signIn();
    const unitId = await owner.createUnit(`Clinic ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
    await app.open("/jobs");
    const me = await page.request.get(new URL("v1/me", app.monitor.apiBase).toString());
    const identity: Me = await me.json();
    const patched = await page.request.patch(new URL(`v1/business-units/${unitId}`, app.monitor.apiBase).toString(), {
      headers: { Origin: origin },
      data: { industry_vertical: "healthcare" },
    });
    expect(patched.status()).toBe(200);
    await page.evaluate(({ key, value }) => localStorage.setItem(key, value), {
      key: `${STORAGE_KEYS.activeBusinessUnit}.${identity.user?.id}`,
      value: unitId,
    });
    const presets = async (vertical: string): Promise<components["schemas"]["CareerSiteInspirationList"]> => {
      const url = new URL(
        `v1/career-site/inspirations?vertical=${vertical}&language=${app.locale}`,
        app.monitor.apiBase,
      );
      return (await page.request.get(url.toString())).json();
    };
    const preview = page.getByTestId("career-preview");
    const shows = async (preset: components["schemas"]["CareerSiteInspirationItem"]) => {
      await expect
        .poll(() =>
          preview
            .getByTestId(/^career-block-/)
            .evaluateAll((all) => all.map((block) => block.getAttribute("data-testid"))),
        )
        .toEqual(preset.skeleton_blocks.map((block) => `career-block-${block.type}`));
      await expect(preview.getByTestId("career-site-renderer")).toHaveAttribute(
        "style",
        new RegExp(`--career-primary: ?${preset.palette.primary}`, "i"),
      );
    };

    await app.open("/settings/career-site");
    const vertical = page.getByTestId("career-inspiration-vertical");
    await expect(vertical).toHaveValue("healthcare");
    const [first] = (await presets("healthcare")).items;
    if (!first) throw new Error("The healthcare presets are missing.");
    const card = page.getByTestId(`career-inspiration-${first.id}`);
    await expect(card).toContainText(
      app.t("jobs.careerSite.gallery.inspiredBy", { brands: first.reference_brands.join(", ") }),
    );
    await expect(card).toContainText(first.why_it_converts);
    await page.screenshot({ path: testInfo.outputPath("gallery-first.png"), fullPage: true });
    await page.getByTestId(`career-use-${first.id}`).click();
    await shows(first);
    await page.reload();
    await shows(first);

    await page.getByTestId("career-explore").click();
    await vertical.selectOption("tech_startup");
    const other = (await presets("tech_startup")).items[1];
    if (!other) throw new Error("The technology presets are missing.");
    await expect(page.getByTestId(`career-inspiration-${other.id}`)).toBeVisible();
    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      await page.screenshot({ path: testInfo.outputPath(`gallery-dialog-${width}.png`) });
    }
    await page.getByTestId("career-explore-close").click();
    await expect(page.getByTestId("career-inspirations")).toHaveCount(0);
    await page.setViewportSize({ width: 1280, height: 720 });
    await page.getByTestId("career-explore").click();
    await vertical.selectOption("tech_startup");
    await page.screenshot({ path: testInfo.outputPath("gallery-dialog.png") });
    await page.getByTestId(`career-use-${other.id}`).click();
    await expect(page.getByTestId("career-inspirations")).toHaveCount(0);
    await shows(other);
    await expect(page.getByTestId(/^career-revision-[a-f0-9-]+$/)).toHaveCount(2);
    await expect(page.getByTestId("career-public-link")).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});

test("publishing warns about template texts that were not changed", async ({ app, page, account }, testInfo) => {
  test.setTimeout(120_000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  try {
    await app.signIn();
    const unitId = await owner.createUnit(`Clinic ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
    const api = (path: string) => new URL(`v1/${path}`, app.monitor.apiBase).toString();
    const headers = { Origin: origin };
    // The base below is of another vertical than this unit's.
    const patched = await page.request.patch(api(`business-units/${unitId}`), {
      headers,
      data: { industry_vertical: "healthcare" },
    });
    expect(patched.status()).toBe(200);
    await app.open("/jobs");
    const identity: Me = await (await page.request.get(api("me"))).json();
    await page.evaluate(({ key, value }) => localStorage.setItem(key, value), {
      key: `${STORAGE_KEYS.activeBusinessUnit}.${identity.user?.id}`,
      value: unitId,
    });
    const { items }: components["schemas"]["CareerSiteInspirationList"] = await (
      await page.request.get(api(`career-site/inspirations?vertical=tech_startup&language=${app.locale}`))
    ).json();
    const [preset] = items;
    if (!preset) throw new Error("The technology presets are missing.");

    await app.open("/settings/career-site");
    await page.getByTestId("career-inspiration-vertical").selectOption("tech_startup");
    await page.getByTestId(`career-use-${preset.id}`).click();
    const revisions = page.getByTestId(/^career-revision-[a-f0-9-]+$/);
    await expect(revisions).toHaveCount(1);
    const base = (await revisions.getAttribute("data-testid"))?.replace("career-revision-", "");
    if (!base) throw new Error("The first revision is missing.");

    const warning = page.getByTestId("career-template-texts");
    const unchecked = page.getByTestId("career-template-texts-unchecked");
    const confirm = page.getByTestId("career-confirm-publish");
    const section = (type: string) => app.t(`jobs.careerSite.blockTypes.${type}`);
    await page.getByTestId("career-publish").click();
    await expect(warning).toContainText(section("hero"));
    await expect(warning).not.toContainText(section("open_roles_board"));
    await expect(confirm).toBeEnabled();
    await page.screenshot({ path: testInfo.outputPath("publish-template-texts.png") });
    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(confirm).toBeInViewport();
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      await page.screenshot({ path: testInfo.outputPath(`publish-template-texts-${width}.png`) });
    }
    await page.setViewportSize({ width: 1280, height: 720 });
    await page.getByRole("button", { name: app.t("jobs.careerSite.cancel") }).click();

    // While one catalogue read is still open, nothing can be published and nothing is claimed yet.
    const catalogue = api(`career-site/inspirations?vertical=other&language=${app.locale}`);
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(catalogue, async (route) => {
      await held;
      await route.continue();
    });
    await page.reload();
    await page.getByTestId("career-publish").click();
    await expect(confirm).toBeDisabled();
    await expect(warning).toHaveCount(0);
    await expect(unchecked).toHaveCount(0);
    release();
    await expect(confirm).toBeEnabled();
    await expect(warning).toContainText(section("hero"));
    await page.unroute(catalogue);
    await page.getByRole("button", { name: app.t("jobs.careerSite.cancel") }).click();

    const site = `business-units/${unitId}/career-site`;
    const baseRevision: components["schemas"]["CareerSiteRevision"] = await (
      await page.request.get(api(`${site}/revisions/${base}`))
    ).json();
    // Every text to replace is replaced; titles, headlines, questions and button labels stay.
    const toReplace = new Set(["subheadline", "description", "answer", "model_summary", "subtitle", "duration_hint"]);
    const edited: typeof baseRevision.document = JSON.parse(
      JSON.stringify(baseRevision.document, (key, value) => (toReplace.has(key) && value ? "Ours." : value)),
    );
    const save = async (document: typeof edited) => {
      const settings = await (await page.request.get(api(site))).json();
      const saved = await page.request.post(api(`${site}/revisions`), {
        headers,
        data: { language: app.locale, document, parent_revision_id: settings.latest_revision_id },
      });
      expect(saved.status()).toBe(201);
      await page.reload();
    };

    await save(edited);
    await page.getByTestId("career-publish").click();
    await expect(confirm).toBeEnabled();
    await expect(warning).toHaveCount(0);
    await expect(unchecked).toHaveCount(0);
    await page.getByTestId("career-slug").fill(`clinic-${randomUUID().slice(0, 8)}`);
    await confirm.click();
    await expect(page.getByTestId("career-public-link")).toBeVisible();

    // An older revision is checked on its own content, and can still be published.
    await page.getByTestId(`career-publish-${base}`).click();
    await expect(warning).toContainText(section("hero"));
    await confirm.click();
    await expect(confirm).toHaveCount(0);

    const oneLeft = structuredClone(edited);
    const [hero] = oneLeft.blocks;
    const [presetHero] = preset.skeleton_blocks;
    if (hero?.type !== "hero" || presetHero?.type !== "hero") throw new Error("The preset starts with its hero.");
    hero.subheadline = presetHero.subheadline;
    await save(oneLeft);
    await page.getByTestId("career-publish").click();
    await expect(warning).toHaveText(app.t("jobs.careerSite.templateTexts.unchanged", { sections: section("hero") }));

    // A catalogue that cannot be read is said, and does not stop the publish.
    await page.route(catalogue, (route) => route.fulfill({ status: 503 }));
    app.monitor.expectErrorResponse({ url: catalogue, status: 503 });
    await page.reload();
    await page.getByTestId("career-publish").click();
    await expect(unchecked).toBeVisible();
    await expect(warning).toHaveCount(0);
    await page.screenshot({ path: testInfo.outputPath("publish-texts-unchecked.png") });
    await confirm.click();
    await expect(confirm).toHaveCount(0);
    await expect(page.getByTestId("career-publish")).toBeDisabled();
  } finally {
    await owner.dispose();
  }
});
