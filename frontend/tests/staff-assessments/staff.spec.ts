import { expect, type Page, test } from "@playwright/test";
import tailwindcss from "@tailwindcss/vite";
import { createServer, type ViteDevServer } from "vite";

import enUS from "@/locales/en-US.json" with { type: "json" };
import ptBR from "@/locales/pt-BR.json" with { type: "json" };

import type { components } from "../../../openapi/assessment-contract.gen";

function ptOrEnDisc() {
  return (test.info().project.use.locale === "pt-BR" ? ptBR : enUS).assessments.disc.v1;
}

function labels() {
  return (test.info().project.use.locale === "pt-BR" ? ptBR : enUS).assessments.staff;
}

type Submission = components["schemas"]["AssessmentSubmission"];
const submission: Submission = {
  id: "one",
  application_id: "application",
  candidate: { id: "person", full_name: "Ari" },
  template: { id: "test", title: "Technical", kind: "technical" },
  status: "invited",
  invited_by: {},
  invited_at: "2026-01-01T00:00:00Z",
  expires_at: "2026-01-08T00:00:00Z",
  invited_stage_id: "current",
  invitation_email: "sent",
  link_version: 1,
  time_limit_minutes: 20,
  started_at: null,
  deadline_at: null,
  finalized_at: null,
  cancel_reason: null,
  advance_to_stage_id: null,
  passing_score: null,
  score: null,
  passed: null,
  knockout_flagged: null,
  progression: null,
  results_erased: false,
  results_voided: false,
  disc: null,
  disc_incomplete: false,
  ideal_disc: null,
  disc_distance: null,
};

let server: ViteDevServer;
test.beforeAll(async () => {
  server = await createServer({
    configFile: false,
    optimizeDeps: { entries: ["tests/staff-assessments/fixture.tsx"] },
    plugins: [tailwindcss()],
    resolve: { tsconfigPaths: true },
    server: { host: "127.0.0.1", port: Number(process.env.WEB_PORT), strictPort: true },
  });
  await server.listen();
});
test.afterAll(async () => {
  await server.close();
});

async function open(page: Page, read = false) {
  const locale = test.info().project.use.locale;
  await page.route("**/fixture.html*", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: '<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><body><script type="module" src="/tests/staff-assessments/fixture.tsx"></script>',
    }),
  );
  await page.goto(`http://127.0.0.1:${process.env.WEB_PORT}/fixture.html?locale=${locale}${read ? "&read" : ""}`);
}

test("the seven delivery values are translated, with actions only for managers", async ({ page }) => {
  const states = ["pending", "sending", "sent", "shared", "no_email", "recipient_changed", "failed"] as const;
  const items = states.map((invitation_email) => ({ ...submission, id: invitation_email, invitation_email }));
  await page.route("**/list", (route) => route.fulfill({ json: { items } }));
  await open(page, true);
  for (const state of states) {
    await expect(page.getByTestId(`delivery-${state}`)).toHaveText(labels().delivery[state]);
  }
  await expect(page.getByTestId("assessment-send")).toHaveCount(0);
  await expect(page.getByTestId("share-sent")).toHaveCount(0);
  await open(page);
  for (const state of states) {
    await expect(page.getByTestId(`share-${state}`)).toBeVisible();
    await expect(page.getByTestId(`resend-${state}`)).toBeVisible();
    await expect(page.getByTestId(`cancel-${state}`)).toBeVisible();
  }
});

