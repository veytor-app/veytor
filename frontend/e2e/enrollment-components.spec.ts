import { test as base, expect, type Page } from "@playwright/test";
import tailwind from "@tailwindcss/vite";
import { build } from "vite";

import type { AppOptions } from "./support/app-test";
import { findContrastFailures } from "./support/audits";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

const test = base.extend<AppOptions>({ appLocale: ["en-US", { option: true }], appTheme: ["light", { option: true }] });

// Bundle the isolated components without adding a fixture route to the product.
let script: string;
let style: string;
test.beforeAll(async () => {
  const output = await build({
    configFile: false,
    logLevel: "error",
    plugins: [tailwind()],
    resolve: { alias: { "@": resolve("src") } },
    build: { write: false, rollupOptions: { input: resolve("e2e/fixtures/enrollment.tsx") } },
  });
  if (Array.isArray(output) || !("output" in output)) throw new Error("Expected a single fixture bundle");
  for (const part of output.output) {
    if (part.type === "chunk" && part.isEntry) script = part.code;
    if (part.type === "asset" && part.fileName.endsWith(".css")) style = String(part.source);
  }
});

async function mount(page: Page, locale: string, theme: string, scenario: string, change = "") {
  await page.route("https://fixture.test/**", async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === "/")
      return route.fulfill({
        contentType: "text/html",
        body: '<!doctype html><div id="root"></div><link rel="stylesheet" href="/style.css"><script type="module" src="/fixture.js"></script>',
      });
    if (path === "/fixture.js") return route.fulfill({ contentType: "text/javascript", body: script });
    if (path === "/style.css") return route.fulfill({ contentType: "text/css", body: style });
    if (path === "/check" && change && change !== "locale") return route.fallback();
    if (scenario === "lost-response" && (path === "/cancel" || path === "/read")) return route.fallback();
    if (scenario === "projected" && path === "/read") {
      // The scoped wire values precede the generated enum update in the base branch.
      return route.fulfill({
        json: {
          id: "one",
          status: "completed",
          end_reason: "recipient_unavailable",
          sequence: { name: "Introduction" },
          sender: { user_id: "sender", display_name: "Sam Example" },
          enrolled_at: "2027-01-04T12:00:00Z",
          recipient_timezone: "America/Sao_Paulo",
          timeline: [
            { id: "third", channel: "sms", step_index: 2, status: "cancelled", outcome_code: "recipient_unavailable" },
          ],
        },
      });
    }
    return route.fulfill({ body: "{}" });
  });
  await page.addInitScript((value) => localStorage.setItem("veytor.locale", value), locale);
  await page.goto(`https://fixture.test/?case=${scenario}&theme=${theme}&change=${change}&viewer=${locale}`);
}

test("separate reasons and missing facts block enrollment", async ({ page, appLocale, appTheme }) => {
  await mount(page, appLocale, appTheme, "blocked");
  const pt = appLocale === "pt-BR";
  await expect(page.getByTestId("enrollment-recipient")).toContainText(pt ? "Indisponível" : "Unavailable");
  await expect(page.getByTestId("enrollment-email")).toContainText(pt ? "Sem e-mail" : "No email");
  await expect(page.getByTestId("enrollment-phone")).toContainText(pt ? "outra inscrição" : "elsewhere");
  await expect(page.getByTestId("enrollment-missing")).toContainText("skill");
  await expect(page.getByTestId("enrollment-submit")).toBeDisabled();
});

test("keyboard enrollment sends the override and explicit permission", async ({ page, appLocale, appTheme }, info) => {
  await mount(page, appLocale, appTheme, "phone");
  const zone = page.getByTestId("enrollment-zone");
  await expect(zone).toHaveValue("America/Sao_Paulo");
  await expect(page.getByTestId("enrollment-first-send")).toContainText(/0?9:00/);
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    await expect(page.getByTestId("enrollment-dialog")).toBeVisible();
    expect(await page.getByTestId("enrollment-dialog").evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
    await page.screenshot({ path: info.outputPath(`dialog-${width}.png`), animations: "disabled" });
  }
  expect(await findContrastFailures(page, '[role="dialog"]')).toEqual([]);
  await zone.fill("invalid");
  await expect(zone).toHaveAttribute("aria-invalid", "true");
  await zone.fill("UTC");
  await expect(page.getByTestId("enrollment-first-send")).toContainText(/12:00/);
  await expect(page.getByTestId("enrollment-dialog")).toContainText(
    appLocale === "pt-BR" ? "recalculado" : "recalculated",
  );
  await expect(page.getByTestId("enrollment-submit")).toBeDisabled();
  await zone.press("Tab");
  await expect(page.getByTestId("enrollment-attestation")).toBeFocused();
  await page.keyboard.press("Space");
  await page.keyboard.press("Tab");
  const sent = page.waitForRequest("https://fixture.test/enroll");
  await page.keyboard.press("Enter");
  expect((await sent).postDataJSON()).toEqual({ sequence_id: "sequence", timezone: "UTC", contact_attestation: true });
  await expect(page.getByTestId("enrollment-dialog")).toHaveCount(0);
});

