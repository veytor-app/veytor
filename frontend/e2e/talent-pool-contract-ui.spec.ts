// The talent pool search page against the committed contract fixtures, for what no live API can
// force. `talent-pool-search.spec.ts` proves the journey against the real handlers.
import { expect, type Page, type Request, type Route, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { translate } from "./support/locale-bundles";
import {
  talentPoolFixtureIds as ids,
  naturalSearchFixture,
  talentKeyInQueryFixture,
  talentLookupFixture,
  talentSearchFixture,
  useTalentPoolFixture,
} from "./support/talent-pool";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

type Schema = components["schemas"];
type Me = Schema["Me"];

const me: Me = {
  business_units: [
    {
      id: ids.businessUnit,
      name: "Engineering",
      archived: false,
      country_code: "US",
      currency_code: "USD",
      distance_unit: "mi",
      is_external_client: false,
    },
  ],
  organization: { id: ids.businessUnit, name: "Example", slug: "example" },
  edition: "community",
  enterprise_modules: [],
  permissions: {
    organization: ["organization.read"],
    business_units: { [ids.businessUnit]: ["candidates.read", "candidates.pii.read", "candidates.manage"] },
  },
  user: { id: ids.candidate, org_role: "member", display_name: "Example Recruiter", email: "r@example.test" },
};

async function open(page: Page, appLocale: string, path = "/talent-pool") {
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await page.route("**/v1/countries/US/job-profile", (route) =>
    route.fulfill({
      json: {
        pack: "us",
        rules_version: "1",
        languages: ["en-US"],
        pay_transparency: {},
        contract_types: [{ id: "full_time", label: "Full time" }],
      },
    }),
  );
  // biome-ignore lint/correctness/useHookAtTopLevel: This is a Playwright HTTP fixture, not a React hook.
  await useTalentPoolFixture(page);
  await page.goto(path);
  if (appLocale !== "en-US") {
    await page.getByTestId("locale-switcher").click();
    await page.getByTestId(`locale-option-${appLocale}`).click();
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
}

function record(page: Page) {
  const requests: Request[] = [];
  page.on("request", (request) => requests.push(request));
  return requests;
}

const posts = (requests: Request[], suffix: string) =>
  requests.filter((request) => request.method() === "POST" && request.url().endsWith(`/talent-pool/${suffix}`));

const fragment = (page: Page) => decodeURIComponent(new URL(page.url()).hash);

async function search(page: Page, query: string) {
  await page.getByTestId("talent-query").fill(query);
  await page.getByTestId("talent-query").press("Enter");
}

scenario("reads a search as chips, edits them, and reloads without a translation", async ({ page, appLocale }) => {
  const requests = record(page);
  await open(page, appLocale);
  const hint = translate(appLocale, "talentPool.queryHint").replace(/<\/?candidates>/g, "");
  await expect(page.getByTestId("talent-query")).toHaveAccessibleDescription(hint);
  await expect(page.getByTestId("talent-query-hint").getByRole("link")).toHaveAttribute("href", "/candidates");
  await search(page, "senior payments engineers");

  await expect(page.getByTestId("talent-chip-skill-0")).toContainText("Rust");
  await expect(page.getByTestId("talent-chip-location")).toContainText("78701");
  await expect(page.getByTestId("talent-chip-compensation")).toBeVisible();
  await expect(page.getByTestId("talent-unparsed")).toContainText("who like mentoring");
  await expect(page.getByTestId("talent-chip-location")).toContainText(
    translate(appLocale, "jobs.workflow.rules.talent_search.country_without_place"),
  );
  await expect(page.getByTestId(`talent-row-${ids.candidate}`)).toContainText("+15125550100");
  expect(fragment(page)).toContain("payments experience");
  expect(new URL(page.url()).search).toBe("");

  await page.getByTestId("talent-why-1").click();
  await expect(page.getByTestId("talent-why-content")).toContainText("812/1000");
  await page.keyboard.press("Escape");

  await page.getByTestId("talent-chip-location-remove").click();
  await expect(page.getByTestId("talent-chip-location")).toHaveCount(0);
  await expect.poll(() => fragment(page)).not.toContain("78701");
  expect(posts(requests, "natural-search")).toHaveLength(1);

  const reloaded = record(page);
  await page.reload();
  await expect(page.getByTestId("talent-chip-skill-0")).toContainText("Rust");
  await expect(page.getByTestId("talent-results")).toBeVisible();
  expect(posts(reloaded, "search")).toHaveLength(1);
  expect(posts(reloaded, "natural-search")).toHaveLength(0);

  for (const request of [...requests, ...reloaded]) {
    const url = decodeURIComponent(request.url());
    for (const value of ["payments", "Rust", "78701"]) {
      expect(url).not.toContain(value);
    }
  }
});

const protectedTerm = (word: string, pointer: string, start: number): Schema["TalentSearchFinding"] => ({
  rule_id: "talent_search.protected_term",
  code: "talent_search.protected_term",
  severity: "warn",
  category: word.toLowerCase() === "jovem" ? "age" : "sex_or_gender",
  pointer,
  start,
  end: start + word.length,
  excerpt: word,
});

scenario("says once which words for sex or age do not rank the search", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await page.route("**/talent-pool/natural-search", (route) =>
    route.fulfill({
      json: {
        interpretation: {
          semantic_text: "male jovem engineer",
          filter: { skills: [{ name: "female founders" }] },
          unparsed: [],
          notes: [],
        },
        result: {
          ...talentSearchFixture,
          findings: [
            protectedTerm("Male", "/query", 0),
            protectedTerm("jovem", "/query", 5),
            protectedTerm("male", "/semantic_text", 0),
            protectedTerm("jovem", "/semantic_text", 5),
            protectedTerm("female", "/filter/skills/0/name", 0),
          ],
        },
      },
    }),
  );
  await search(page, "Male jovem engineer");

  const message = translate(appLocale, "jobs.workflow.rules.talent_search.protected_term");
  const words = translate(appLocale, "talentPool.findingWords");
  const testId = "talent-finding-talent_search.protected_term";
  const chip = page.getByTestId("talent-chip-skill-0");
  await expect(chip.getByTestId(testId)).toHaveText(`${message} ${words} female`);
  await expect(page.getByTestId(testId)).toHaveCount(2);
  await expect(page.getByTestId(testId).last()).toHaveText(`${message} ${words} Male · jovem`);
});

scenario("marks the word when words for sex or age are the whole search", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await page.route("**/talent-pool/natural-search", (route) =>
    route.fulfill({
      status: 422,
      contentType: "application/problem+json",
      json: {
        type: "https://example.test/problems/validation-failed",
        title: "validation-failed",
        status: 422,
        errors: [
          {
            pointer: "/query",
            message: "Remove the blocked words.",
            code: "talent_search.query_blocked",
            rule_id: "talent_search.protected_term",
            start: 0,
            end: 5,
          },
        ],
      },
    }),
  );
  await search(page, "jovem");
  await expect(page.getByTestId("talent-blocked")).toBeVisible();
  await expect(page.getByTestId("talent-run-0").locator("mark")).toHaveText("jovem");
  await expect(page.getByTestId("talent-run-0")).toContainText(
    translate(appLocale, "jobs.workflow.rules.talent_search.protected_term"),
  );
});

