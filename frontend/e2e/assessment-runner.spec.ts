import type { Page, Route } from "@playwright/test";

import type { RunnerState } from "../src/lib/assessment-api";
import { expect, test } from "./support/app-test";
import { translate } from "./support/locale-bundles";

const root = "/v1/assessments/current";
const link = "/assessments/open#token=demo";
const now = "2026-01-01T00:00:00Z";
const deadline = "2026-01-01T00:02:00Z";
const items: NonNullable<RunnerState["items"]> = [
  {
    id: "one",
    type: "single_choice",
    prompt: "Choose one",
    options: [
      { id: "a", label: "First" },
      { id: "b", label: "Second" },
    ],
  },
  { id: "two", type: "free_text", prompt: "Explain your choice", options: [] },
];
function fixture(locale: string): RunnerState {
  return {
    organization_name: "Company",
    business_unit_name: "Unit",
    job_title: "Engineer",
    locale,
    status: "started",
    server_now: now,
    deadline_at: deadline,
    expires_at: deadline,
    started_at: now,
    assessment: {
      kind: "technical",
      title: "Assessment",
      instructions: "Read each question.",
      instrument: null,
      item_count: 2,
      time_limit_minutes: 2,
    },
    notice: { text: "Notice", version: 1, sha256: "hash" },
    items,
    answers: {},
  };
}
function reply(route: Route, json: unknown) {
  return route.fulfill({ json, headers: { "Cache-Control": "private, no-store" } });
}
function refusal(route: Route, status: number, seconds: number) {
  const type = status === 429 ? "rate-limited" : "service-unavailable";
  return route.fulfill({
    status,
    json: { type: `urn:talvoro:problem:${type}`, status, title: "Unavailable", detail: "Retry" },
    headers: {
      "Retry-After": String(seconds),
      "Cache-Control": "private, no-store",
      "Content-Type": "application/problem+json",
    },
  });
}
async function open(page: Page, locale: string, handler: (route: Route, path: string) => Promise<void>) {
  await page.addInitScript((value) => localStorage.setItem("veytor.locale", value), locale);
  await page.clock.install({ time: new Date(now) });
  await page.route("**/v1/assessments/current**", (route) => {
    const request = route.request();
    expect(request.headers().authorization).toBe("Assessment demo");
    expect(request.headers().cookie).toBeUndefined();
    return handler(route, new URL(request.url()).pathname.slice(root.length));
  });
  await page.goto(link);
  await expect(page.getByTestId("assessment-runner")).toBeVisible();
  await expect(page).toHaveURL(/\/assessments\/open$/);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
}

test("notice, autosave, reload and countdown submission", async ({ page, appLocale }) => {
  const state = fixture(appLocale);
  let started = false;
  const answers: NonNullable<RunnerState["answers"]> = {};
  const bodies: string[] = [];
  await open(page, appLocale, async (route, path) => {
    const request = route.request();
    if (path === "/start") {
      expect(request.postDataJSON()).toEqual({ notice_version: 1, notice_sha256: "hash" });
      started = true;
    }
    if (path.startsWith("/answers/")) {
      const answer = request.postDataJSON();
      answers[path.slice(9)] = answer;
      return reply(route, { saved_at: now, server_now: now, deadline_at: deadline, revision: answer.revision });
    }
    if (path === "/submit") {
      bodies.push(request.postData() ?? "");
      return reply(route, { ...state, status: "submitted", items: null, answers: null });
    }
    return reply(
      route,
      started
        ? { ...state, answers }
        : { ...state, status: "invited", started_at: null, deadline_at: null, items: null, answers: null },
    );
  });
  await page.getByTestId("assessment-start").click();
  await expect(page.getByTestId("assessment-time")).toHaveText("2:00");
  await page.getByTestId("assessment-option-0").click();
  await page.getByTestId("assessment-next").click();
  await page.getByTestId("assessment-text").fill("Reason");
  await expect.poll(() => Object.keys(answers).length).toBe(2);
  state.server_now = "2026-01-01T00:00:30Z";
  await page.clock.fastForward(30000);
  await page.reload();
  await expect(page.getByTestId("assessment-text")).toHaveValue("Reason");
  await expect(page.getByTestId("assessment-time")).toHaveText("1:30");
  await page.getByTestId("assessment-previous").click();
  await expect(page.getByTestId("assessment-option-0")).toBeChecked();
  // Each scheduled state read sees the same elapsed time as the browser.
  for (const [sample, display] of [
    ["00:00:50", "1:10"],
    ["00:01:10", "0:50"],
    ["00:01:30", "0:30"],
    ["00:01:50", "0:10"],
  ] as const) {
    state.server_now = `2026-01-01T${sample}Z`;
    const refreshed = page.waitForResponse((response) => response.url().endsWith(root));
    await page.clock.fastForward(20000);
    await refreshed;
    await expect(page.getByTestId("assessment-time")).toHaveText(display);
  }
  await expect(page.getByTestId("assessment-announcement")).not.toBeEmpty();
  await page.clock.fastForward(11000);
  await expect(page.getByTestId("assessment-submitted")).toBeVisible();
  expect(bodies.map((body) => JSON.parse(body))).toEqual([{ answers }]);
});

