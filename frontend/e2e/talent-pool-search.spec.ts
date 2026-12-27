// The talent pool search journey against the real handlers and the fake provider (talent pool
// search and rediscovery spec §9 S4). `talent-pool-contract-ui.spec.ts` covers what no live API
// can force.
import type { Page, Request } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { type PoolCandidate, seedPoolCandidate } from "./support/talent-seed";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";

const saoPaulo = { postalCode: "01310-100", name: "Sao Paulo" };
const rio = { postalCode: "20040-002", name: "Rio de Janeiro" };
const skills = ["Rust", "PostgreSQL"];

const ana: PoolCandidate = {
  name: "Ana Pool",
  city: saoPaulo,
  positions: [
    { title: "Backend Engineer", start: "2018-01", end: "2021-12" },
    { title: "Senior Backend Engineer", start: "2022-01" },
  ],
  skills,
  preferences: { contract_types: ["clt"], desired_pay: { currency: "BRL", period: "month", min_cents: 1_500_000 } },
  consents: "both",
};

const bruno: PoolCandidate = {
  name: "Bruno Pool",
  city: saoPaulo,
  positions: [{ title: "Backend Developer", start: "2021-01" }],
  skills,
  consents: "both",
};

/** Matches everything but the radius. */
const carla: PoolCandidate = {
  name: "Carla Pool",
  city: rio,
  positions: [{ title: "Backend Engineer", start: "2019-01" }],
  skills,
  consents: "both",
};

const phoneOnly: PoolCandidate = {
  name: "Felipe Phone",
  city: saoPaulo,
  positions: [{ title: "Platform Engineer", start: "2020-01" }],
  skills,
  consents: "both",
  contact: { phone: "+5511912345678" },
};

const taxIdOnly: PoolCandidate = {
  name: "Gabriela Tax",
  city: saoPaulo,
  positions: [{ title: "Software Developer", start: "2017-01" }],
  skills,
  consents: "both",
  contact: { taxId: "529.982.247-25" },
};

/** Both would match the search; each lacks one consent. */
const excluded: PoolCandidate[] = [
  { ...ana, name: "Diego Ai Only", consents: "ai_only" },
  { ...ana, name: "Elisa Withdrawn", consents: "talent_pool_withdrawn" },
];

const pool = [ana, bruno, carla, phoneOnly, taxIdOnly, ...excluded];

/** Types a query in plain words. The fixture test reads each literal query from these calls. */
async function searchInPlainWords(page: Page, query: string) {
  await page.getByTestId("talent-query").fill(query);
  await page.getByTestId("talent-query").press("Enter");
}

const names = (page: Page) => page.getByTestId("talent-results").getByTestId("talent-candidate-link");

const naturalSearches = (requests: Request[]) =>
  requests.filter((request) => request.url().endsWith("/talent-pool/natural-search"));