scenario("marks a contact key, and looks keys up without touching the URL", async ({ page, appLocale }) => {
  const requests = record(page);
  await open(page, appLocale);
  await page.route("**/talent-pool/natural-search", (route) =>
    route.fulfill({
      status: 422,
      contentType: "application/problem+json",
      json: {
        ...talentKeyInQueryFixture,
        errors: [{ ...talentKeyInQueryFixture.errors?.[0], pointer: "/query", start: 5, end: 20 }],
      },
    }),
  );
  await search(page, "call 512 555 0100 x now");
  await expect(page.getByTestId("talent-run-0").locator("mark")).toHaveText("512 555 0100 x ");
  await page.getByTestId("talent-run-0-lookup").click();
  await expect(page.getByTestId("talent-lookup-run-0")).toContainText(
    translate(appLocale, "talentPool.lookup.foundBy.phone"),
  );

  // A short national phone is accepted by a search, so the lookup is offered without a refusal.
  await page.getByTestId("talent-query").fill("555 0100");
  await page.getByTestId("talent-lookup").click();
  await expect(page.getByTestId("talent-lookup-query").getByTestId("talent-match-link")).toBeVisible();
  expect(posts(requests, "lookup").at(-1)?.postDataJSON()).toEqual({ key: "555 0100" });
  expect(new URL(page.url()).hash).toBe("");
});

scenario("says when a candidate has no contact key and when meaning was not searched", async ({ page, appLocale }) => {
  await open(page, appLocale);
  const [first] = talentSearchFixture.items;
  await page.route("**/talent-pool/natural-search", (route) =>
    route.fulfill({
      json: {
        interpretation: { semantic_text: "rust", filter: {}, unparsed: [], notes: [] },
        result: {
          ...talentSearchFixture,
          semantic: "unavailable",
          items: [{ ...first, candidate: { ...first?.candidate, phone: null } }],
          total: 1,
        },
      },
    }),
  );
  await search(page, "rust");
  await expect(page.getByTestId("talent-candidate-contact")).toHaveText(translate(appLocale, "talentPool.noEmail"));
  await expect(page.getByTestId("talent-semantic-unavailable")).toBeVisible();
});

