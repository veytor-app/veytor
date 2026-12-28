// Every archetype and hero variant of a published career site: one h1, AA contrast, named controls
// and no sideways scroll, in the site's light and dark modes, on a desktop and a phone.

import { expect, type Locator, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { findContrastFailures } from "./support/audits";
import { careerSiteDocument, careerSiteFixtureIds as ids, useCareerSiteFixture } from "./support/career-site";
import { translate } from "./support/locale-bundles";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const publicPath = `/careers/${ids.organizationSlug}/${ids.careerSiteSlug}`;

type Schema = components["schemas"];
type Look = Pick<
  Schema["PublicCareerSiteTheme"],
  "archetype" | "surface_style" | "corner_radius" | "density" | "hero_variant"
>;

const look = (
  archetype: Look["archetype"],
  surface_style: Look["surface_style"],
  corner_radius: Look["corner_radius"],
  density: Look["density"],
  hero_variant: Look["hero_variant"],
): Look => ({ archetype, surface_style, corner_radius, density, hero_variant });

// Each archetype once, then each hero variant, surface, radius and density appears at least once.
const looks: Look[] = [
  look("editorial_minimal", "flat", "medium", "balanced", "editorial_centered"),
  look("ai_native", "bordered", "sharp", "airy", "manifesto"),
  look("consumer_immersive", "glass", "pill", "airy", "editorial_centered"),
  look("b2b_transparent", "flat", "medium", "balanced", "split_asymmetric"),
  look("fintech_modern", "flat", "rounded", "balanced", "split_asymmetric"),
  look("lifestyle_retail", "flat", "sharp", "airy", "bold_banner"),
  look("creative_studio", "bordered", "sharp", "balanced", "manifesto"),
  look("mobility_frontline", "elevated", "rounded", "compact", "bold_banner"),
  look("marketplace_scale", "bordered", "medium", "compact", "split_asymmetric"),
  look("modern_enterprise", "elevated", "medium", "balanced", "editorial_centered"),
  // A centered archetype under the banner: a pair whose alignment once split.
  look("consumer_immersive", "flat", "rounded", "balanced", "bold_banner"),
];

const colors = {
  light: { primary: "#244A92", on_primary: "#FFFFFF" },
  dark: { primary: "#9AB7FF", on_primary: "#151B24" },
};

function blocks(): Schema["CareerSiteBlock"][] {
  const features = [
    { icon: "rocket" as const, title: "Ship together", description: "Small teams own one problem from end to end." },
    { icon: "shield" as const, title: "Safety first", description: "Anyone can stop the line." },
    { icon: "users" as const, title: "Hire with care", description: "You meet the people you will work with." },
  ];
  const step = (step_number: number, title: string): Schema["CareerSiteHiringStep"] => ({
    step_number,
    title,
    description: "A conversation about your work.",
    duration_hint: "45 min",
  });
  const roles = careerSiteDocument.blocks.filter(({ type }) => type === "open_roles_board");
  return [
    ...careerSiteDocument.blocks.filter(({ type }) => type !== "open_roles_board"),
    { type: "problem_spaces", title: "Problems we work on", items: features },
    { type: "work_model_highlight", title: "Where we work", model_summary: "Remote first.", highlights: features },
    {
      type: "hiring_process",
      title: "How we hire",
      subtitle: "Three steps.",
      steps: [step(1, "Intro"), step(2, "Craft"), step(3, "Team")],
    },
    { type: "talent_pool_cta", headline: "Stay in touch", description: "", button_label: "Join" },
    ...roles,
  ];
}

// What the API answers for a version 1 document, which stores none of these members.
const version1 = look("editorial_minimal", "bordered", "medium", "balanced", "editorial_centered");

async function publish(page: Page, language: string, theme: Look, mode: "light" | "dark") {
  await page.route(`**/v1/public/organizations/${ids.organizationSlug}/career-sites/*`, (route) =>
    route.fulfill({
      json: {
        career_site_slug: ids.careerSiteSlug,
        display_name: "Northstar",
        language,
        theme: {
          ...theme,
          theme_mode: mode,
          font_pair: "veytor",
          logo_url: null,
          palette: { ...colors[mode], adjusted: false },
          surfaces: {
            light: { surface: "#FFFFFF", body_text: "#151B24" },
            dark: { surface: "#151B24", body_text: "#FFFFFF" },
          },
        },
        blocks: blocks(),
        published_at: "2026-01-01T00:00:00Z",
      },
    }),
  );
}

for (const entry of looks) {
  scenario(`${entry.archetype} with a ${entry.hero_variant} hero is accessible`, async ({ page, appLocale }, info) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    await useCareerSiteFixture(page, { published: true });
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    for (const mode of ["light", "dark"] as const) {
      await publish(page, appLocale, entry, mode);
      for (const width of [1440, 390]) {
        await page.setViewportSize({ width, height: 900 });
        await page.goto(publicPath);
        const site = page.getByTestId("career-site-renderer");
        await expect(site).toHaveAttribute("data-archetype", entry.archetype);
        await expect(page.getByTestId(`career-hero-${entry.hero_variant}`)).toBeVisible();
        await expect(page.getByTestId(`career-role-${"20000000-0000-4000-8000-000000000021"}`)).toBeVisible();
        await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1);
        await expect(page.getByTestId("career-talent-pool")).toHaveAttribute("href", `${publicPath}/talent-pool`);
        await page.screenshot({ path: info.outputPath(`${entry.archetype}-${mode}-${width}.png`), fullPage: true });
        expect(await findContrastFailures(page, '[data-testid="career-site-renderer"]')).toEqual([]);
        for (const control of await site.locator("input, select, a, summary").all()) {
          await expect(control).toHaveAccessibleName(/\S/);
        }
        expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)).toBeLessThanOrEqual(
          0,
        );
      }
    }
    expect(errors).toEqual([]);
  });
}