test("DISC accepts distinct choices by keyboard alone", async ({ page, appLocale }) => {
  const state = fixture(appLocale);
  state.assessment = { ...state.assessment, kind: "disc", item_count: 1, instrument: "talvoro-disc-v1" };
  state.items = [{ id: "b01", statements: ["b01s1", "b01s2", "b01s3", "b01s4"] }];
  await open(page, appLocale, async (route, path) => {
    if (path === "/answers/b01") {
      expect(route.request().postDataJSON()).toEqual({ most: "b01s1", least: "b01s2", revision: 1 });
      return reply(route, { saved_at: now, server_now: now, deadline_at: deadline, revision: 1 });
    }
    if (path === "/submit") return reply(route, { ...state, status: "submitted", items: null, answers: null });
    return reply(route, state);
  });
  await page.getByTestId("assessment-most-0").focus();
  await page.keyboard.press("Space");
  await expect(page.getByTestId("assessment-least-0")).toBeDisabled();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Space");
  await expect(page.getByTestId("assessment-least-1")).toBeChecked();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await page.getByTestId("assessment-confirm").press("Enter");
  await expect(page.getByTestId("assessment-submitted")).toBeVisible();
});

for (const code of [429, 503]) {
  test(`a ${code} recheck cannot renew display after 30 seconds`, async ({ page, appLocale }) => {
    let reads = 0;
    await open(page, appLocale, async (route) => {
      reads++;
      if (reads === 1) return reply(route, fixture(appLocale));
      if (reads === 2) return refusal(route, code, 15);
      return route.fulfill({ status: 401, json: { type: "urn:talvoro:problem:invalid-token" } });
    });
    await expect(page.getByTestId("assessment-question")).toBeVisible();
    await page.clock.fastForward(20000);
    await expect.poll(() => reads).toBe(2);
    await expect(page.getByTestId("assessment-submit")).toBeDisabled();
    await page.clock.fastForward(10000);
    await expect(page.getByTestId("assessment-question")).toHaveCount(0);
    expect(reads).toBe(2);
    await page.clock.fastForward(5000);
    await expect(page.getByTestId("assessment-invalid")).toBeVisible();
    expect(await page.evaluate(() => sessionStorage.getItem("veytor.assessment.token"))).toBeNull();
  });
  test(`a ${code} submit requires fresh status before identical replay`, async ({ page, appLocale }) => {
    const state = fixture(appLocale);
    let checks = 0;
    const bodies: string[] = [];
    await open(page, appLocale, async (route, path) => {
      if (path === "/answers/one") return refusal(route, code, 15);
      if (path === "/submit") {
        bodies.push(route.request().postData() ?? "");
        if (bodies.length === 1) return refusal(route, code, 5);
        return reply(route, { ...state, status: "submitted", items: null, answers: null });
      }
      if (path === "/submit-status") {
        checks++;
        if (checks === 1) return refusal(route, code, 2);
        return reply(route, { status: "started", server_now: now, deadline_at: deadline });
      }
      return reply(route, state);
    });
    await page.getByTestId("assessment-option-0").click();
    await page.getByTestId("assessment-jump").click();
    await page.getByTestId("assessment-jump-1").click();
    await page.getByTestId("assessment-submit").click();
    await expect(page.getByTestId("assessment-unanswered")).toContainText("2");
    await page.getByTestId("assessment-confirm").click();
    await expect(page.getByTestId("assessment-pending")).toBeVisible();
    await expect(page.getByTestId("assessment-question")).toHaveCount(0);
    await expect.poll(() => bodies.length).toBe(1);
    const statusResponse = page.waitForResponse((response) => response.url().endsWith("/submit-status"));
    await page.clock.fastForward(5000);
    await statusResponse;
    await expect.poll(() => checks).toBe(1);
    await page.clock.fastForward(2000);
    await expect(page.getByTestId("assessment-submitted")).toBeVisible();
    const expected = '{"answers":{"one":{"option_id":"a","revision":1}}}';
    expect(bodies).toEqual([expected, expected]);
  });
}