/** Signs in on the open sign-in page; the API answers for `account` from then on. */
async function signInAs(page: Page, account: Me) {
  await page.route("**/v1/me", (route) => route.fulfill({ json: account }));
  await page.route("**/v1/auth/sessions", (route) => route.fulfill({ status: 201, json: account }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await page.route("**/v1/countries/US/job-profile", (route) => route.fulfill({ status: 404 }));
  // biome-ignore lint/correctness/useHookAtTopLevel: This is a Playwright HTTP fixture, not a React hook.
  await useTalentPoolFixture(page);
  await page.getByTestId("field-organization").fill("example");
  await page.getByTestId("field-email").fill("r@example.test");
  await page.getByTestId("field-password").fill("correct horse battery staple");
  await page.getByTestId("auth-submit").click();
}

/** Runs a search, then lets the session end on the next chip edit. */
async function expireOnEdit(page: Page) {
  await search(page, "senior payments engineers");
  await expect(page.getByTestId("talent-chip-location")).toBeVisible();
  await page.route(
    "**/talent-pool/search",
    (route) =>
      route.fulfill({
        status: 401,
        contentType: "application/problem+json",
        json: { type: "urn:talvoro:problem:unauthenticated", title: "unauthenticated", status: 401 },
      }),
    { times: 1 },
  );
  await page.getByTestId("talent-chip-location-remove").click();
  await expect(page).toHaveURL(/\/auth\/sign-in/);
}

scenario("keeps a shared link's text out of the sign-in URL", async ({ page }) => {
  await page.route("**/v1/me", (route) =>
    route.fulfill({
      status: 401,
      contentType: "application/problem+json",
      json: { type: "urn:talvoro:problem:unauthorized", title: "unauthorized", status: 401 },
    }),
  );
  await page.goto(
    `/talent-pool#s=${encodeURIComponent(
      JSON.stringify({ businessUnitId: ids.businessUnit, semanticText: "payments", filter: {} }),
    )}`,
  );
  await expect(page).toHaveURL(/\/auth\/sign-in/);
  expect(page.url()).not.toContain("payments");

  // The link has no owner: whoever signs in gets it.
  await signInAs(page, me);
  await expect(page.getByTestId("talent-semantic")).toHaveValue("payments");
});

scenario("keeps the search out of the sign-in URL when the session expires", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await expireOnEdit(page);
  const url = new URL(page.url());
  expect(url.searchParams.get("redirect")).toBe("/talent-pool");
  expect(url.hash).toBe("");

  await signInAs(page, me);

  await expect(page.getByTestId("talent-chip-location")).toBeVisible();
  await expect(page.getByTestId("talent-results")).toBeVisible();
  expect(fragment(page)).toContain("payments experience");
});

scenario("drops the kept search when another user signs in", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await expireOnEdit(page);
  const requests = record(page);
  await signInAs(page, {
    ...me,
    user: { id: ids.businessUnit, org_role: "member", display_name: "Other Recruiter", email: "o@example.test" },
  });

  await expect(page.getByTestId("page-talent-pool")).toBeVisible();
  await expect(page.getByTestId("talent-interpretation")).toHaveCount(0);
  expect(posts(requests, "search")).toHaveLength(0);
  expect(new URL(page.url()).hash).toBe("");
  expect(await page.evaluate(() => sessionStorage.getItem("talent-pool.pending-fragment"))).toBeNull();
});

scenario("drops the search when another account signs in from a second tab", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await search(page, "senior payments engineers");
  await expect(page.getByTestId("talent-chip-location")).toBeVisible();
  const requests = record(page);
  await page.route("**/v1/me", (route) =>
    route.fulfill({
      json: {
        ...me,
        user: { id: ids.businessUnit, org_role: "member", display_name: "Other Recruiter", email: "o@example.test" },
      },
    }),
  );
  // The window-focus check of the session is how this tab learns of the other sign-in.
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));

  await expect(page.getByTestId("talent-interpretation")).toHaveCount(0);
  await expect(page.getByTestId("page-talent-pool")).toBeVisible();
  await expect(page.getByTestId("talent-query")).toHaveValue("");
  expect(new URL(page.url()).hash).toBe("");
  expect(posts(requests, "search")).toHaveLength(0);
});

