import type { Page } from "@playwright/test";
import tailwindcss from "@tailwindcss/vite";
import { createServer } from "vite";

import enUS from "@/locales/en-US.json" with { type: "json" };
import ptBR from "@/locales/pt-BR.json" with { type: "json" };

import type { components } from "../../../openapi/assessment-contract.gen";
import { test as base, expect } from "../support/app-test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

type OpenFixture = (read?: boolean, flags?: string) => Promise<void>;

const test = base.extend<{ open: OpenFixture; assessments: typeof enUS.assessments }, { fixtureOrigin: string }>({
  fixtureOrigin: [
    // biome-ignore lint/correctness/noEmptyPattern: Playwright requires a destructured fixture argument.
    async ({}, use) => {
      const cacheDir = await mkdtemp(join(tmpdir(), "staff-assessments-"));
      try {
        const server = await createServer({
          root: join(import.meta.dirname, "../.."),
          configFile: false,
          cacheDir,
          optimizeDeps: { entries: ["e2e/staff-assessments/fixture.tsx"] },
          plugins: [tailwindcss()],
          resolve: { tsconfigPaths: true },
          server: { host: "127.0.0.1", port: 0, strictPort: true, hmr: false },
        });
        try {
          await server.listen();
          const address = server.httpServer?.address();
          if (!address || typeof address === "string") throw new Error("Missing fixture server address");
          await use(`http://127.0.0.1:${address.port}`);
        } finally {
          await server.close();
        }
      } finally {
        await rm(cacheDir, { recursive: true, force: true });
      }
    },
    { scope: "worker" },
  ],
  assessments: async ({ appLocale }, use) => {
    await use((appLocale === "pt-BR" ? ptBR : enUS).assessments);
  },
  open: async ({ page, fixtureOrigin, appLocale, appTheme }, use) => {
    await page.route("**/fixture.html*", (route) =>
      route.fulfill({
        contentType: "text/html",
        body: '<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><body><script type="module" src="/e2e/staff-assessments/fixture.tsx"></script>',
      }),
    );
    await use(async (read = false, flags = "") => {
      await page.goto(`${fixtureOrigin}/fixture.html?locale=${appLocale}${read ? "&read" : ""}${flags}`);
      await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
      await expect(page.locator("html")).toHaveClass(appTheme);
    });
  },
});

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