for (const failure of ["getter", "setItem"]) {
  test(`scrubs the link before a storage ${failure} failure`, async ({ page, appLocale }) => {
    await page.addInitScript(
      ({ failure, locale }) => {
        localStorage.setItem("veytor.locale", locale);
        if (failure === "getter") {
          Object.defineProperty(window, "sessionStorage", {
            get() {
              throw new DOMException("Blocked");
            },
          });
        } else {
          const store = Storage.prototype.setItem;
          Storage.prototype.setItem = function (key, value) {
            if (key === "veytor.assessment.token") throw new DOMException("Blocked");
            store.call(this, key, value);
          };
        }
      },
      { failure, locale: appLocale },
    );
    const requests: string[] = [];
    await page.route("**/v1/assessments/current**", (route) => {
      requests.push(route.request().url());
      return route.abort();
    });
    await page.goto(link);
    await expect(page.getByTestId("assessment-storage")).toHaveText(translate(appLocale, "assessments.runner.storage"));
    await expect(page).toHaveURL(/\/assessments\/open$/);
    expect(await page.evaluate(() => JSON.stringify(history.state))).not.toContain("demo");
    await page.goto("about:blank");
    await page.goBack();
    await expect(page).toHaveURL(/\/assessments\/open$/);
    await expect(page.getByTestId("assessment-runner")).toBeVisible();
    expect(requests).toEqual([]);
  });
}

test("replacing a link removes the old answers before validating the new credential", async ({ page, appLocale }) => {
  const state = { ...fixture(appLocale), answers: { two: { text: "Private", revision: 1 } } };
  await open(page, appLocale, (route) => reply(route, state));
  await page.getByTestId("assessment-next").click();
  await expect(page.getByTestId("assessment-text")).toHaveValue("Private");
  await page.route("**/v1/assessments/current", async (route) => {
    expect(route.request().headers().authorization).toBe("Assessment replaced");
    await expect(page.getByTestId("assessment-text")).toHaveCount(0);
    await expect(page.getByTestId("assessment-question")).toHaveCount(0);
    await route.fulfill({ status: 401 });
  });
  await page.evaluate(() => {
    location.hash = "token=replaced";
  });
  await expect(page.getByTestId("assessment-invalid")).toBeVisible();
  await expect(page).toHaveURL(/\/assessments\/open$/);
  expect(await page.evaluate(() => sessionStorage.getItem("veytor.assessment.token"))).toBeNull();
});

