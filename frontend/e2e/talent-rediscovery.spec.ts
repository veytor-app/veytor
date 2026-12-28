// The verification journey of talent pool search and rediscovery (spec §9 S5 item 5), against the
// real handlers, the workers and the fake provider.
import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { animationsFinished } from "./support/audits";
import { openJob } from "./support/pipeline-job";
import { type PoolCandidate, seedPoolCandidate } from "./support/talent-seed";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

const saoPaulo = { postalCode: "01310-100", name: "Sao Paulo" };
const rio = { postalCode: "20040-002", name: "Rio de Janeiro" };
const skills = ["Rust", "PostgreSQL"];

const person = (name: string, city = saoPaulo): PoolCandidate => ({
  name,
  city,
  positions: [{ title: "Backend Engineer", start: "2018-01" }],
  skills,
  consents: "both",
});

const ana = person("Ana Pool");
const bruno = person("Bruno Pool");
const felipe: PoolCandidate = { ...person("Felipe Phone"), contact: { phone: "+5511912345678" } };
/** Consents, but lives outside the job's radius. */
const carla = person("Carla Pool", rio);
/** Both would match the job; each lacks one consent. */
const excluded: PoolCandidate[] = [
  { ...person("Diego Ai Only"), consents: "ai_only" },
  { ...person("Elisa Withdrawn"), consents: "talent_pool_withdrawn" },
];
const matching = [ana, bruno, felipe];

const WIDTHS = [1440, 1280, 1024, 768, 390];

/** Saves the page at each width the design is reviewed at, then restores the window. */
async function shoot(page: Page, path: (name: string) => string, name: string) {
  const original = page.viewportSize();
  for (const width of WIDTHS) {
    await page.setViewportSize({ width, height: 720 });
    await animationsFinished(page);
    await page.screenshot({ path: path(`${name}-${width}.png`) });
  }
  if (original) await page.setViewportSize(original);
  await animationsFinished(page);
}