function deferred<T>() {
  let resolve: (value: T) => void = () => {
    throw new Error("Missing resolver");
  };
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

// A deferred response lets the browser clock advance independently of the network.
async function controlReads(page: Page) {
  await page.clock.install();
  await page.clock.pauseAt(new Date(Date.now() + 60_000));
  const reads: ReturnType<typeof deferred<string>>[] = [];
  function resolve(index: number, state: string) {
    const read = reads[index];
    if (!read) throw new Error("Expected a pending read");
    read.resolve(state);
  }
  await page.route("**/list", async (route) => {
    const response = deferred<string>();
    reads.push(response);
    const invitation_email = await response.promise;
    await route.fulfill({ json: { items: [{ ...submission, invitation_email }] } });
  });
  await open(page);
  await expect.poll(() => reads.length).toBe(1);
  return { reads, resolve };
}

test("a pending initial read is superseded at 20 seconds", async ({ page }) => {
  const { reads, resolve } = await controlReads(page);
  await page.clock.fastForward(19_999);
  expect(reads).toHaveLength(1);
  await page.clock.fastForward(1);
  await expect.poll(() => reads.length).toBe(2);
  await page.clock.fastForward(5_000);
  const late = page.waitForResponse("**/list");
  resolve(0, "sent");
  await (await late).finished();
  await page.clock.runFor(1);
  await expect(page.getByTestId("assessments-loading")).toBeVisible();
  await expect(page.getByTestId("delivery-one")).toHaveCount(0);
  resolve(1, "shared");
  await expect(page.getByTestId("delivery-one")).toHaveText(labels().delivery.shared);
});

test("delivery expires from dispatch and an older read cannot restore it", async ({ page }) => {
  const { reads, resolve } = await controlReads(page);
  const label = page.getByTestId("delivery-one");
  const unavailable = labels().unavailable;
  resolve(0, "sent");
  await expect(label).toHaveText(labels().delivery.sent);
  await page.clock.fastForward(19_999);
  expect(reads).toHaveLength(1);
  await page.clock.fastForward(1);
  await expect.poll(() => reads.length).toBe(2);
  await expect(label).toHaveText(labels().delivery.sent);
  await page.clock.fastForward(9_999);
  await expect(label).toHaveText(labels().delivery.sent);
  await page.clock.fastForward(1);
  await expect(label).toHaveText(unavailable);
  await page.clock.fastForward(1_000);
  resolve(1, "sending");
  await expect(label).toHaveText(labels().delivery.sending);
  await page.clock.fastForward(9_000);
  await expect.poll(() => reads.length).toBe(3);
  await page.clock.fastForward(10_000);
  await expect(label).toHaveText(unavailable);
  await page.clock.fastForward(10_000);
  await expect.poll(() => reads.length).toBe(4);
  resolve(2, "sent");
  await expect(label).toHaveText(unavailable);
  resolve(3, "shared");
  await expect(label).toHaveText(labels().delivery.shared);
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expect(label).toHaveText(unavailable);
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: false });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expect.poll(() => reads.length).toBe(5);
  await expect(label).toHaveText(unavailable);
  await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })));
  await expect.poll(() => reads.length).toBe(6);
  resolve(5, "failed");
  await expect(label).toHaveText(labels().delivery.failed);
  resolve(4, "sent");
  await expect(label).toHaveText(labels().delivery.failed);

  // The response can run before the timer callback when the event loop is busy.
  await page.clock.fastForward(20_000);
  await expect.poll(() => reads.length).toBe(7);
  await page.evaluate(() => {
    const now = performance.now();
    Object.defineProperty(performance, "now", { value: () => now + 30_000 });
  });
  resolve(6, "sent");
  await expect.poll(() => reads.length).toBe(8);
  await expect(label).toHaveText(unavailable);
  resolve(7, "shared");
  await expect(label).toHaveText(labels().delivery.shared);
});