test("a corrected notice requires a new start and multiple answers keep their revisions", async ({
  page,
  appLocale,
}) => {
  const state = fixture(appLocale);
  state.items = [
    {
      id: "one",
      type: "multiple_choice",
      prompt: "Choose",
      options: [
        { id: "a", label: "First" },
        { id: "b", label: "Second" },
      ],
    },
    { id: "two", type: "free_text", prompt: "Explain", options: [] },
  ];
  const starts: unknown[] = [];
  const saves: unknown[] = [];
  await open(page, appLocale, async (route, path) => {
    if (path === "/start") {
      starts.push(route.request().postDataJSON());
      if (starts.length === 1)
        return route.fulfill({
          status: 409,
          json: {
            status: 409,
            type: "urn:talvoro:problem:notice-changed",
            title: "Updated",
            detail: "Changed",
            notice: { version: 2, sha256: "updated", text: "Updated" },
          },
        });
      return reply(route, state);
    }
    if (path === "/answers/one") {
      saves.push(route.request().postDataJSON());
      return reply(route, { saved_at: now, server_now: now, deadline_at: deadline, revision: saves.length });
    }
    return reply(route, {
      ...state,
      status: "invited",
      items: null,
      answers: null,
      deadline_at: null,
      started_at: null,
    });
  });
  await page.getByTestId("assessment-start").click();
  await expect(page.getByTestId("assessment-notice")).toHaveText("Updated");
  await page.getByTestId("assessment-start").click();
  await page.getByTestId("assessment-option-0").click();
  await expect(page.getByTestId("assessment-save")).toHaveText(translate(appLocale, "assessments.runner.saved"));
  await page.getByTestId("assessment-option-1").click();
  await expect.poll(() => saves.length).toBe(2);
  expect(starts).toEqual([
    { notice_version: 1, notice_sha256: "hash" },
    { notice_version: 2, notice_sha256: "updated" },
  ]);
  expect(saves).toEqual([
    { option_ids: ["a"], revision: 1 },
    { option_ids: ["a", "b"], revision: 2 },
  ]);
});

test("announces both countdown thresholds", async ({ page, appLocale }) => {
  const state = fixture(appLocale);
  state.assessment.time_limit_minutes = 6;
  state.deadline_at = "2026-01-01T00:06:00Z";
  state.expires_at = state.deadline_at;
  await open(page, appLocale, (route) => reply(route, state));
  await expect(page.getByTestId("assessment-time")).toHaveText("6:00");
  for (let elapsed = 20; elapsed <= 300; elapsed += 20) {
    state.server_now = new Date(Date.parse(now) + elapsed * 1000).toISOString();
    const refreshed = page.waitForResponse((response) => response.url().endsWith(root));
    await page.clock.fastForward(20000);
    await refreshed;
    const seconds = 360 - elapsed;
    await expect(page.getByTestId("assessment-time")).toHaveText(
      `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`,
    );
    if (seconds === 300 || seconds === 60) {
      const key = seconds === 300 ? "assessments.runner.remaining_other" : "assessments.runner.remaining_one";
      await expect(page.getByTestId("assessment-announcement")).toHaveText(
        translate(appLocale, key, { count: String(seconds / 60) }),
      );
    }
  }
});

function gate() {
  let release!: () => void;
  const wait = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { release, wait };
}

// Headless Chromium keeps both pages visible after bringToFront(). Drive the
// browser visibility signal directly while exercising the real runner and requests.
function setTabHidden(page: Page, hidden: boolean) {
  return page.evaluate((value) => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => value });
    document.dispatchEvent(new Event("visibilitychange"));
  }, hidden);
}