test("sending disabled leaves the dialog open and prevents a second submission", async ({
  page,
  appLocale,
  appTheme,
}) => {
  await mount(page, appLocale, appTheme, "disabled");
  await page.getByTestId("enrollment-attestation").click();
  await page.getByTestId("enrollment-submit").click();
  await expect(page.getByTestId("enrollment-submit-error")).toContainText(
    appLocale === "pt-BR" ? "desativado" : "disabled",
  );
  await expect(page.getByTestId("enrollment-submit")).toBeDisabled();
});

for (const change of ["identity", "prospect", "sequence"]) {
  test(`a stale check cannot authorize a different ${change}`, async ({ page, appLocale, appTheme }) => {
    let release!: () => void;
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route("**/check?*", async (route) => {
      if (new URL(route.request().url()).searchParams.get(change) !== "next") await pending;
      await route.fulfill({ body: "{}" });
    });
    const first = page.waitForRequest("**/check?*");
    await mount(page, appLocale, appTheme, "phone", change);
    await first;
    await page.getByTestId("change").evaluate((button: HTMLButtonElement) => button.click());
    await expect(page.getByTestId("enrollment-attestation")).toBeVisible();
    await page.getByTestId("enrollment-attestation").click();
    const previous = page.waitForResponse(
      (response) => response.url().includes("/check?") && !response.url().includes("next"),
    );
    release();
    await previous;
    await expect(page.getByTestId("enrollment-attestation")).toBeChecked();
  });
}

test("permissions and cancellation confirmation", async ({ page, appLocale, appTheme }) => {
  for (const scenario of ["hidden", "reader", "no-pii"]) {
    await mount(page, appLocale, appTheme, scenario);
    await expect(page.getByTestId("change")).toBeVisible();
    await expect(page.getByTestId("enrollment-dialog")).toHaveCount(0);
    if (scenario === "reader") await expect(page.getByTestId("enrollment-timeline")).toBeVisible();
    if (scenario !== "no-pii") await expect(page.getByTestId("timeline-cancel")).toHaveCount(0);
  }
  await mount(page, appLocale, appTheme, "email");
  await expect(page.getByTestId("enrollment-submit")).toBeEnabled();
  await expect(page.getByTestId("enrollment-attestation")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await page.getByTestId("timeline-cancel").click();
  await page.getByTestId("timeline-keep").press("Enter");
  await page.getByTestId("timeline-cancel").click();
  await page.getByTestId("timeline-confirm").press("Enter");
  await expect(page.getByTestId("timeline-entry-third")).toContainText(
    appLocale === "pt-BR" ? "equipe cancelou" : "team member cancelled",
  );
  await expect(page.getByTestId("timeline-cancel")).toHaveCount(0);
});

test("background refresh shows a plain reply and stops polling", async ({ page, appLocale, appTheme }, info) => {
  await page.clock.install();
  const requests: string[] = [];
  page.on("request", (request) => {
    if (request.url().endsWith("/read")) requests.push(request.headers()["x-veytor-background"] ?? "initial");
  });
  await mount(page, appLocale, appTheme, "timeline");
  await expect(page.getByTestId("timeline-facts")).toContainText("full_name");
  const first = page.getByTestId("timeline-entry-first").getByTestId("timeline-body");
  const second = page.getByTestId("timeline-entry-second").getByTestId("timeline-body");
  await expect(first).toContainText(appLocale === "pt-BR" ? "[Link de descadastro]" : "[Opt-out link]");
  await expect(first).not.toContainText(/private|https?:/);
  await expect(second).toContainText(appLocale === "pt-BR" ? "[Aviso de privacidade]" : "[Privacy notice]");
  await expect(second).not.toContainText(/notice-secret|https?:/);
  await page.clock.fastForward(15_000);
  await expect(page.getByTestId("timeline-stop")).toContainText(appLocale === "pt-BR" ? "E-mail" : "Email");
  await expect(page.getByTestId("timeline-sender-differs")).toBeVisible();
  await expect(page.getByTestId("timeline-entry-reply")).toContainText("<b>Thanks</b>");
  await page.clock.fastForward(30_000);
  expect(requests).toEqual(["initial", "1"]);
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 720 });
    await page.screenshot({ path: info.outputPath(`timeline-${width}.png`), animations: "disabled", fullPage: true });
  }
  expect(await findContrastFailures(page)).toEqual([]);
});