test("share requires confirmation and a link belongs only to its own dialog", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const url = "https://example.test/assessment#fixture";
  const delayed = deferred<void>();
  let calls = 0;
  await page.route("**/list", (route) => route.fulfill({ json: { items: [submission] } }));
  await page.route("**/share/one", async (route) => {
    const call = ++calls;
    if (call === 2) await delayed.promise;
    await route.fulfill({ json: { url: call === 1 ? url : "https://example.test/assessment#second" } });
  });
  await open(page);
  const share = page.getByTestId("share-one");
  await share.click();
  await expect(page.getByRole("dialog")).toContainText(labels().confirm.share);
  expect(calls).toBe(0);
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByTestId("assessment-url")).toHaveText(url);
  await page.getByTestId("assessment-copy").click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(url);
  await page.getByTestId("assessment-close").click();
  await expect(page.getByText(url)).toHaveCount(0);
  await share.click();
  await page.getByTestId("assessment-confirm").click();
  await expect.poll(() => calls).toBe(2);
  await page.keyboard.press("Escape");
  await share.click();
  delayed.resolve();
  await expect(page.getByTestId("assessment-confirm")).toBeVisible();
  await expect(page.getByText(url)).toHaveCount(0);
  expect(page.url()).not.toContain(url);
  expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]))).not.toContain(url);
});

test("send uses only forward active stages and clears progression for DISC", async ({ page }) => {
  await page.route("**/list", (route) => route.fulfill({ json: { items: [submission] } }));
  const sent: components["schemas"]["SendAssessment"][] = [];
  await page.route("**/send", (route) => {
    sent.push(route.request().postDataJSON());
    return route.fulfill({ json: submission });
  });
  await open(page);
  await page.getByTestId("assessment-send").click();
  const choose = async (id: string, optionId: string) => {
    await page.getByTestId(id).click();
    await page.getByTestId(`${id}-${optionId}`).click();
  };
  await choose("assessment-template", "test");
  await page.getByTestId("assessment-time").fill("15");
  await page.getByTestId("assessment-passing").fill("0");
  await page.getByTestId("assessment-target").click();
  await expect(page.getByRole("option")).toHaveText(["Next"]);
  await page.getByRole("option").click();
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(sent).toEqual([
    { template_id: "test", time_limit_minutes: 35, passing_score: 0, advance_to_stage_id: "next", expires_in_days: 7 },
  ]);
  await page.getByTestId("assessment-send").click();
  await choose("assessment-template", "test");
  await page.getByTestId("assessment-passing").fill("75");
  await choose("assessment-target", "next");
  await choose("assessment-template", "disc");
  await expect(page.getByTestId("assessment-passing")).toHaveCount(0);
  await expect(page.getByTestId("assessment-target")).toHaveCount(0);
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(sent[1]).toEqual({ template_id: "disc", expires_in_days: 7 });
});

test("held and duplicate conflicts give translated next steps", async ({ page }) => {
  const winner = deferred<void>();
  let refreshPending = false;
  let duplicate = false;
  await page.route("**/list", async (route) => {
    if (!duplicate) return route.fulfill({ json: { items: [] } });
    refreshPending = true;
    await winner.promise;
    return route.fulfill({ json: { items: [submission] } });
  });
  let held = true;
  await page.route("**/send", (route) => {
    const conflict: components["schemas"]["SendConflict"] = {
      status: 409,
      detail: "",
      title: "",
      type: `urn:talvoro:problem:${held ? "application-held" : "assessment-already-sent"}`,
      submission_id: held ? undefined : "one",
    };
    duplicate = !held;
    held = false;
    return route.fulfill({ status: 409, json: conflict });
  });
  await open(page);
  await page.getByTestId("assessment-send").click();
  await page.getByTestId("assessment-template").click();
  await page.getByRole("option", { name: "DISC" }).click();
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("alert")).toContainText(labels().error.held);
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("alert")).toContainText(labels().error.duplicate);
  await expect.poll(() => refreshPending).toBe(true);
  await page.getByTestId("assessment-existing").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.getByTestId("assessment-one")).toHaveCount(0);
  winner.resolve();
  await expect(page.getByTestId("assessment-one")).toBeFocused();
});