for (const mode of ["tab", "history"]) {
  test(`hides saved answers on ${mode} restoration until the credential is rechecked`, async ({ page, appLocale }) => {
    const state = { ...fixture(appLocale), answers: { one: { revision: 1, option_id: "a" } } };
    const validation = gate();
    let reads = 0;
    await open(page, appLocale, async (route, path) => {
      expect(path).toBe("");
      if (++reads === 1) return reply(route, state);
      await validation.wait;
      return route.fulfill({ status: 401 });
    });
    await expect(page.getByTestId("assessment-option-0")).toBeChecked();
    if (mode === "tab") {
      await setTabHidden(page, true);
      expect(await page.evaluate(() => document.hidden)).toBe(true);
      await expect(page.getByTestId("assessment-question")).toHaveCount(0);
      await setTabHidden(page, false);
    } else {
      await page.goto("about:blank");
      await page.goBack();
    }
    await expect.poll(() => reads).toBe(2);
    await expect(page.getByTestId("assessment-question")).toHaveCount(0);
    await expect(page.getByTestId("assessment-submit")).toHaveCount(0);
    validation.release();
    await expect(page.getByTestId("assessment-invalid")).toBeVisible();
    expect(await page.evaluate(() => sessionStorage.getItem("veytor.assessment.token"))).toBeNull();
  });
}

test("an earlier tab interval cannot restore answers after a fresh 401", async ({ page, appLocale }) => {
  const state = fixture(appLocale);
  const late = gate();
  let reads = 0;
  // Deliver the earlier response even if the browser would normally cancel the request.
  await page.addInitScript(() => {
    const request = window.fetch;
    window.fetch = (url, init) =>
      request(url, String(url).endsWith("/assessments/current") ? { ...init, signal: null } : init);
  });
  await open(page, appLocale, async (route, path) => {
    expect(path).toBe("");
    if (++reads === 3) return route.fulfill({ status: 401 });
    if (reads === 2) await late.wait;
    return reply(route, state);
  });
  await expect(page.getByTestId("assessment-question")).toBeVisible();
  await page.clock.fastForward(20000);
  await expect.poll(() => reads).toBe(2);
  await setTabHidden(page, true);
  await expect(page.getByTestId("assessment-question")).toHaveCount(0);
  await setTabHidden(page, false);
  await expect(page.getByTestId("assessment-invalid")).toBeVisible();
  const delivered = page.waitForResponse((response) => response.url().endsWith(root) && response.ok());
  late.release();
  await delivered;
  await page.clock.fastForward(30000);
  await expect(page.getByTestId("assessment-invalid")).toBeVisible();
  await expect(page.getByTestId("assessment-question")).toHaveCount(0);
  expect(await page.evaluate(() => sessionStorage.getItem("veytor.assessment.token"))).toBeNull();
  expect(reads).toBe(3);
});

for (const outcome of ["submitted", "invalid", "timed_out"]) {
  test(`recovers ${outcome} without a second write after Retry-After`, async ({ page, appLocale }) => {
    const bodies: string[] = [];
    const state = fixture(appLocale);
    let checks = 0;
    await open(page, appLocale, async (route, path) => {
      if (path === "/answers/one") return refusal(route, 503, 60);
      if (path === "/submit") {
        bodies.push(route.request().postData() ?? "");
        return refusal(route, 503, outcome === "timed_out" ? 31 : 5);
      }
      if (path === "/submit-status") {
        checks++;
        if (outcome === "invalid") return route.fulfill({ status: 401 });
        return reply(route, {
          status: outcome === "timed_out" && checks === 1 ? "started" : outcome,
          deadline_at: deadline,
          server_now: now,
        });
      }
      return reply(route, state);
    });
    await page.getByTestId("assessment-option-0").click();
    await page.getByTestId("assessment-jump").click();
    await page.getByTestId("assessment-jump-1").click();
    await page.getByTestId("assessment-submit").click();
    const refusalReceived = page.waitForResponse((response) => response.url().endsWith("/submit"));
    await page.getByTestId("assessment-confirm").click();
    await refusalReceived;
    await expect(page.getByTestId("assessment-pending")).toBeVisible();
    const firstStatus = page.waitForResponse((response) => response.url().endsWith("/submit-status"));
    await page.clock.fastForward(outcome === "timed_out" ? 31000 : 5000);
    await firstStatus;
    if (outcome === "timed_out") {
      await expect.poll(() => checks).toBe(1);
      await expect(page.getByTestId("assessment-pending")).toBeVisible();
      await page.clock.fastForward(1000);
    }
    await expect(page.getByTestId(`assessment-${outcome}`)).toBeVisible();
    expect(bodies).toEqual(['{"answers":{"one":{"option_id":"a","revision":1}}}']);
  });
}