test("a job that opens rediscovers the talent pool, and a recruiter adds and dismisses", async ({
  app,
  page,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(420_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const unit = await owner.createUnit(`Rediscovery ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("rediscovery-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const approver = await owner.createUser("rediscovery-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const seed = { browser, owner, appOrigin: app.monitor.appOrigin, unit, locale: app.locale };
    const ids = new Map<string, string>();
    for (const candidate of [...matching, carla, ...excluded]) {
      ids.set(candidate.name, await seedPoolCandidate(seed, candidate));
    }
    const idOf = (candidate: PoolCandidate) => ids.get(candidate.name) ?? "";

    await test.step("the parses reach the pool", async () => {
      await expect
        .poll(
          async () => {
            const { items } = await owner.searchTalent(unit, {
              semantic_text: "backend engineers",
              filter: { skills: [{ name: "Rust" }] },
            });
            return items.filter((item) => item.justification.semantic !== null).length;
          },
          { timeout: 120_000, intervals: [2_000] },
        )
        .toBe(matching.length + 1);
    });

    await test.step("a search in plain words is read as chips and ranks the consenting candidates", async () => {
      await app.open("/talent-pool");
      await page.getByTestId("business-unit-switcher-trigger").click();
      await page.getByTestId(`business-unit-option-${unit}`).click();
      const translated = page.waitForResponse((response) => response.url().endsWith("/talent-pool/natural-search"));
      await page
        .getByTestId("talent-query")
        .fill(
          app.locale === "pt-BR"
            ? "pessoas engenheiras de backend com rust e postgresql com pelo menos 3 anos a ate 30 km de 01310-100 ganhando ate 20000 por mes como clt"
            : "rust and postgresql backend engineers with at least 3 years within 30 km of 01310-100 earning up to 20000 per month as clt",
        );
      await page.getByTestId("talent-query").press("Enter");
      await expect(page.getByTestId("talent-chip-skill-0")).toContainText("Rust");
      await expect(page.getByTestId("talent-chip-location")).toContainText("01310-100");
      const { result } = (await (await translated).json()) as Schema["NaturalSearchResult"];
      const ranked = result.items.map((item) => item.candidate.full_name);
      expect([...ranked].sort()).toEqual(matching.map(({ name }) => name).sort());
      await expect(page.getByTestId("talent-results").getByTestId("talent-candidate-link")).toHaveText(
        ranked.map((name) => name ?? ""),
      );
    });

    const job = await openJob(app, unit, recruiter, approver, undefined, app.locale, {
      title: "Senior Backend Engineer",
      location_city: "Sao Paulo",
      location_subdivision_code: "BR-SP",
      location_postal_code: "01310-100",
      workplace_type: "onsite",
      requirements_json: {
        criteria: [
          { name: "Rust", weight: 60 },
          { name: "PostgreSQL", weight: 40 },
        ],
      },
    });
    const applied = job.stage("applied");
    await owner.write("patch", `/v1/business-units/${unit}/jobs/${job.id}/stages/${applied}`, {
      entry_automations: [{ type: "send_candidate_email", subject: "Welcome", body: "Thank you for your interest." }],
    } satisfies Schema["UpdatePipelineStage"]);

    const column = page.getByTestId("rediscovery-column");
    let suggestions: Schema["RediscoverySuggestion"][] = [];
    const suggestionOf = (candidate: PoolCandidate) => {
      const found = suggestions.find((item) => item.candidate.id === idOf(candidate));
      if (!found) throw new Error(`No suggestion for ${candidate.name}.`);
      return found;
    };

    await test.step("the column fills with the consenting candidates that match, in order", async () => {
      const rediscovery = `/v1/business-units/${unit}/jobs/${job.id}/rediscovery`;
      await expect
        .poll(async () => (await owner.read<Schema["JobRediscovery"]>(rediscovery)).run?.status, {
          timeout: 120_000,
          intervals: [2_000],
        })
        .toBe("succeeded");
      suggestions = (await owner.read<Schema["JobRediscovery"]>(rediscovery)).items;
      expect(suggestions.map((item) => item.candidate.id).sort()).toEqual(matching.map(idOf).sort());

      await app.open(job.path);
      await expect(column.getByTestId("rediscovery-count")).toHaveText("3");
      await expect(column.locator('[data-testid^="rediscovery-open-"]')).toHaveText(
        suggestions.map((item) => item.candidate.full_name),
      );
      for (const [index, suggestion] of suggestions.entries()) {
        await expect(column.getByTestId(`rediscovery-rank-${suggestion.id}`)).toHaveText(`#${index + 1}`);
        await expect(column.getByTestId(`rediscovery-badge-${suggestion.id}`)).toHaveText(
          app.t("pipeline.rediscovery.badge"),
        );
        await expect(column.getByTestId(`rediscovery-skills-${suggestion.id}`)).toContainText("Rust");
      }
      for (const candidate of [carla, ...excluded]) await expect(column).not.toContainText(candidate.name);
      await expect(column.getByTestId(`rediscovery-contact-${suggestionOf(felipe).id}`)).toHaveText("+5511912345678");
      await shoot(page, (name) => testInfo.outputPath(name), "board");
    });

    const phoneOnly = suggestionOf(felipe);
    const dialog = page.getByTestId("rediscovery-add-dialog");
    const email = dialog.getByTestId("rediscovery-automation-send_candidate_email");
    const applications = () =>
      owner.read<{ items: Schema["PipelineApplicationCard"][] }>(
        `/v1/business-units/${unit}/jobs/${job.id}/applications?stage_id=${applied}`,
      );

    await test.step("a candidate with no e-mail is added only once the changed plan is confirmed", async () => {
      await page.getByTestId(`rediscovery-open-${phoneOnly.id}`).click();
      const sheet = page.getByTestId("rediscovery-sheet");
      await expect(sheet.getByTestId("rediscovery-why-skills")).toContainText("Rust");
      await expect(sheet.getByTestId("rediscovery-candidate")).toHaveAttribute("href", `/candidates/${idOf(felipe)}`);
      await shoot(page, (name) => testInfo.outputPath(name), "drawer");
      await page.getByTestId("rediscovery-add").click();
      await expect(dialog.getByTestId("rediscovery-add-stage")).toContainText(app.t("pipeline.stages.applied"));
      await expect(email).toHaveAttribute("data-outcome", "unavailable_no_email");
      await expect(email).toContainText(app.t("pipeline.rediscovery.outcome.unavailable_no_email"));
      await shoot(page, (name) => testInfo.outputPath(name), "add-dialog");

      await owner.changeCandidateEmail(unit, idOf(felipe), uniqueEmail(account, "felipe"));
      app.monitor.expectErrorResponse({ url: /\/rediscovery-suggestions\/[^/]+\/add$/, status: 409 });
      await page.getByTestId("rediscovery-add-confirm").click();
      await expect(dialog.getByTestId("rediscovery-plan-changed")).toHaveText(
        app.t("pipeline.rediscovery.planChanged"),
      );
      await expect(email).toHaveAttribute("data-outcome", "runs");
      expect((await applications()).items).toEqual([]);

      await page.getByTestId("rediscovery-add-confirm").click();
      await expect(dialog).toHaveCount(0);
      const stage = page.getByTestId(`pipeline-column-${applied}`);
      await expect(stage).toContainText(felipe.name);
      const [application] = (await applications()).items;
      expect(application?.source).toBe("talent_rediscovery");
      await expect(stage.getByTestId(`pipeline-rediscovered-${application?.id}`)).toBeVisible();
      await expect(column.getByTestId(`rediscovery-card-${phoneOnly.id}`)).toHaveCount(0);
      await expect(column.getByTestId("rediscovery-count")).toHaveText("2");
      await expect(column.getByRole("heading", { level: 2 })).toBeFocused();
      // Every line of the card fits its fixed height, the badge included.
      const card = stage.getByTestId(`pipeline-card-${application?.id}`);
      const overlaps = await card.evaluate((element) => {
        const lines = Array.from(element.children, (child) => {
          const box = child.getBoundingClientRect();
          // What a line draws, which a squeezed flex child can draw outside its own box.
          const drawn = Array.from(child.querySelectorAll("*"), (node) => node.getBoundingClientRect());
          return {
            top: Math.min(box.top, ...drawn.filter((r) => r.height > 0).map((r) => r.top)),
            bottom: Math.max(box.bottom, ...drawn.map((r) => r.bottom)),
          };
        });
        const edge = element.getBoundingClientRect().bottom;
        return lines.filter((line, index) => line.bottom > (lines[index + 1]?.top ?? edge) + 0.5).length;
      });
      expect(overlaps).toBe(0);
      await shoot(page, (name) => testInfo.outputPath(name), "added");
    });

    await test.step("a dismissed suggestion leaves the column", async () => {
      const dismissed = suggestionOf(bruno);
      await page.getByTestId(`rediscovery-open-${dismissed.id}`).click();
      await page.getByTestId("rediscovery-dismiss").click();
      await expect(page.getByTestId("rediscovery-sheet")).toHaveCount(0);
      await expect(column.getByTestId(`rediscovery-card-${dismissed.id}`)).toHaveCount(0);
      await expect(column.getByTestId("rediscovery-count")).toHaveText("1");
      await expect(column.getByRole("heading", { level: 2 })).toBeFocused();
      await page.reload();
      await expect(column.getByTestId("rediscovery-count")).toHaveText("1");
      await expect(column).toContainText(ana.name);
      await page.screenshot({ path: testInfo.outputPath("rediscovery-board.png"), fullPage: true });
    });

    await test.step("an add of a suggestion a colleague decided says so and offers no retry", async () => {
      const decided = suggestionOf(ana);
      await page.getByTestId(`rediscovery-open-${decided.id}`).click();
      await owner.write("post", `/v1/business-units/${unit}/rediscovery-suggestions/${decided.id}/dismiss`);
      app.monitor.expectErrorResponse({ url: /\/rediscovery-suggestions\/[^/]+\/add-plan$/, status: 409 });
      await page.getByTestId("rediscovery-add").click();
      await expect(dialog.getByTestId("rediscovery-add-error")).toHaveText(app.t("pipeline.rediscovery.error.decided"));
      await expect(dialog.getByTestId("rediscovery-plan-error")).toHaveCount(0);
      await expect(dialog.getByTestId("rediscovery-add-confirm")).toHaveCount(0);
      await expect(column.getByTestId(`rediscovery-card-${decided.id}`)).toHaveCount(0);
      await dialog.getByTestId("rediscovery-add-cancel").click();
    });
  } finally {
    await owner.dispose();
  }
});