test("a late resend cannot close a newer shared link", async ({ page }) => {
  const resend = deferred<void>();
  const url = "https://example.test/assessment#replacement";
  let pending = false;
  let reads = 0;
  await page.route("**/list", (route) => {
    reads++;
    return route.fulfill({ json: { items: [submission] } });
  });
  await page.route("**/resend/one", async (route) => {
    pending = true;
    await resend.promise;
    return route.fulfill({ json: { ...submission, link_version: 2 } });
  });
  await page.route("**/share/one", (route) => route.fulfill({ json: { url } }));
  await open(page);
  await page.getByTestId("resend-one").click();
  await page.getByTestId("assessment-confirm").click();
  await expect.poll(() => pending).toBe(true);
  await page.keyboard.press("Escape");
  await page.getByTestId("share-one").click();
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByTestId("assessment-url")).toHaveText(url);
  await expect.poll(() => reads).toBe(2);
  resend.resolve();
  await expect.poll(() => reads).toBe(3);
  await expect(page.getByTestId("assessment-url")).toHaveText(url);
});

test("resend, cancel and void require separate confirmations", async ({ page }) => {
  const items = [
    submission,
    { ...submission, id: "started", status: "started" },
    { ...submission, id: "final", status: "timed_out" },
  ];
  await page.route("**/list", (route) => route.fulfill({ json: { items } }));
  const writes: { path: string; body: unknown }[] = [];
  await page.route(/\/(resend|cancel|void)\//, (route) => {
    const request = route.request();
    writes.push({ path: new URL(request.url()).pathname, body: request.postDataJSON() });
    return route.fulfill({ json: submission });
  });
  await open(page);
  await expect(page.getByTestId("share-final")).toHaveCount(0);
  await expect(page.getByTestId("void-one")).toHaveCount(0);
  await page.getByTestId("resend-one").click();
  await page.getByTestId("assessment-expiry").fill("10");
  expect(writes).toHaveLength(0);
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.getByTestId("resend-started").click();
  await expect(page.getByTestId("assessment-expiry")).toHaveCount(0);
  await page.getByTestId("assessment-back").click();
  await page.getByTestId("cancel-started").click();
  expect(writes).toHaveLength(1);
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.getByTestId("void-final").click();
  await expect(page.getByTestId("assessment-confirm")).toBeDisabled();
  await page.getByTestId("assessment-reason").click();
  await page.getByTestId("assessment-reason-wrong_recipient").click();
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(writes).toEqual([
    { path: "/resend/one", body: { expires_in_days: 10 } },
    { path: "/cancel/started", body: null },
    { path: "/void/final", body: { reason: "wrong_recipient" } },
  ]);
});