/** Signs out from the user menu, which opens sign-in as a new history entry over the search. */
async function signOutOverSearch(page: Page) {
  await search(page, "senior payments engineers");
  await expect(page.getByTestId("talent-chip-location")).toBeVisible();
  await page.route("**/v1/auth/sessions/current", (route) => route.fulfill({ status: 204 }));
  await page.route("**/v1/me", (route) =>
    route.fulfill({
      status: 401,
      contentType: "application/problem+json",
      json: { type: "urn:talvoro:problem:unauthorized", title: "unauthorized", status: 401 },
    }),
  );
  await page.getByTestId("user-menu").click();
  await page.getByTestId("sign-out").click();
  await expect(page).toHaveURL(/\/auth\/sign-in/);
}

const otherMe: Me = {
  ...me,
  user: { id: ids.businessUnit, org_role: "member", display_name: "Other Recruiter", email: "o@example.test" },
};

scenario("does not run a signed-out user's search when the next user goes back", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await signOutOverSearch(page);
  await signInAs(page, otherMe);
  await expect(page.getByTestId("user-menu")).toBeVisible();
  const requests = record(page);
  await page.goBack();
  // The sign-in page is between the two app pages.
  if (/\/auth\/sign-in/.test(page.url())) {
    await page.goBack();
  }

  await expect(page.getByTestId("page-talent-pool")).toBeVisible();
  await expect.poll(() => new URL(page.url()).hash).toBe("");
  await expect(page.getByTestId("talent-interpretation")).toHaveCount(0);
  expect(posts(requests, "search")).toHaveLength(0);
});

scenario("keeps the owner of a search that is reached by Back while signed out", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await signOutOverSearch(page);
  await page.goBack();
  await expect(page).toHaveURL(/\/auth\/sign-in\?redirect=%2Ftalent-pool$/);
  const requests = record(page);
  await signInAs(page, otherMe);

  await expect(page.getByTestId("page-talent-pool")).toBeVisible();
  await expect(page.getByTestId("talent-interpretation")).toHaveCount(0);
  expect(posts(requests, "search")).toHaveLength(0);
});

scenario("restores the search when the same user goes back after signing out", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await signOutOverSearch(page);
  await page.goBack();
  await expect(page).toHaveURL(/\/auth\/sign-in/);
  await signInAs(page, me);

  await expect(page.getByTestId("talent-chip-location")).toBeVisible();
  expect(fragment(page)).toContain("payments experience");
});

scenario("leaves focus where the user moved it while a chip removal was in flight", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await search(page, "senior payments engineers");
  await expect(page.getByTestId("talent-chip-location")).toBeVisible();
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/talent-pool/search", async (route) => {
    await held;
    await route.fallback();
  });
  await page.getByTestId("talent-chip-location-remove").press("Enter");
  await expect(page.getByTestId("talent-searching")).toBeVisible();
  await page.getByTestId("talent-semantic").focus();
  release();

  await expect(page.getByTestId("talent-chip-location")).toHaveCount(0);
  await expect(page.getByTestId("talent-chip-skill-0-remove")).toBeEnabled();
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await expect(page.getByTestId("talent-semantic")).toBeFocused();
});

scenario("shows the answer of the latest lookup when an older one arrives last", async ({ page, appLocale }) => {
  await open(page, appLocale);
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/talent-pool/lookup", async (route) => {
    if (route.request().postDataJSON().key !== "555 0100") {
      return route.fulfill({ json: talentLookupFixture });
    }
    await held;
    const stale = JSON.parse(JSON.stringify(talentLookupFixture).replaceAll("Example Candidate", "Stale Holder"));
    return route.fulfill({ json: stale });
  });
  for (const key of ["555 0100", "555 0199"]) {
    await page.getByTestId("talent-query").fill(key);
    await page.getByTestId("talent-lookup").click();
  }
  const result = page.getByTestId("talent-lookup-query");
  await expect(result).toContainText("Example Candidate");

  const answered = page.waitForEvent("requestfinished", (request) => request.postDataJSON()?.key === "555 0100");
  release();
  await (await (await answered).response())?.finished();
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await expect(result).toContainText("Example Candidate");
  await expect(result).not.toContainText("Stale Holder");
});

scenario("keeps keyboard focus by the chips after an edit", async ({ page, appLocale }) => {
  await open(page, appLocale);
  await search(page, "senior payments engineers");
  const chips = page.getByTestId("talent-interpretation");

  await page.getByTestId("talent-chip-location-remove").press("Enter");
  await expect(page.getByTestId("talent-chip-location")).toHaveCount(0);
  await expect(chips.locator("li button:focus")).toHaveCount(1);

  await page.getByTestId("talent-semantic").fill("ledgers");
  await page.getByTestId("talent-semantic-update").press("Enter");
  await expect(page.getByTestId("talent-semantic")).toBeFocused();
  await expect.poll(() => fragment(page)).toContain("ledgers");
  await expect(page.getByTestId("talent-semantic")).toBeFocused();
});

