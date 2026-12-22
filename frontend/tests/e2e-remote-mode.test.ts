/**
 * The remote E2E mode (spec §11 S2s): selected only by its account variables, it starts no server,
 * runs no `bootstrap`, runs only the `@remote` scenarios, records no trace, and fails a run whose
 * output holds the password. The default local run keeps its servers, bootstrap, and separate phone projects.
 */

import type { FullConfig, FullResult } from "@playwright/test/reporter";
import { afterEach, describe, expect, it, vi } from "vitest";

import SecretScanReporter from "../e2e/support/secret-scan-reporter";
import { e2eTarget, REMOTE_TAG, REMOTE_VARIABLES } from "../e2e/support/target";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const PASSWORD = "remote-test-password-7wd";

const REMOTE_ENV = {
  [REMOTE_VARIABLES.organizationSlug]: "board-demo",
  [REMOTE_VARIABLES.email]: "owner@board-demo.example",
  [REMOTE_VARIABLES.password]: PASSWORD,
  PLAYWRIGHT_BASE_URL: "https://staging.example:8443/",
};

describe("e2eTarget", () => {
  it("is local when no account variable is set, even with a base URL", () => {
    expect(e2eTarget({ PLAYWRIGHT_BASE_URL: "http://127.0.0.1:3103" })).toEqual({ kind: "local" });
    expect(e2eTarget({ [REMOTE_VARIABLES.password]: "" })).toEqual({ kind: "local" });
  });

  it("is remote with every variable set, and keeps only the origin of the base URL", () => {
    expect(e2eTarget(REMOTE_ENV)).toEqual({
      kind: "remote",
      baseURL: "https://staging.example:8443",
      account: {
        organizationSlug: "board-demo",
        email: "owner@board-demo.example",
        password: PASSWORD,
        organizationName: null,
        displayName: null,
      },
    });
  });

  it("fails fast, naming every missing variable and never the password", () => {
    const partial = { [REMOTE_VARIABLES.password]: PASSWORD, [REMOTE_VARIABLES.email]: "owner@board-demo.example" };
    let message = "";
    try {
      e2eTarget(partial);
    } catch (error) {
      message = (error as Error).message;
    }
    expect(message).toContain(`needs ${REMOTE_VARIABLES.organizationSlug}, PLAYWRIGHT_BASE_URL.`);
    expect(message).not.toContain(PASSWORD);
  });

  it("reads the legacy TALVORO_E2E_* names when the VEYTOR_E2E_* ones are unset (ADR 0019)", () => {
    const legacy = {
      TALVORO_E2E_ORG_SLUG: "board-demo",
      TALVORO_E2E_EMAIL: "owner@board-demo.example",
      TALVORO_E2E_PASSWORD: PASSWORD,
      [REMOTE_VARIABLES.email]: "new-owner@board-demo.example",
      PLAYWRIGHT_BASE_URL: "https://staging.example:8443/",
    };
    expect(e2eTarget(legacy)).toMatchObject({
      kind: "remote",
      account: { organizationSlug: "board-demo", email: "new-owner@board-demo.example", password: PASSWORD },
    });
  });

  it("rejects a base URL that is not absolute", () => {
    expect(() => e2eTarget({ ...REMOTE_ENV, PLAYWRIGHT_BASE_URL: "staging.example" })).toThrow(/absolute URL/);
  });
});