test("results use the server decision, withhold erased or voided data and show answers", async ({ page }) => {
  const result: Submission = {
    ...submission,
    status: "submitted",
    score: { earned_points: 2, total_points: 3, percent_hundredths: 6666 },
    passed: true,
    knockout_flagged: true,
    progression: { outcome: "knockout", transition_id: null },
  };
  const disc = { ...result, id: "disc", template: { ...submission.template, kind: "disc", title: "DISC" } };
  const items = [
    result,
    disc,
    { ...result, id: "voided", results_voided: true },
    { ...result, id: "erased", results_erased: true },
  ];
  const detail: components["schemas"]["AssessmentDetail"] = {
    ...result,
    questions: [
      {
        id: "q1",
        type: "multiple_choice",
        prompt: "Pick two",
        points: 2,
        earned: false,
        options: [
          { id: "a", label: "Alpha", correct: true },
          { id: "b", label: "Beta", correct: false },
        ],
        knockout: { disqualifying_option_ids: ["b"] },
        answer: { option_ids: ["b"], revision: 1 },
      },
      {
        id: "q2",
        type: "free_text",
        prompt: "Explain",
        points: 0,
        earned: null,
        options: [],
        knockout: null,
        answer: { text: "First line\nSecond line", revision: 2 },
      },
    ],
  };
  const discDetail: components["schemas"]["AssessmentDetail"] = {
    ...disc,
    questions: [
      {
        id: "b01",
        statements: [
          { id: "b01s1", dimension: "S" },
          { id: "b01s3", dimension: "D" },
        ],
        answer: { most: "b01s1", least: "b01s3", revision: 1 },
      },
    ],
  };
  await page.route("**/list", (route) => route.fulfill({ json: { items } }));
  await page.route("**/detail/*", (route) =>
    route.fulfill({ json: route.request().url().endsWith("disc") ? discDetail : detail }),
  );
  await open(page);
  const score = page.getByTestId("result-one");
  await expect(score).toContainText(/66[.,]66%/);
  await expect(score).toContainText(labels().passed);
  await expect(score).toContainText(labels().knockout);
  await expect(score).toContainText(labels().progression.knockout);
  for (const id of ["voided", "erased"]) {
    await expect(page.getByTestId(`result-${id}`)).toHaveCount(0);
    await expect(page.getByTestId(`detail-${id}`)).toHaveCount(0);
    await expect(page.getByTestId(`void-${id}`)).toHaveCount(0);
  }
  await page.getByTestId("detail-one").click();
  const answers = page.getByTestId("answers-one");
  await expect(answers).toContainText(`Alpha${labels().correct}`);
  await expect(answers).toContainText(`Beta${labels().selected}`);
  await expect(answers).toContainText(labels().points.replace("{{earned}}", "0").replace("{{total}}", "2"));
  await expect(answers).toContainText("Second line");
  await page.getByTestId("detail-disc").click();
  await expect(page.getByTestId("answers-disc")).toContainText(`${labels().most} · ${ptOrEnDisc().b01s1} (S)`);
  await expect(page.getByTestId("answers-disc")).toContainText(`${labels().least} · ${ptOrEnDisc().b01s3} (D)`);

  const older = deferred<void>();
  const refresh = deferred<void>();
  let pendingReads = 0;
  const voided: Submission = {
    ...submission,
    status: "cancelled",
    cancel_reason: "staff_voided",
    results_voided: true,
    progression: { outcome: "voided", transition_id: null },
  };
  await page.route("**/list", async (route) => {
    const stale = ++pendingReads === 1;
    await (stale ? older : refresh).promise;
    await route.fulfill({ json: { items: stale ? items : [voided, ...items.slice(1)] } });
  });
  await page.route("**/void/one", (route) => route.fulfill({ json: voided }));
  await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })));
  await expect.poll(() => pendingReads).toBe(1);
  await page.getByTestId("void-one").click();
  await page.getByTestId("assessment-reason").click();
  await page.getByTestId("assessment-reason-sent_in_error").click();
  await page.getByTestId("assessment-confirm").click();
  await expect.poll(() => pendingReads).toBe(2);
  await expect(page.getByTestId("assessment-one")).toContainText(labels().voided);
  await expect(score).toHaveCount(0);
  await expect(answers).toHaveCount(0);
  await expect(page.getByTestId("void-one")).toHaveCount(0);
  const staleResponse = page.waitForResponse("**/list");
  older.resolve();
  await (await staleResponse).finished();
  await expect(page.getByTestId("assessment-one")).toContainText(labels().voided);
  await expect(answers).toHaveCount(0);
  refresh.resolve();
});

test("the section and send dialog fit the drawer at each viewport", async ({ page }, info) => {
  await page.route("**/list", (route) =>
    route.fulfill({ json: { items: [{ ...submission, invitation_email: "recipient_changed" }] } }),
  );
  await open(page);
  await expect(page.getByTestId("delivery-one")).toContainText(labels().delivery.recipient_changed);
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    await page.screenshot({ path: info.outputPath(`section-${width}.png`) });
    await page.getByTestId("assessment-send").click();
    await page.getByTestId("assessment-template").click();
    await page.getByRole("option", { name: "Technical" }).click();
    await page.getByTestId("assessment-passing").fill("80");
    await expect(page.getByTestId("assessment-target")).toBeVisible();
    await page.screenshot({ animations: "disabled", path: info.outputPath(`send-${width}.png`) });
    expect(await page.getByRole("dialog").evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
    await page.getByTestId("assessment-back").click();
  }
});
