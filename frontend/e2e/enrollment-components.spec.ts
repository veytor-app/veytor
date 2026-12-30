import { test as base, expect, type Page } from "@playwright/test";
import tailwind from "@tailwindcss/vite";
import { build } from "vite";

import type { AppOptions } from "./support/app-test";
import { findContrastFailures } from "./support/audits";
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
    if (path === "/check" && change) return route.fallback();
    return route.fulfill({ body: "{}" });
  });
  await page.addInitScript((value) => localStorage.setItem("veytor.locale", value), locale);
  await page.goto(`https://fixture.test/?case=${scenario}&theme=${theme}&change=${change}`);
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
  await expect(page.getByTestId("timeline-entry-second")).toContainText(
    appLocale === "pt-BR" ? "privacidade" : "privacy notice",
  );
  await expect(page.getByTestId("timeline-body")).not.toContainText("private");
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