test("the seven delivery values are translated, with actions only for managers", async ({
  page,
  open,
  assessments,
  appLocale,
}) => {
  const states = ["pending", "sending", "sent", "shared", "no_email", "recipient_changed", "failed"] as const;
  const items = states.map((invitation_email) => ({ ...submission, id: invitation_email, invitation_email }));
  await page.route("**/list", (route) => route.fulfill({ json: { items } }));
  await open(true);
  for (const state of states) {
    await expect(page.getByTestId(`delivery-${state}`)).toHaveText(assessments.staff.delivery[state]);
  }
  const invited = appLocale === "pt-BR" ? "Aguardando início" : "Invited";
  await expect(page.getByTestId("assessment-no_email")).toContainText(invited);
  await expect(page.getByTestId("assessment-failed")).toContainText(invited);
  await expect(page.getByTestId("assessment-send")).toHaveCount(0);
  await expect(page.getByTestId("share-sent")).toHaveCount(0);
  await open();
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
async function controlReads(page: Page, open: OpenFixture) {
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
  await open();
  await expect.poll(() => reads.length).toBe(1);
  return { reads, resolve };
}

test("a pending initial read is superseded at 20 seconds", async ({ page, open, assessments }) => {
  const { reads, resolve } = await controlReads(page, open);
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
  await expect(page.getByTestId("delivery-one")).toHaveText(assessments.staff.delivery.shared);
});

test("delivery expires from dispatch and an older read cannot restore it", async ({ page, open, assessments }) => {
  const { reads, resolve } = await controlReads(page, open);
  const label = page.getByTestId("delivery-one");
  const unavailable = assessments.staff.unavailable;
  resolve(0, "sent");
  await expect(label).toHaveText(assessments.staff.delivery.sent);
  await page.clock.fastForward(19_999);
  expect(reads).toHaveLength(1);
  await page.clock.fastForward(1);
  await expect.poll(() => reads.length).toBe(2);
  await expect(label).toHaveText(assessments.staff.delivery.sent);
  await page.clock.fastForward(9_999);
  await expect(label).toHaveText(assessments.staff.delivery.sent);
  await page.clock.fastForward(1);
  await expect(label).toHaveText(unavailable);
  await page.clock.fastForward(1_000);
  resolve(1, "sending");
  await expect(label).toHaveText(assessments.staff.delivery.sending);
  await page.clock.fastForward(9_000);
  await expect.poll(() => reads.length).toBe(3);
  await page.clock.fastForward(10_000);
  await expect(label).toHaveText(unavailable);
  await page.clock.fastForward(10_000);
  await expect.poll(() => reads.length).toBe(4);
  resolve(2, "sent");
  await expect(label).toHaveText(unavailable);
  resolve(3, "shared");
  await expect(label).toHaveText(assessments.staff.delivery.shared);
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
  await expect(label).toHaveText(assessments.staff.delivery.failed);
  resolve(4, "sent");
  await expect(label).toHaveText(assessments.staff.delivery.failed);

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
  await expect(label).toHaveText(assessments.staff.delivery.shared);
});

test("share requires confirmation and a link belongs only to its own dialog", async ({
  page,
  context,
  open,
  assessments,
}) => {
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
  await open();
  const share = page.getByTestId("share-one");
  await share.click();
  await expect(page.getByRole("dialog")).toContainText(assessments.staff.confirm.share);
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

test("send uses only forward active stages and clears progression for DISC", async ({ page, open }) => {
  await page.route("**/list", (route) => route.fulfill({ json: { items: [submission] } }));
  const sent: components["schemas"]["SendAssessment"][] = [];
  await page.route("**/applications/application/assessments", (route) => {
    sent.push(route.request().postDataJSON());
    return route.fulfill({ json: submission });
  });
  await open();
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

test("held and duplicate conflicts give translated next steps", async ({ page, open, assessments }) => {
  const id = "86dd55e9-a7d4-43de-b9f5-efca2b5e884e";
  const winner = deferred<void>();
  let refreshPending = false;
  let duplicate = false;
  await page.route("**/list", async (route) => {
    if (!duplicate) return route.fulfill({ json: { items: [] } });
    refreshPending = true;
    await winner.promise;
    return route.fulfill({ json: { items: [{ ...submission, id }] } });
  });
  let held = true;
  await page.route("**/applications/application/assessments", (route) => {
    const conflict: components["schemas"]["SendConflict"] = {
      status: 409,
      detail: "",
      title: "",
      type: `urn:talvoro:problem:${held ? "application-held" : "assessment-already-sent"}`,
      submission_id: held ? undefined : id,
    };
    duplicate = !held;
    held = false;
    return route.fulfill({ status: 409, contentType: "application/problem+json", json: conflict });
  });
  await open();
  await page.getByTestId("assessment-send").click();
  await page.getByTestId("assessment-template").click();
  await page.getByRole("option", { name: "DISC" }).click();
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("alert")).toContainText(assessments.staff.error.held);
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByRole("alert")).toContainText(assessments.staff.error.duplicate);
  await expect.poll(() => refreshPending).toBe(true);
  await page.getByTestId("assessment-existing").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.getByTestId(`assessment-${id}`)).toHaveCount(0);
  winner.resolve();
  await expect(page.getByTestId(`assessment-${id}`)).toBeFocused();
});

test("a late resend cannot close a newer shared link", async ({ page, open }) => {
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
  await open();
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

test("resend, cancel and void require separate confirmations", async ({ page, open }) => {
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
  await open();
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

test("results use the server decision, withhold erased or voided data and show answers", async ({
  page,
  open,
  assessments,
}) => {
  const result: Submission = {
    ...submission,
    status: "submitted",
    score: { earned_points: 2, total_points: 3, percent_hundredths: 6666 },
    passed: true,
    knockout_flagged: true,
    progression: { outcome: "knockout", transition_id: null },
  };
  const disc: Submission = {
    ...submission,
    id: "disc",
    status: "submitted",
    template: { ...submission.template, kind: "disc", title: "DISC" },
    disc: { d: 2500, i: 2500, s: 2500, c: 2500 },
  };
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
  await open();
  const score = page.getByTestId("result-one");
  await expect(score).toContainText(/66[.,]66%/);
  await expect(score).toContainText(assessments.staff.passed);
  await expect(score).toContainText(assessments.staff.knockout);
  await expect(score).toContainText(assessments.staff.progression.knockout);
  const profile = page.getByTestId("result-disc");
  await expect(profile.getByTestId("disc-polygon-0")).toBeVisible();
  await expect(profile).toContainText(assessments.staff.candidateProfile);
  await expect(profile.getByTestId("disc-distance")).toHaveCount(0);
  for (const id of ["voided", "erased"]) {
    await expect(page.getByTestId(`result-${id}`)).toHaveCount(0);
    await expect(page.getByTestId(`detail-${id}`)).toHaveCount(0);
    await expect(page.getByTestId(`void-${id}`)).toHaveCount(0);
  }
  await page.getByTestId("detail-one").click();
  const answers = page.getByTestId("answers-one");
  await expect(answers).toContainText(`Alpha${assessments.staff.correct}`);
  await expect(answers).toContainText(`Beta${assessments.staff.selected}`);
  await expect(answers).toContainText(assessments.staff.points.replace("{{earned}}", "0").replace("{{total}}", "2"));
  await expect(answers).toContainText("Second line");
  await page.getByTestId("detail-disc").click();
  await expect(page.getByTestId("answers-disc")).toContainText(
    `${assessments.staff.most} · ${assessments.disc.v1.b01s1} (S)`,
  );
  await expect(page.getByTestId("answers-disc")).toContainText(
    `${assessments.staff.least} · ${assessments.disc.v1.b01s3} (D)`,
  );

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
  await expect(page.getByTestId("assessment-one")).toContainText(assessments.staff.voided);
  await expect(score).toHaveCount(0);
  await expect(answers).toHaveCount(0);
  await expect(page.getByTestId("void-one")).toHaveCount(0);
  const staleResponse = page.waitForResponse("**/list");
  older.resolve();
  await (await staleResponse).finished();
  await expect(page.getByTestId("assessment-one")).toContainText(assessments.staff.voided);
  await expect(answers).toHaveCount(0);
  refresh.resolve();
});

test("the section and send dialog fit the drawer at each viewport", async ({ page, open, assessments }, info) => {
  await page.route("**/list", (route) =>
    route.fulfill({ json: { items: [{ ...submission, invitation_email: "recipient_changed" }] } }),
  );
  await open();
  await expect(page.getByTestId("delivery-one")).toContainText(assessments.staff.delivery.recipient_changed);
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

test("masked history conceals both principals and authorized history focuses the named submission", async ({
  page,
  open,
  assessments,
}) => {
  await page.route("**/list", (route) => route.fulfill({ json: { items: [submission] } }));
  await open(true, "&masked");
  await expect(page.getByTestId("automated-move")).toHaveText([
    assessments.staff.automatedMove,
    assessments.staff.automatedMove,
  ]);
  await expect(page.getByRole("button")).toHaveCount(0);
  await expect(page.getByRole("link")).toHaveCount(0);
  await open(true, "&history");
  const move = page.getByTestId("assessment-history-first");
  await expect(move).toContainText(submission.template.title);
  await move.click();
  await expect(page.getByTestId("assessment-one")).toBeFocused();
});

test("DISC compares two profiles and withholds incomplete, erased and voided charts", async ({
  page,
  open,
  assessments,
}) => {
  const complete = {
    ...submission,
    status: "submitted",
    template: { ...submission.template, kind: "disc" },
    disc: { d: 2500, i: 2500, s: 2500, c: 2500 },
    ideal_disc: { d: 5000, i: 1667, s: 1667, c: 1666 },
    disc_distance: 2887,
  };
  const items = [
    complete,
    { ...complete, id: "incomplete", disc: null, disc_incomplete: true },
    { ...complete, id: "missing", disc: null, disc_distance: null },
    { ...complete, id: "waiting", status: "invited", disc: null, disc_distance: null },
    { ...complete, id: "voided", results_voided: true },
    { ...complete, id: "erased", results_erased: true },
  ];
  await page.route("**/list", (route) => route.fulfill({ json: { items } }));
  await open(true);
  await expect(page.getByTestId("disc-radar")).toHaveCount(1);
  await expect(page.getByTestId(/^disc-polygon-/)).toHaveCount(2);
  await expect(page.getByTestId("disc-distance")).toContainText("28.87");
  await expect(page.getByTestId("assessment-one")).toContainText(assessments.staff.selfReport);
  await expect(page.getByTestId("assessment-incomplete")).toContainText(assessments.staff.discIncomplete);
  await expect(page.getByTestId("result-missing")).toHaveText(assessments.staff.discUnavailable);
  await expect(page.getByTestId("assessment-waiting")).not.toContainText(assessments.staff.discUnavailable);
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    await page.getByTestId("assessment-one").scrollIntoViewIfNeeded();
    const table = page.getByTestId("disc-radar").getByRole("table");
    expect(await table.evaluate((element) => element.scrollWidth <= (element.parentElement?.clientWidth ?? 0))).toBe(
      true,
    );
    await page.screenshot({ path: test.info().outputPath(`disc-${width}.png`) });
  }
  for (const index of [0, 1]) {
    const values = await page.getByTestId(new RegExp(`^disc-value-${index}-`)).allTextContents();
    expect(values.map((value) => Number(value.replace(/[.%]/g, ""))).reduce((sum, value) => sum + value, 0)).toBe(
      10000,
    );
  }
});

test("stage entry admits one assessment and preserves an edited ID without unused fields", async ({
  page,
  open,
  appLocale,
}) => {
  await page.route("**/automation", (route) =>
    route.fulfill({
      status: 422,
      json: {
        type: "urn:talvoro:problem:validation-failed",
        title: "Validation failed",
        status: 422,
        errors: [
          { pointer: "/entry_automations/0/type", code: "automation.assessment_disabled", message: "Unavailable" },
        ],
      },
    }),
  );
  await open(false, "&editor");
  await page.getByTestId("pipeline-automation-add").click();
  await page.getByTestId("pipeline-automation-type-0").click();
  await page.getByTestId("pipeline-automation-assessment-0").click();
  await page.getByTestId("assessment-template").click();
  await page.getByTestId("assessment-template-test").click();
  await expect(page.getByTestId("assessment-expiry")).toHaveValue("7");
  await expect(page.getByTestId("assessment-time")).toHaveCount(0);
  await page.getByTestId("assessment-passing").fill("70");
  await expect(page.getByTestId("pipeline-automation-save")).toBeDisabled();
  await page.getByTestId("assessment-target").click();
  await expect(page.getByRole("option")).toHaveCount(1);
  await page.getByTestId("assessment-target-next").click();
  const request = page.waitForRequest("**/automation");
  await page.getByTestId("pipeline-automation-save").click();
  expect((await request).postDataJSON()).toEqual([
    {
      type: "send_assessment",
      template_id: "test",
      passing_score: 70,
      advance_to_stage_id: "next",
      expires_in_days: 7,
    },
  ]);
  const locale = appLocale === "pt-BR" ? ptBR : enUS;
  await expect(page.getByTestId("pipeline-stage-error")).toHaveText(locale.pipeline.error.assessmentDisabled);
  await expect(page.getByTestId("assessment-passing")).toHaveValue("70");
  await page.getByTestId("pipeline-automation-add").click();
  await page.getByTestId("pipeline-automation-type-1").click();
  await expect(page.getByTestId("pipeline-automation-assessment-1")).toHaveAttribute("aria-disabled", "true");
  await open(false, "&editor&edit");
  await page.getByTestId("assessment-template").click();
  await page.getByTestId("assessment-template-disc").click();
  await expect(page.getByTestId("assessment-passing")).toHaveCount(0);
  const edited = page.waitForRequest("**/automation");
  await page.getByTestId("pipeline-automation-save").click();
  expect((await edited).postDataJSON()).toEqual([
    { type: "send_assessment", id: "saved", template_id: "disc", expires_in_days: 14 },
  ]);
});