const submitOnly = '{"answers":{"one":{"option_id":"a","revision":1}}}';

async function prepareSubmit(page: Page) {
  await page.getByTestId("assessment-option-0").click();
  await page.getByTestId("assessment-next").click();
  await page.getByTestId("assessment-submit").click();
  await expect(page.getByTestId("assessment-confirm")).toBeVisible();
}

async function expectHidden(page: Page) {
  await expect(page.getByTestId("assessment-pending")).toBeVisible();
  await expect(page.getByTestId("assessment-question")).toHaveCount(0);
  await expect(page.getByTestId("assessment-option-0")).toHaveCount(0);
  await expect(page.getByTestId("assessment-submit")).toHaveCount(0);
  await expect(page.getByTestId("assessment-confirm")).toHaveCount(0);
}

for (const outcome of ["before commit", "after commit", "revoked"]) {
  test(`recovers a lost submit response ${outcome} with stale started state`, async ({ page, appLocale }) => {
    const state = fixture(appLocale);
    const bodies: string[] = [];
    const commits: string[] = [];
    const stale = gate();
    const firstStatus = gate();
    let reads = 0;
    let checks = 0;
    let saves = 0;
    await page.addInitScript(() => {
      const request = window.fetch;
      window.fetch = (url, init) =>
        request(url, String(url).endsWith("/assessments/current") ? { ...init, signal: null } : init);
    });
    await open(page, appLocale, async (route, path) => {
      if (!path) {
        if (++reads > 1) await stale.wait;
        return reply(route, state);
      }
      if (path === "/answers/one") {
        saves++;
        return refusal(route, 503, 60);
      }
      if (path === "/submit") {
        const body = route.request().postData() ?? "";
        bodies.push(body);
        if (outcome !== "before commit" || bodies.length > 1) commits.push(body);
        if (bodies.length === 1) return route.abort("connectionreset");
        return reply(route, { ...state, status: "submitted", answers: null, items: null });
      }
      expect(path).toBe("/submit-status");
      if (++checks === 1) await firstStatus.wait;
      if (outcome === "revoked") return route.fulfill({ status: 401 });
      return reply(route, { status: commits.length ? "submitted" : "started", deadline_at: deadline, server_now: now });
    });
    await prepareSubmit(page);
    await page.evaluate(async (started) => {
      const cache = await caches.open("stale-assessment");
      await cache.put("/v1/assessments/current", Response.json(started));
      await cache.put(
        "/v1/assessments/current/submit-status",
        Response.json({
          status: "started",
          deadline_at: started.deadline_at,
          server_now: started.server_now,
        }),
      );
    }, state);
    await page.clock.fastForward(20000);
    await expect.poll(() => reads).toBe(2);
    await page.getByTestId("assessment-confirm").click();
    try {
      await expect.poll(() => checks).toBe(1);
      await expectHidden(page);
    } finally {
      firstStatus.release();
    }
    const terminal = outcome === "revoked" ? "invalid" : "submitted";
    await expect(page.getByTestId(`assessment-${terminal}`)).toBeVisible();
    const delivered = page.waitForResponse((response) => response.url().endsWith(root));
    stale.release();
    await delivered;
    await page.clock.fastForward(30000);
    await expect(page.getByTestId(`assessment-${terminal}`)).toBeVisible();
    await expect(page.getByTestId("assessment-question")).toHaveCount(0);
    expect(checks).toBe(1);
    expect(saves).toBe(1);
    expect(commits).toEqual([submitOnly]);
    expect(bodies).toEqual(outcome === "before commit" ? [submitOnly, submitOnly] : [submitOnly]);
    if (outcome === "revoked") {
      expect(await page.evaluate(() => sessionStorage.getItem("veytor.assessment.token"))).toBeNull();
    }
  });
}