scenario("a version 1 site looks as before", async ({ page, appLocale }) => {
  await useCareerSiteFixture(page, { published: true });
  await publish(page, appLocale, version1, "light");
  await page.goto(publicPath);
  await expect(page.getByTestId("career-hero-editorial_centered")).toHaveCSS("text-align", "start");
  await expect(page.getByTestId("career-block-hero")).toHaveCSS("padding-top", "48px");
  // Cards, the roles list and controls keep the thin rounded frame they had.
  const card = page.getByTestId("career-block-culture_values").locator("li").first();
  const list = page.getByTestId("career-block-open_roles_board").locator("ul");
  for (const framed of [card, list]) {
    await expect(framed).toHaveCSS("border-top-width", "1px");
    await expect(framed).toHaveCSS("border-left-width", "1px");
    await expect(framed).toHaveCSS("border-top-left-radius", "14px");
    await expect(framed).toHaveCSS("box-shadow", "none");
  }
  await expect(card).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
  await expect(page.getByTestId("career-country")).toHaveCSS("border-top-left-radius", "14px");
});

// The horizontal middle of an element, in pixels.
const middle = async (locator: Locator) => {
  const box = await locator.boundingBox();
  return box ? box.x + box.width / 2 : Number.NaN;
};

scenario("a consumer banner keeps its headline and button on one axis", async ({ page, appLocale }) => {
  await useCareerSiteFixture(page, { published: true });
  await publish(
    page,
    appLocale,
    { ...version1, archetype: "consumer_immersive", hero_variant: "bold_banner" },
    "light",
  );
  await page.goto(publicPath);
  const hero = page.getByTestId("career-hero-bold_banner");
  const axis = await middle(page.getByTestId("career-block-hero"));
  for (const part of [hero.locator("h1"), hero.locator("p"), hero.locator("a")]) {
    expect(Math.abs((await middle(part)) - axis)).toBeLessThanOrEqual(1);
  }
});

scenario("transparent B2B figures span the whole row", async ({ page, appLocale }) => {
  await useCareerSiteFixture(page, { published: true });
  await publish(page, appLocale, { ...version1, archetype: "b2b_transparent" }, "light");
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(publicPath);
  const section = page.getByTestId("career-block-stats_strip");
  const [sectionBox, listBox] = [await section.boundingBox(), await section.locator("ul").boundingBox()];
  expect(listBox?.width).toBeGreaterThan((sectionBox?.width ?? 0) * 0.8);
});

scenario("a flat fintech card has no frame but keeps its brand edge", async ({ page, appLocale }) => {
  await useCareerSiteFixture(page, { published: true });
  await publish(page, appLocale, { ...version1, archetype: "fintech_modern", surface_style: "flat" }, "light");
  await page.goto(publicPath);
  const card = page.getByTestId("career-block-culture_values").locator("li").first();
  await expect(card).toHaveCSS("border-top-width", "4px");
  await expect(card).toHaveCSS("border-top-color", "rgb(36, 74, 146)");
  await expect(card).toHaveCSS("border-left-width", "0px");
  await expect(card).not.toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
});

scenario("search and the workplace filter narrow the roles at once", async ({ page, appLocale }) => {
  await useCareerSiteFixture(page, { published: true });
  await publish(page, appLocale, version1, "light");
  await page.goto(publicPath);
  const roles = page.getByTestId(/^career-role-/);
  await expect(roles).toHaveCount(2);

  await page.getByTestId("career-search").fill("denver engineer");
  await expect(roles).toHaveCount(1);
  await expect(roles).toContainText("Software Engineer");
  await expect(page).toHaveURL(/q=denver/);

  await page.getByTestId("career-workplace-type").selectOption("remote");
  await expect(page.getByTestId("career-no-roles")).toHaveText(translate(appLocale, "jobs.careerSite.noRoles"));

  await page.getByTestId("career-search").fill("");
  await expect(roles).toContainText("Product Designer");
  await expect(page).toHaveURL(/workplace=remote/);

  // Back and forward bring the box and the list in line with the address.
  await page.goBack();
  await expect(page).toHaveURL(/q=denver/);
  await expect(page.getByTestId("career-search")).toHaveValue("denver engineer");
  await expect(roles).toContainText("Software Engineer");
  await page.goForward();
  await expect(page.getByTestId("career-search")).toHaveValue("");
  await expect(roles).toContainText("Product Designer");
  await page.reload();
  await expect(page.getByTestId("career-workplace-type")).toHaveValue("remote");
  await expect(roles).toHaveCount(1);
});

scenario("a search in the address that is not text is ignored", async ({ page, appLocale }) => {
  await useCareerSiteFixture(page, { published: true });
  await publish(page, appLocale, version1, "light");
  for (const q of ["2024", "true"]) {
    await page.goto(`${publicPath}?q=${q}`);
    await expect(page.getByTestId("career-search")).toHaveValue("");
    await expect(page.getByTestId(/^career-role-/)).toHaveCount(2);
  }
});