scenario("ignores an answer that arrives after the user left the page", async ({ page, appLocale }) => {
  await open(page, appLocale);
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/talent-pool/natural-search", async (route) => {
    await held;
    await route.fallback();
  });
  // The page the user leaves for reads its own list, which this signed-out API would refuse.
  await page.route(
    ({ pathname }) =>
      pathname.startsWith(`/v1/business-units/${ids.businessUnit}/`) && !pathname.includes("/talent-pool/"),
    (route) => route.fulfill({ json: { items: [], next_cursor: null } }),
  );
  await search(page, "senior payments engineers");
  await expect(page.getByTestId("talent-translating")).toBeVisible();
  await page.getByTestId("talent-query-hint").getByRole("link").click();
  await expect(page.getByTestId("page-talent-pool")).toHaveCount(0);

  const answered = page.waitForEvent("requestfinished", (request) => request.url().endsWith("/natural-search"));
  release();
  await (await (await answered).response())?.finished();
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  expect(new URL(page.url()).pathname).toBe("/candidates");
  expect(new URL(page.url()).hash).toBe("");
});

const consent = (status: "active" | "none") => ({ status, since: null, expires_at: null });

const storedPay = { min_cents: 16000000, currency: "USD", period: "year" };

async function serveCandidate(page: Page, preferences: Schema["CandidateBody"]["job_preferences"]) {
  const candidate = {
    id: ids.candidate,
    business_unit_id: ids.businessUnit,
    full_name: "Example Candidate",
    email: "candidate@example.test",
    phone: null,
    linkedin_url: null,
    tax_id: null,
    country_code: "US",
    postal_code: null,
    locale: "en-US",
    masked_fields: [],
    consents: { talent_pool: consent("none"), ai_scoring: consent("active"), interview_recording: consent("none") },
    created_at: "2026-01-01T09:00:00Z",
    last_activity_at: "2026-01-01T09:00:00Z",
    retention_until: "2028-01-01T09:00:00Z",
    anonymized_at: null,
    privacy_notice: null,
    job_preferences: preferences,
  };
  const path = `**/v1/business-units/${ids.businessUnit}`;
  let stored = candidate;
  const colleagueSaves = (next: Schema["CandidateBody"]["job_preferences"]) => {
    stored = { ...stored, job_preferences: next };
  };
  /** What a colleague saves between the page's read and each of its next writes. */
  const colleagueSavesBeforeWrite: Schema["CandidateBody"]["job_preferences"][] = [];
  await page.route(`${path}/candidates/${ids.candidate}`, (route) => {
    if (route.request().method() === "PATCH") {
      const { expected_job_preferences: expected, ...changes } = route.request().postDataJSON();
      const unsaved = colleagueSavesBeforeWrite.shift();
      if (unsaved) {
        colleagueSaves(unsaved);
      }
      if (expected && JSON.stringify(expected) !== JSON.stringify(stored.job_preferences)) {
        return route.fulfill({
          status: 409,
          contentType: "application/problem+json",
          json: { type: "urn:talvoro:problem:job-preferences-changed", title: "Job Preferences Changed", status: 409 },
        });
      }
      stored = { ...stored, ...changes };
    }
    return route.fulfill({ json: stored });
  });
  await page.route(`${path}/candidates/${ids.candidate}/resume-parses`, (route) =>
    route.fulfill({ json: { items: [], latest_parse_id: null } }),
  );
  await page.route(`${path}/candidates/${ids.candidate}/documents`, (route) => route.fulfill({ json: { items: [] } }));
  await page.route(`${path}/privacy-requests`, (route) => route.fulfill({ json: { items: [] } }));
  return { colleagueSaves, colleagueSavesBeforeWrite };
}