for (const stage of ["receipt", "dispatch"]) {
  for (const bound of ["age", "cutoff"]) {
    test(`expired display blocks replay at the ${bound} limit on ${stage}`, async ({ page, appLocale }) => {
      const state = fixture(appLocale);
      const held = gate();
      const recheck = gate();
      const bodies: string[] = [];
      let checks = 0;
      let saves = 0;
      let reads = 0;
      // Allow an expired request to deliver its late response even after the runner aborts it.
      await page.addInitScript(() => {
        const fetchRequest = window.fetch;
        window.fetch = (url, init) =>
          fetchRequest(url, String(url).endsWith("/submit-status") ? { ...init, signal: null } : init);
      });
      await open(page, appLocale, async (route, path) => {
        if (!path) {
          if (++reads > 1) await recheck.wait;
          return reply(route, state);
        }
        if (path === "/answers/one") {
          saves++;
          return refusal(route, 503, 60);
        }
        if (path === "/submit") {
          bodies.push(route.request().postData() ?? "");
          return refusal(route, 503, 10);
        }
        expect(path).toBe("/submit-status");
        if (++checks > 1) return reply(route, { status: "timed_out", deadline_at: deadline, server_now: now });
        await held.wait;
        return reply(route, {
          status: "started",
          deadline_at: deadline,
          server_now: bound === "age" ? now : "2026-01-01T00:02:27Z",
        });
      });
      await prepareSubmit(page);
      await page.clock.pauseAt(new Date((await page.evaluate(() => Date.now())) + 500));
      await page.clock.fastForward(24000);
      await expect.poll(() => reads).toBe(2);
      // Synchronize with the runner's timers before advancing the paused clock.
      await page.evaluate(() => {
        const schedule = window.setTimeout;
        let submitTimers = 0;
        const observe: Window["setTimeout"] = (callback, delay, ...args) => {
          // The submit timeout is armed first, then the retry after the refusal.
          if ((delay === 10000 && ++submitTimers === 2) || delay === 0 || delay === 1000) {
            document.documentElement.setAttribute(`data-timer-${delay}`, "armed");
          }
          return schedule(callback, delay, ...args);
        };
        Object.defineProperty(window, "setTimeout", { value: observe, configurable: true });
      });
      await page.getByTestId("assessment-confirm").press("Enter");
      await expectHidden(page);
      await expect.poll(() => bodies).toEqual([submitOnly]);
      await expect(page.locator("html")).toHaveAttribute("data-timer-10000", "armed");
      await page.clock.fastForward(6000);
      await expectHidden(page);
      expect(checks).toBe(0);
      await page.clock.fastForward(4000);
      await expect.poll(() => checks).toBe(1);
      await page.evaluate(() => {
        document.documentElement.removeAttribute("data-timer-0");
        document.documentElement.removeAttribute("data-timer-1000");
      });
      const limit = bound === "age" ? 5000 : 3000;
      if (stage === "receipt") await page.clock.fastForward(limit);
      const received = page.waitForResponse((response) => response.url().endsWith("/submit-status"));
      held.release();
      await received;
      if (stage === "dispatch") {
        await expect(page.locator("html")).toHaveAttribute("data-timer-0", "armed");
        await page.clock.fastForward(limit);
      }
      await expect(page.locator("html")).toHaveAttribute("data-timer-1000", "armed");
      await expectHidden(page);
      expect(bodies).toEqual([submitOnly]);
      expect(saves).toBe(1);
      await page.clock.fastForward(1000);
      await expect(page.getByTestId("assessment-timed_out")).toBeVisible();
      recheck.release();
      expect(checks).toBe(2);
      expect(bodies).toEqual([submitOnly]);
      expect(saves).toBe(1);
    });
  }
}