describe("playwright.config.ts", () => {
  afterEach(() => {
    vi.unstubAllEnvs();
    vi.resetModules();
  });

  async function loadConfig(env: Record<string, string | undefined>) {
    for (const name of [
      ...Object.values(REMOTE_VARIABLES),
      "PLAYWRIGHT_BASE_URL",
      "DATABASE_URL",
      "MAILPIT_SMTP_PORT",
      "MAILPIT_HTTP_PORT",
      "VEYTOR_E2E_RUN_ID",
      "API_PORT",
      "WEB_PORT",
    ]) {
      vi.stubEnv(name, env[name]);
    }
    vi.resetModules();
    return (await import("../playwright.config")).default;
  }

  const LOCAL_ENV = { DATABASE_URL: "postgres://localhost/e2e", MAILPIT_SMTP_PORT: "1025", MAILPIT_HTTP_PORT: "8025" };

  const variants = ["en-US-light", "en-US-dark", "pt-BR-light", "pt-BR-dark"];
  const phoneSpecs = /\/(?:phone-launch|privacy-(?:portal-phone|recorded-requests))\.spec\.ts$/;

  it("keeps four ordinary local projects with bootstrap and traces on failure", async () => {
    const config = await loadConfig(LOCAL_ENV);
    expect(config.webServer).toHaveLength(5);
    expect(config.globalSetup).toBe("./e2e/support/global-setup.ts");
    const ordinary = config.projects?.filter((project) => !project.name?.startsWith("phone-"));
    expect(ordinary?.map((project) => project.name)).toEqual(variants);
    for (const project of ordinary ?? []) {
      expect(project.testIgnore).toEqual(phoneSpecs);
      expect(project.testMatch).toBeUndefined();
    }
    expect(config.grep).toBeUndefined();
    expect(config.testMatch).toBeUndefined();
    expect(config.use?.trace).toBe("retain-on-failure");
  });

  it("runs only phone specs in isolated local launchers with traces disabled", async () => {
    const config = await loadConfig({ ...LOCAL_ENV, WEB_PORT: "3102" });
    const phone = config.projects?.filter((project) => project.name?.startsWith("phone-"));
    expect(phone).toHaveLength(8);
    for (const [edition, port] of [
      ["ce", 3102],
      ["ee", 3202],
    ] as const) {
      for (const variant of variants) {
        expect(phone).toContainEqual(
          expect.objectContaining({
            name: `phone-${edition}-${variant}`,
            testMatch: phoneSpecs,
            use: expect.objectContaining({ baseURL: `http://127.0.0.1:${port}`, trace: "off" }),
          }),
        );
      }
    }
    const [ce, writer, , ee] = config.webServer as { command: string; env: Record<string, string> }[];
    expect(ce?.command).toContain("-p ats-api --no-default-features --example phone_ce");
    expect(writer?.command).toContain("-p ats-api --no-default-features --example board_writer");
    expect(writer?.env.VEYTOR_E2E_PHONE_DIR).toBe(ce?.env.VEYTOR_E2E_PHONE_DIR);
    expect(ee?.command).toContain("-p ats-ee --features enterprise --example phone_ee");
    expect(ce?.env.VEYTOR_E2E_PHONE_DIR).toMatch(/-ce$/);
    expect(ee?.env.VEYTOR_E2E_PHONE_DIR).toMatch(/-ee$/);
  });

  it("starts the Enterprise API and its static server on the Community ports plus 100, with the same email", async () => {
    const config = await loadConfig({ ...LOCAL_ENV, API_PORT: "8102", WEB_PORT: "3102" });
    const [api, writer, web, enterpriseApi, enterpriseWeb] = config.webServer as {
      command: string;
      url: string;
      env?: Record<string, string>;
    }[];
    expect(api?.env?.VEYTOR_LISTEN_ADDR).toBe("127.0.0.1:8102");
    expect(writer?.url).toBe("http://127.0.0.1:8402/healthz");
    expect(writer?.env).toMatchObject({ VEYTOR_LISTEN_ADDR: "127.0.0.1:8402", PUBLIC_ORIGIN: "http://127.0.0.1:8402" });
    expect(web?.url).toBe("http://127.0.0.1:3102");
    expect(enterpriseApi?.url).toBe("http://127.0.0.1:8202/healthz");
    expect(enterpriseApi?.env).toMatchObject({
      VEYTOR_LISTEN_ADDR: "127.0.0.1:8202",
      PUBLIC_ORIGIN: "http://127.0.0.1:3202",
      EMAIL_BACKEND: "smtp",
      SMTP_PORT: "1025",
    });
    expect(enterpriseWeb?.url).toBe("http://127.0.0.1:3202");
    expect(enterpriseWeb?.command).toContain("--port 3202");
    expect(enterpriseWeb?.command).toContain("--api-origin http://127.0.0.1:8202");
  });

  it("still needs DATABASE_URL for the local run", async () => {
    await expect(loadConfig({})).rejects.toThrow(/DATABASE_URL/);
  });

  it("needs a local Mailpit for the local run, and sends the API's email there over plain SMTP", async () => {
    await expect(loadConfig({ DATABASE_URL: LOCAL_ENV.DATABASE_URL })).rejects.toThrow(/MAILPIT_SMTP_PORT/);
    const config = await loadConfig(LOCAL_ENV);
    const [api] = config.webServer as { env?: Record<string, string> }[];
    expect(api?.env).toMatchObject({
      EMAIL_BACKEND: "smtp",
      SMTP_HOST: "127.0.0.1",
      SMTP_PORT: "1025",
      SMTP_TLS: "none",
    });
  });

  it("runs only the @remote sign-in scenario remotely: no server, no bootstrap, no trace, the secret scan last", async () => {
    const config = await loadConfig(REMOTE_ENV);
    expect(config.webServer).toBeUndefined();
    expect(config.globalSetup).toBeUndefined();
    expect(config.projects?.map((project) => project.name)).toEqual(variants);
    expect(config.testMatch).toBe("sign-in.spec.ts");
    expect(config.grep).toEqual(new RegExp(REMOTE_TAG));
    expect(config.workers).toBe(1);
    expect(config.use).toMatchObject({ baseURL: "https://staging.example:8443", trace: "off", video: "on" });
    const reporters = (config.reporter as unknown as [string, unknown?][]).map(([name]) => name);
    expect(reporters).not.toContain("html");
    expect(reporters.at(-1)).toBe("./e2e/support/secret-scan-reporter.ts");
  });
});