scenario("shows why a candidate is not in the pool and saves job preferences", async ({ page, appLocale }) => {
  await serveCandidate(page, { desired_pay: storedPay as Schema["DesiredPay"], contract_types: [] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);

  await expect(page.getByTestId("candidate-talent-pool-status")).toHaveAttribute("data-status", "out");
  await expect(page.getByTestId("candidate-talent-pool-reason-talent_pool")).toBeVisible();
  await expect(page.getByTestId("candidate-talent-pool-reason-resume")).toBeVisible();
  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("160000");

  await page.getByTestId("job-preferences-pay").fill("170000");
  await page.getByTestId("job-preferences-contract-full_time").click();
  const saved = page.waitForRequest((request) => request.method() === "PATCH");
  await page.getByTestId("job-preferences-save").click();
  expect((await saved).postDataJSON()).toEqual({
    job_preferences: {
      desired_pay: { min_cents: 17000000, currency: "USD", period: "year" },
      contract_types: ["full_time"],
    },
    expected_job_preferences: { desired_pay: storedPay, contract_types: [] },
  });
  await expect(page.getByTestId("job-preferences-status")).toHaveText(
    translate(appLocale, "talentPool.preferences.saved"),
  );
});

async function savedBody(page: Page) {
  const saved = page.waitForRequest((request) => request.method() === "PATCH");
  await page.getByTestId("job-preferences-save").click();
  return (await saved).postDataJSON();
}

scenario("sends both job preferences for one change and clears the pay", async ({ page, appLocale }) => {
  await serveCandidate(page, { desired_pay: storedPay as Schema["DesiredPay"], contract_types: ["full_time"] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);

  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("160000");
  await page.getByTestId("job-preferences-contract-full_time").click();
  expect(await savedBody(page)).toEqual({
    job_preferences: { desired_pay: storedPay, contract_types: [] },
    expected_job_preferences: { desired_pay: storedPay, contract_types: ["full_time"] },
  });
  await expect(page.getByTestId("job-preferences-status")).toHaveText(
    translate(appLocale, "talentPool.preferences.saved"),
  );

  await page.getByTestId("job-preferences-pay").fill("");
  expect(await savedBody(page)).toEqual({
    job_preferences: { desired_pay: null, contract_types: [] },
    expected_job_preferences: { desired_pay: storedPay, contract_types: [] },
  });
});

scenario("lists the stored contract types of another country so they can be removed", async ({ page, appLocale }) => {
  // `clt` belongs to the Brazil pack, which names it; no pack names `seasonal`.
  await serveCandidate(page, { desired_pay: null, contract_types: ["full_time", "clt", "seasonal"] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);

  const brazilian = page.getByTestId("job-preferences-contract-clt");
  const unnamed = page.getByTestId("job-preferences-contract-seasonal");
  const other = translate(appLocale, "talentPool.preferences.otherCountry");
  await expect(brazilian).toBeChecked();
  await expect(unnamed).toBeChecked();
  await expect(page.getByTestId("job-preferences").getByText(`(${other})`)).toHaveCount(2);
  await expect(page.getByTestId("job-preferences")).toContainText(
    `${translate(appLocale, "jobs.contractTypes.br.clt")} (${other})`,
  );
  await expect(page.getByTestId("job-preferences")).toContainText(`seasonal (${other})`);

  await page.getByTestId("job-preferences-pay").fill("170000");
  expect((await savedBody(page)).job_preferences.contract_types).toEqual(["full_time", "clt", "seasonal"]);

  await brazilian.click();
  await expect(brazilian).not.toBeChecked();
  await brazilian.click();
  await expect(brazilian).toBeChecked();
  await brazilian.click();
  await unnamed.click();
  await expect(unnamed).toBeVisible();
  expect((await savedBody(page)).job_preferences.contract_types).toEqual(["full_time"]);
  await expect(brazilian).toHaveCount(0);
  await expect(unnamed).toHaveCount(0);
});

scenario("shows empty job preference fields when nothing is on file", async ({ page, appLocale }) => {
  await serveCandidate(page, { desired_pay: null, contract_types: [] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);

  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("");
  await expect(page.getByTestId("job-preferences-contract-full_time")).not.toBeChecked();
});

scenario("hides the job preferences that are masked for the caller", async ({ page, appLocale }) => {
  await serveCandidate(page, null);
  await open(page, appLocale, `/candidates/${ids.candidate}`);

  await expect(page.getByTestId("candidate-talent-pool-status")).toBeVisible();
  await expect(page.getByTestId("job-preferences")).toHaveCount(0);
});

scenario("removes the earlier rows only when a search or a next page is refused", async ({ page, appLocale }) => {
  await open(page, appLocale);
  let refusal: "403" | "422" | "lost" | null = null;
  const answer = (route: Route, json: object) => {
    if (refusal === "lost") return route.abort("connectionreset");
    if (!refusal) return route.fulfill({ json });
    return route.fulfill({
      status: Number(refusal),
      contentType: "application/problem+json",
      json: { type: "urn:talvoro:problem:refused", title: "refused", status: Number(refusal) },
    });
  };
  const paged = { ...talentSearchFixture, next_cursor: "page-2" };
  await page.route("**/talent-pool/natural-search", (route) =>
    answer(route, { ...naturalSearchFixture, result: paged }),
  );
  await page.route("**/talent-pool/search", (route) => answer(route, paged));
  const rows = page.getByTestId(/^talent-row-/);
  const settled = page.getByTestId("talent-submit");

  for (const status of ["422", "lost", "403"] as const) {
    for (const again of [() => search(page, "payments"), () => page.getByTestId("talent-next").click()]) {
      refusal = null;
      await search(page, "engineers");
      await expect(rows).toHaveCount(2);
      refusal = status;
      const ended = Promise.race([
        page.waitForEvent("requestfinished", (request) => request.url().includes("search")),
        page.waitForEvent("requestfailed", (request) => request.url().includes("search")),
      ]);
      await again();
      await ended;
      await expect(settled).toBeEnabled();
      await expect(page.getByRole("alert")).toBeVisible();
      await expect(rows).toHaveCount(status === "403" ? 0 : 2);
      await expect(page.getByTestId("talent-chip-skill-0")).toHaveCount(status === "403" ? 0 : 1);
    }
  }
});

scenario("clears the saved, invalid and failed line at the next edit", async ({ page, appLocale }) => {
  await serveCandidate(page, { desired_pay: storedPay as Schema["DesiredPay"], contract_types: [] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);
  const status = page.getByTestId("job-preferences-status");
  const line = (key: string) => translate(appLocale, `talentPool.preferences.${key}`);
  const edits = [
    () => page.getByTestId("job-preferences-pay").fill("170000"),
    () => page.getByTestId("job-preferences-currency").fill("EUR"),
    async () => {
      await page.getByTestId("job-preferences-period").click();
      await page.getByTestId("job-preferences-period-month").click();
    },
    () => page.getByTestId("job-preferences-contract-full_time").click(),
  ];
  for (const edit of edits) {
    await page.getByTestId("job-preferences-save").click();
    await expect(status).toHaveText(line("saved"));
    await edit();
    await expect(status).toBeEmpty();
  }

  await page.getByTestId("job-preferences-pay").fill("abc");
  await page.getByTestId("job-preferences-save").click();
  await expect(status).toHaveText(line("invalid"));
  await page.getByTestId("job-preferences-pay").fill("180000");
  await expect(status).toBeEmpty();

  await page.route(`**/candidates/${ids.candidate}`, (route) => route.abort());
  await page.getByTestId("job-preferences-save").click();
  await expect(status).toHaveText(line("failed"));
  await page.getByTestId("job-preferences-contract-full_time").click();
  await expect(status).toBeEmpty();
});

scenario("keeps what a colleague saved in the part the user did not change", async ({ page, appLocale }) => {
  const pay = storedPay as Schema["DesiredPay"];
  const { colleagueSaves } = await serveCandidate(page, { desired_pay: pay, contract_types: [] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);
  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("160000");

  colleagueSaves({ desired_pay: pay, contract_types: ["full_time"] });
  await page.getByTestId("job-preferences-pay").fill("170000");
  const raised = { ...pay, min_cents: 17000000 };
  expect(await savedBody(page)).toEqual({
    job_preferences: { desired_pay: raised, contract_types: ["full_time"] },
    expected_job_preferences: { desired_pay: pay, contract_types: ["full_time"] },
  });
  await expect(page.getByTestId("job-preferences-contract-full_time")).toBeChecked();

  colleagueSaves({ desired_pay: { ...pay, min_cents: 18000000 }, contract_types: ["full_time"] });
  await page.getByTestId("job-preferences-contract-full_time").click();
  expect(await savedBody(page)).toEqual({
    job_preferences: { desired_pay: { ...pay, min_cents: 18000000 }, contract_types: [] },
    expected_job_preferences: { desired_pay: { ...pay, min_cents: 18000000 }, contract_types: ["full_time"] },
  });
  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("180000");
});

scenario("keeps a colleague's edit made between the read and the write", async ({ page, appLocale }) => {
  const pay = storedPay as Schema["DesiredPay"];
  const { colleagueSavesBeforeWrite } = await serveCandidate(page, { desired_pay: pay, contract_types: [] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);
  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("160000");

  colleagueSavesBeforeWrite.push({ desired_pay: pay, contract_types: ["full_time"] });
  await page.getByTestId("job-preferences-pay").fill("170000");
  await page.getByTestId("job-preferences-save").click();

  await expect(page.getByTestId("job-preferences-status")).toHaveText(
    translate(appLocale, "talentPool.preferences.saved"),
  );
  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("170000");
  await expect(page.getByTestId("job-preferences-contract-full_time")).toBeChecked();
});

scenario("keeps the edits and says so when a colleague saves twice meanwhile", async ({ page, appLocale }) => {
  const pay = storedPay as Schema["DesiredPay"];
  const { colleagueSavesBeforeWrite } = await serveCandidate(page, { desired_pay: pay, contract_types: [] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);
  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("160000");
  const requests = record(page);

  colleagueSavesBeforeWrite.push(
    { desired_pay: pay, contract_types: ["full_time"] },
    { desired_pay: pay, contract_types: [] },
  );
  await page.getByTestId("job-preferences-pay").fill("170000");
  await page.getByTestId("job-preferences-save").click();

  await expect(page.getByTestId("job-preferences-status")).toHaveText(
    translate(appLocale, "talentPool.preferences.changed"),
  );
  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("170000");
  expect(requests.filter((request) => request.method() === "PATCH")).toHaveLength(2);
});

for (const [name, fragment] of [
  ["an older format", { semanticText: "payments", filter: {} }],
  ["a broken filter", { businessUnitId: ids.businessUnit, semanticText: "payments", filter: { skills: 1 } }],
] as const) {
  scenario(`says a search link of ${name} cannot be used`, async ({ page, appLocale }) => {
    await open(page, appLocale);
    const requests = record(page);

    await page.goto(`/talent-pool#s=${encodeURIComponent(JSON.stringify(fragment))}`);

    await expect(page.getByTestId("talent-unreadable-link")).toHaveText(
      translate(appLocale, "talentPool.unreadableLink"),
    );
    expect(requests.filter((request) => request.url().includes("/talent-pool/search"))).toHaveLength(0);
  });
}

scenario("saves nothing when the candidate cannot be read again", async ({ page, appLocale }) => {
  await serveCandidate(page, { desired_pay: storedPay as Schema["DesiredPay"], contract_types: [] });
  await open(page, appLocale, `/candidates/${ids.candidate}`);
  await expect(page.getByTestId("job-preferences-pay")).toHaveValue("160000");
  const requests = record(page);
  await page.route(`**/candidates/${ids.candidate}`, (route) => route.abort());

  await page.getByTestId("job-preferences-pay").fill("170000");
  await page.getByTestId("job-preferences-save").click();

  await expect(page.getByTestId("job-preferences-status")).toHaveText(
    translate(appLocale, "talentPool.preferences.failed"),
  );
  expect(requests.filter((request) => request.method() === "PATCH")).toHaveLength(0);
});

const kmUnit = "32000000-0000-4000-8000-000000000101";
const strangerUnit = "32000000-0000-4000-8000-000000000102";

async function switchUnit(page: Page, unitId: string) {
  await page.getByTestId("business-unit-switcher-trigger").click();
  await page.getByTestId(`business-unit-option-${unitId}`).click();
}

scenario("runs a search only in the business unit it was accepted in", async ({ page, appLocale }, testInfo) => {
  const [first] = me.business_units;
  if (!first) {
    throw new Error("no fixture unit");
  }
  const twoUnits: Me = {
    ...me,
    business_units: [first, { ...first, id: kmUnit, name: "Sales", country_code: "BR", distance_unit: "km" }],
    permissions: {
      ...me.permissions,
      business_units: {
        ...me.permissions.business_units,
        [kmUnit]: me.permissions.business_units[ids.businessUnit] ?? [],
      },
    },
  };
  await open(page, appLocale);
  await page.route("**/v1/me", (route) => route.fulfill({ json: twoUnits }));
  await page.reload();
  await search(page, "senior payments engineers");
  await expect(page.getByTestId("talent-chip-location")).toContainText("30 mi");
  const link = page.url();
  const named = translate(appLocale, "talentPool.otherUnit.named").replace("{{name}}", "Engineering");
  const requests = record(page);
  const searches = () => requests.filter((request) => /\/talent-pool\/(natural-)?search$/.test(request.url()));
  const expectNotRun = async (text: string) => {
    await expect(page.getByTestId("talent-other-unit")).toHaveText(text);
    await expect(page.getByTestId("talent-results")).toHaveCount(0);
    await expect(page.getByTestId("talent-interpretation")).toHaveCount(0);
    expect(searches()).toHaveLength(0);
  };

  await switchUnit(page, kmUnit);
  await expectNotRun(named);
  await page.screenshot({ path: testInfo.outputPath("talent-pool-other-unit.png"), fullPage: true });

  await switchUnit(page, ids.businessUnit);
  await expect(page.getByTestId("talent-chip-location")).toContainText("30 mi");
  await expect(page.getByTestId(`talent-row-${ids.candidate}`)).toBeVisible();
  await expect(page.getByTestId("talent-other-unit")).toHaveCount(0);

  // The same link, opened while the other unit is active.
  await switchUnit(page, kmUnit);
  await page.goto("about:blank");
  requests.length = 0;
  await page.goto(link);
  await expectNotRun(named);

  // A hand-edited unit is never sent or named.
  await page.goto("about:blank");
  requests.length = 0;
  await page.goto(link.replace(ids.businessUnit, strangerUnit));
  await expectNotRun(translate(appLocale, "talentPool.otherUnit.unnamed"));
  expect(requests.filter((request) => request.url().includes(strangerUnit) && request.url().includes("/v1/"))).toEqual(
    [],
  );
});