test.describe("Talent pool search", () => {
  test("a recruiter searches in plain words, widens the search, reloads it, and reads why", async ({
    app,
    page,
    account,
    browser,
  }, testInfo) => {
    test.setTimeout(300_000);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const unit = await owner.createUnit(`Talent Pool ${randomUUID().slice(0, 8)}`);
    const seed = { browser, owner, appOrigin: app.monitor.appOrigin, unit, locale: app.locale };
    const ids = new Map<string, string>();
    for (const candidate of pool) {
      ids.set(candidate.name, await seedPoolCandidate(seed, candidate));
    }
    const row = (candidate: PoolCandidate) => page.getByTestId(`talent-row-${ids.get(candidate.name)}`);

    await test.step("the parses reach the pool", async () => {
      // Sparse polling: a user may run 60 searches a minute.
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
        .toBe(5);
    });
    await owner.dispose();

    await app.open("/talent-pool");
    await page.getByTestId("business-unit-switcher-trigger").click();
    await page.getByTestId(`business-unit-option-${unit}`).click();
    await expect(page.getByTestId("page-talent-pool")).toBeVisible();

    const requests: Request[] = [];
    page.on("request", (request) => requests.push(request));
    const sorted = (candidates: PoolCandidate[]) => candidates.map((candidate) => candidate.name).sort();
    const nearby = sorted([ana, bruno, phoneOnly, taxIdOnly]);
    // Candidates tied in a branch are split by their random IDs (spec §7.2), so the expected order
    // is the one the server answered.
    const answer = (path: string) =>
      page.waitForResponse((response) => response.url().endsWith(`/talent-pool/${path}`));
    let ranked: string[] = [];

    await test.step("the query is read as chips and ranks the consenting candidates", async () => {
      const translated = answer("natural-search");
      if (app.locale === "pt-BR") {
        await searchInPlainWords(
          page,
          "pessoas engenheiras de backend com rust e postgresql com pelo menos 3 anos a ate 30 km de 01310-100 ganhando ate 20000 por mes como clt",
        );
      } else {
        await searchInPlainWords(
          page,
          "rust and postgresql backend engineers with at least 3 years within 30 km of 01310-100 earning up to 20000 per month as clt",
        );
      }
      await expect(page.getByTestId("talent-chip-skill-0")).toContainText("Rust");
      await expect(page.getByTestId("talent-chip-skill-1")).toContainText("PostgreSQL");
      await expect(page.getByTestId("talent-chip-experience")).toContainText("3");
      await expect(page.getByTestId("talent-chip-location")).toContainText("30 km");
      await expect(page.getByTestId("talent-chip-location")).toContainText("01310-100");
      await expect(page.getByTestId("talent-chip-compensation")).toContainText("R$");
      await expect(page.getByTestId("talent-chip-contract_type-clt")).toContainText("CLT");
      const { result } = (await (await translated).json()) as components["schemas"]["NaturalSearchResult"];
      ranked = result.items.map((item) => item.candidate.full_name ?? "");
      expect([...ranked].sort()).toEqual(nearby);
      await expect(names(page)).toHaveText(ranked);
      for (const candidate of excluded) {
        await expect(page.getByTestId("page-talent-pool")).not.toContainText(candidate.name);
      }
      await expect(page.getByTestId("talent-semantic-unavailable")).toHaveCount(0);
    });

    await test.step("a candidate with no email shows the phone, or says so", async () => {
      await expect(row(phoneOnly).getByTestId("talent-candidate-contact")).toContainText("+5511912345678");
      await expect(row(taxIdOnly).getByTestId("talent-candidate-contact")).toHaveText(app.t("talentPool.noEmail"));
    });

    await test.step("removing the radius lets a farther candidate join at its rank", async () => {
      const searched = answer("search");
      await page.getByTestId("talent-chip-location-remove").click();
      await expect(page.getByTestId("talent-chip-location")).toHaveCount(0);
      const { items } = (await (await searched).json()) as components["schemas"]["TalentSearchResult"];
      ranked = items.map((item) => item.candidate.full_name ?? "");
      expect([...ranked].sort()).toEqual(sorted([ana, bruno, carla, phoneOnly, taxIdOnly]));
      await expect(names(page)).toHaveText(ranked);
      expect(naturalSearches(requests)).toHaveLength(1);
    });

    await test.step("only the fragment holds the search, and a reload translates nothing", async () => {
      const fragment = decodeURIComponent(new URL(page.url()).hash);
      expect(fragment).toContain("PostgreSQL");
      requests.length = 0;
      await page.reload();
      await expect(names(page)).toHaveText(ranked);
      await expect(page.getByTestId("talent-chip-skill-1")).toContainText("PostgreSQL");
      await expect(page.getByTestId("talent-chip-compensation")).toContainText("R$");
      await expect(page.getByTestId("talent-chip-location")).toHaveCount(0);
      expect(naturalSearches(requests)).toHaveLength(0);
      for (const request of requests) {
        expect(decodeURIComponent(request.url())).not.toMatch(/postgresql|engineers|engenheiras|01310/i);
      }
    });

    await test.step("the first result says why it ranks there", async () => {
      await page.getByTestId("talent-why-1").click();
      await expect(page.getByTestId("talent-why-content")).toBeVisible();
      await expect(page.getByTestId("talent-why-skills")).toContainText("Rust");
      await page.screenshot({ path: testInfo.outputPath("talent-pool-why.png"), fullPage: true });
    });

    await test.step("a phone typed in a sentence is refused, marked and looked up", async () => {
      await page.keyboard.press("Escape");
      const phone = "(11) 91234-5678";
      app.monitor.expectErrorResponse({ url: /\/talent-pool\/natural-search$/, status: 422 });
      const refused = answer("natural-search");
      if (app.locale === "pt-BR") await searchInPlainWords(page, "quem atende no (11) 91234-5678 e sabe rust");
      else await searchInPlainWords(page, "who answers at (11) 91234-5678 and knows rust");
      expect((await refused).status()).toBe(422);
      await expect(page.getByTestId("talent-key-refused")).toBeVisible();
      await expect(page.locator("mark")).toHaveText(phone);
      await page.getByTestId("talent-run-0-lookup").click();
      const found = page.getByTestId("talent-lookup-run-0");
      await expect(found.getByTestId("talent-match-link")).toHaveText(phoneOnly.name);
      await expect(found.getByTestId("talent-match-key")).toHaveText(app.t("talentPool.lookup.foundBy.phone"));
      expect(decodeURIComponent(new URL(page.url()).hash)).not.toMatch(/91234|answers|atende/);
      await page.screenshot({ path: testInfo.outputPath("talent-pool-lookup.png"), fullPage: true });
    });
  });
});