describe("SecretScanReporter", () => {
  function scanner(files: Record<string, string>) {
    const outputDir = mkdtempSync(join(tmpdir(), "secret-scan-"));
    for (const [name, content] of Object.entries(files)) {
      mkdirSync(join(outputDir, name, ".."), { recursive: true });
      writeFileSync(join(outputDir, name), content);
    }
    const reporter = new SecretScanReporter(
      { variable: REMOTE_VARIABLES.password },
      { [REMOTE_VARIABLES.password]: PASSWORD },
    );
    reporter.onBegin({ configFile: join(outputDir, "playwright.config.ts"), projects: [{ outputDir }] } as FullConfig);
    return reporter;
  }

  const result = { status: "passed" } as FullResult;

  it("passes when no output holds the password", async () => {
    const reporter = scanner({ "a/video.webm": "frames", "remote-report.json": '{"title":"signs in"}' });
    expect(await reporter.onEnd(result)).toBeUndefined();
  });

  it("fails on a file that holds the password, naming the file and not the value", async () => {
    const reporter = scanner({ "a/error-context.md": `textbox "Password": ${PASSWORD}` });
    expect(await reporter.onEnd(result)).toEqual({ status: "failed" });
    expect(reporter.leaks).toEqual([expect.stringMatching(/a\/error-context\.md$/)]);
    expect(reporter.leaks.join()).not.toContain(PASSWORD);
  });

  it("fails on an archive, which it cannot read", async () => {
    const reporter = scanner({ "a/trace.zip": "compressed" });
    expect(await reporter.onEnd(result)).toEqual({ status: "failed" });
  });

  it("finds the password set only under its legacy TALVORO_E2E_PASSWORD name", async () => {
    const reporter = new SecretScanReporter(
      { variable: REMOTE_VARIABLES.password },
      { TALVORO_E2E_PASSWORD: PASSWORD },
    );
    reporter.onBegin({ rootDir: tmpdir(), projects: [] } as unknown as FullConfig);
    reporter.onStdOut(`typed ${PASSWORD}\n`);
    expect(await reporter.onEnd(result)).toEqual({ status: "failed" });
  });

  it("finds the legacy TALVORO_E2E_PASSWORD value when both names hold different passwords", async () => {
    const reporter = new SecretScanReporter(
      { variable: REMOTE_VARIABLES.password },
      { [REMOTE_VARIABLES.password]: "veytor-name-password", TALVORO_E2E_PASSWORD: PASSWORD },
    );
    reporter.onBegin({ rootDir: tmpdir(), projects: [] } as unknown as FullConfig);
    reporter.onStdOut(`typed ${PASSWORD}\n`);
    expect(await reporter.onEnd(result)).toEqual({ status: "failed" });
  });

  it("fails on the password in a test's output", async () => {
    const reporter = scanner({});
    reporter.onStdOut(`typed ${PASSWORD}\n`);
    expect(await reporter.onEnd(result)).toEqual({ status: "failed" });
  });
});