test("the candidate locale controls permission and a change requires a new check", async ({
  page,
  appLocale,
  appTheme,
}) => {
  await mount(page, appLocale, appTheme, "phone", "locale");
  const permission = page.getByTestId("enrollment-attestation");
  const label = page.locator("label[lang]");
  const other = appLocale === "pt-BR" ? "en-US" : "pt-BR";
  const pack = async (locale: string) =>
    (
      await readFile(
        resolve(`../crates/ats-core/src/country_packs/br/outreach/contact_attestation.${locale}.txt`),
        "utf8",
      )
    ).trimEnd();
  await expect(label).toHaveText(await pack(other));
  await permission.click();
  await expect(page.getByTestId("enrollment-submit")).toBeEnabled();
  const checked = page.waitForResponse(`**/check?*candidateLocale=${appLocale}`);
  await page.getByTestId("change").evaluate((button: HTMLButtonElement) => button.click());
  await checked;
  await expect(label).toHaveText(await pack(appLocale));
  await expect(permission).not.toBeChecked();
  await expect(page.getByTestId("enrollment-submit")).toBeDisabled();
});

test("the sourcing profile fixes the time zone and omits a request override", async ({ page, appLocale, appTheme }) => {
  await mount(page, appLocale, appTheme, "profile");
  const zone = page.getByTestId("enrollment-zone");
  await expect(zone).toHaveValue("America/Sao_Paulo");
  await expect(zone).toBeDisabled();
  await expect(page.getByTestId("enrollment-dialog")).toContainText(appLocale === "pt-BR" ? "prioridade" : "priority");
  await expect(page.getByTestId("enrollment-first-send")).toContainText(/0?9:00/);
  await page.getByTestId("enrollment-attestation").click();
  const sent = page.waitForRequest("https://fixture.test/enroll");
  await page.getByTestId("enrollment-submit").click();
  expect((await sent).postDataJSON()).toEqual({ sequence_id: "sequence", contact_attestation: true });
});

test("a scoped stop has the same generic reason on the enrollment and cancelled step", async ({
  page,
  appLocale,
  appTheme,
}) => {
  await mount(page, appLocale, appTheme, "projected");
  const reason = appLocale === "pt-BR" ? "O destinatário está indisponível." : "The recipient is unavailable.";
  await expect(page.getByTestId("timeline-end-reason")).toHaveText(reason);
  await expect(page.getByTestId("timeline-entry-third").getByTestId("timeline-reason")).toHaveText(reason);
  await expect(page.getByTestId("timeline-cancel")).toHaveCount(0);
});

test("a lost cancellation response replaces the in-flight poll with a marked read", async ({
  page,
  appLocale,
  appTheme,
}) => {
  await page.clock.install();
  const reads: string[] = [];
  let releasePoll!: () => void;
  const pending = new Promise<void>((resolve) => {
    releasePoll = resolve;
  });
  await page.route("**/read", async (route) => {
    reads.push(route.request().headers()["x-veytor-background"] ?? "initial");
    if (reads.length === 2) await pending;
    if (reads.length === 3) releasePoll();
    await route.fulfill({ body: "{}" });
  });
  await page.route("**/cancel", async (route) => {
    await page.clock.fastForward(15_000);
    await expect.poll(() => reads.length).toBe(2);
    await route.abort("failed");
  });
  await mount(page, appLocale, appTheme, "lost-response");
  await page.getByTestId("timeline-cancel").click();
  try {
    await page.getByTestId("timeline-confirm").click();
    await expect(page.getByTestId("timeline-end-reason")).toHaveText(
      appLocale === "pt-BR" ? "Sequência cancelada." : "Sequence cancelled.",
    );
    await expect(page.getByTestId("timeline-entry-third")).toContainText(
      appLocale === "pt-BR" ? "equipe cancelou" : "team member cancelled",
    );
    await expect(page.getByTestId("timeline-cancel")).toHaveCount(0);
    await page.clock.fastForward(30_000);
    expect(reads).toEqual(["initial", "1", "1"]);
  } finally {
    releasePoll();
  }
});
