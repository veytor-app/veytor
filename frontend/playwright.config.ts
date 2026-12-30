import { defineConfig, devices, type PlaywrightTestConfig } from "@playwright/test";

import { E2E_LICENSE_KEY } from "./e2e/fixtures/licenses";
import type { AppOptions } from "./e2e/support/app-test";
import { boardWriterOrigin, calendarMockOrigin, e2ePorts, enterpriseAppOrigin } from "./e2e/support/editions";
import { phoneDirectory } from "./e2e/support/phone-launch";
import { inspectorEnvironment } from "./e2e/support/screening";
import { e2eTarget, REMOTE_TAG, REMOTE_VARIABLES } from "./e2e/support/target";
import { mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const target = e2eTarget();

const locales = ["en-US", "pt-BR"] as const;
const themes = ["light", "dark"] as const;

/** Every scenario runs in four combinations: en-US/pt-BR × Light/Dark (spec section 5). */
const projects = locales.flatMap((appLocale) =>
  themes.map((appTheme) => ({
    name: `${appLocale}-${appTheme}`,
    use: { ...devices["Desktop Chrome"], colorScheme: appTheme, appLocale, appTheme },
  })),
);

const shared = {
  testDir: "./e2e",
  forbidOnly: true,
  retries: 0,
  projects,
} satisfies PlaywrightTestConfig<AppOptions>;

const browser = {
  video: "on",
  // The app never detects the browser language; a fixed browser locale keeps `Intl` deterministic.
  locale: "en-US",
  timezoneId: "UTC",
} satisfies PlaywrightTestConfig<AppOptions>["use"];

/**
 * The environment of an E2E API server: one edition's listen port and the origin of the app it
 * serves, with the run's test database (`DATABASE_URL`, inherited) and Mailpit.
 */
function apiEnvironment(
  listenPort: number,
  publicOrigin: string,
  edition: "ce" | "ee",
  smtpPort: string,
  { fakeLlm = false, privateIssuers = false } = {},
): Record<string, string> {
  phoneDirectory(edition);
  const objects = join(tmpdir(), `veytor-${process.env.VEYTOR_E2E_RUN_ID}-objects`);
  // The local object store's readiness probe needs its directory to exist.
  mkdirSync(objects, { recursive: true });
  return {
    VEYTOR_LISTEN_ADDR: `127.0.0.1:${listenPort}`,
    // One origin (ADR 0003 §3): the browser talks to the API through the static server, so
    // the API's `PUBLIC_ORIGIN` is the app's origin, its `Origin` check runs for real, and the
    // emailed links open the app under test.
    PUBLIC_ORIGIN: publicOrigin,
    // The API renders `/careers/*` into the built app's shell (ADR 0025).
    WEB_APP_SHELL_PATH: join(import.meta.dirname, "dist/client/index.html"),
    VEYTOR_E2E_PHONE_DIR: phoneDirectory(edition),
    // Plain SMTP to the local Mailpit (loopback only, so no TLS).
    EMAIL_BACKEND: "smtp",
    EMAIL_FROM: "Veytor E2E <no-reply@veytor.test>",
    SMTP_HOST: "127.0.0.1",
    SMTP_PORT: smtpPort,
    SMTP_TLS: "none",
    // The webhook journey's receiver listens on loopback (spec §10).
    WEBHOOK_ALLOW_HTTP: "true",
    WEBHOOK_ALLOWED_CIDRS: "127.0.0.1/32",
    // The static server stands in for the deployment's reverse proxy, so the API reads the
    // client address from `X-Forwarded-For`, as behind a real proxy. A scenario that asks for
    // password reset emails sends its own address (`support/client-address.ts`), so the
    // per-address limits (20 requests per hour, spec §7.4) hold for each scenario and never
    // carry over between scenarios or runs.
    TRUSTED_PROXY_CIDRS: "127.0.0.1/32,::1/128",
    IDENTITY_DIGEST_KEY: process.env.IDENTITY_DIGEST_KEY ?? Buffer.alloc(32, 0x7c).toString("base64"),
    // A fixed test-only cursor key (32 bytes of 0x11, base64url), shared by all API
    // servers so a cursor sealed by one opens on the other (ADR 0009 §5).
    PIPELINE_CURSOR_KEY: process.env.PIPELINE_CURSOR_KEY ?? Buffer.alloc(32, 0x11).toString("base64url"),
    OFFER_LINK_KEY: process.env.OFFER_LINK_KEY ?? Buffer.alloc(32, 0x22).toString("base64url"),
    SPAM_NETWORK_KEY: process.env.SPAM_NETWORK_KEY ?? Buffer.alloc(32, 0x55).toString("base64"),
    SCHEDULING_LINK_KEY: process.env.SCHEDULING_LINK_KEY ?? Buffer.alloc(32, 0x44).toString("base64url"),
    ASSESSMENT_LINK_KEY: process.env.ASSESSMENT_LINK_KEY ?? Buffer.alloc(32, 0x66).toString("base64url"),
    TALENT_SEARCH_CURSOR_KEY: process.env.TALENT_SEARCH_CURSOR_KEY ?? Buffer.alloc(32, 0x33).toString("base64url"),
    // A fixed test-only key (version 1, 32 bytes of 0x5a), so the AI provider settings can store
    // a BYOK key (spec §7.9). It encrypts only the E2E test database's made-up keys.
    SECRETS_ENCRYPTION_KEYS: `1:${Buffer.alloc(32, 0x5a).toString("base64")}`,
    // The Community API answers AI calls from the deterministic fake provider and its committed
    // fixtures (ADR 0005 A5), with no real key: an organization without a stored configuration
    // falls back to it. The Enterprise API has no LLM configuration, so there an organization
    // without one is "not configured".
    // The SSO scenarios' identity provider is a loopback `http` server (spec §9.2.5, P15), which
    // only the Enterprise API reaches.
    // Fast Apply stores the resume (career site spec §7.6). Every API server of a run reads and
    // writes one local directory, so no object storage service is needed.
    STORAGE_BACKEND: "local",
    STORAGE_LOCAL_ROOT: objects,
    STORAGE_SIGNING_KEY: Buffer.alloc(32, 0x3d).toString("base64"),
    ...(privateIssuers ? { SSO_ALLOW_PRIVATE_ISSUERS: "true" } : {}),
    // The talent pool's radius search places postal codes with the committed test table.
    POSTAL_CODES_PATH: join(import.meta.dirname, "../crates/ats-core/src/geo/fixture_postal_codes.tsv"),
    ...(fakeLlm
      ? {
          LLM_PROVIDER: "fake",
          LLM_MODEL: "fake-model",
          LLM_EMBEDDING_MODEL: "fake-embedding",
          LLM_CREDENTIALS_FALLBACK: "env",
        }
      : {}),
  };
}

/**
 * Local (the default): the app shell asks the API's `/readyz` on every load and every app page needs
 * a session, so the scenarios run against a real API on a dedicated test database. The API applies
 * its migrations on start; `e2e/support/global-setup.ts` creates each project's organizations with
 * `bootstrap`.
 *
 * Invitation and password reset emails go to a local Mailpit (`MAILPIT_SMTP_PORT`, read back through
 * `MAILPIT_HTTP_PORT` by `e2e/support/mailpit.ts`), which must be running before the run starts.
 */
function localConfig(): PlaywrightTestConfig<AppOptions> {
  const ports = e2ePorts();
  const { webPort: port, apiPort, boardWriterPort, inspectorPort, enterpriseWebPort, enterpriseApiPort } = ports;
  const baseURL = process.env.PLAYWRIGHT_BASE_URL ?? `http://127.0.0.1:${port}`;
  const communityOrigin = new URL(baseURL).origin;
  const apiOrigin = `http://127.0.0.1:${apiPort}`;
  const enterpriseOrigin = enterpriseAppOrigin();
  const enterpriseApiOrigin = `http://127.0.0.1:${enterpriseApiPort}`;
  if (!process.env.DATABASE_URL) {
    throw new Error("E2E needs DATABASE_URL: a dedicated test database for the API the app shell calls.");
  }
  const smtpPort = process.env.MAILPIT_SMTP_PORT;
  if (!smtpPort || !process.env.MAILPIT_HTTP_PORT) {
    throw new Error(
      "E2E needs MAILPIT_SMTP_PORT and MAILPIT_HTTP_PORT: a local Mailpit for the invitation and password reset emails.",
    );
  }
  const phone = /\/(?:phone-launch|privacy-(?:portal-phone|recorded-requests))\.spec\.ts$/;
  return {
    ...shared,
    projects: [
      ...projects.map((project) => ({ ...project, testIgnore: phone })),
      ...(["ce", "ee"] as const).flatMap((edition) =>
        projects.map((project) => ({
          ...project,
          name: `phone-${edition}-${project.name}`,
          testMatch: phone,
          use: {
            ...project.use,
            baseURL: edition === "ce" ? baseURL : enterpriseOrigin,
            // Traces archive input values and recovery links.
            trace: "off" as const,
          },
        })),
      ),
    ],
    globalSetup: "./e2e/support/global-setup.ts",
    fullyParallel: true,
    reporter: [["list"], ["html", { open: "never" }]],
    use: { ...browser, baseURL, trace: "retain-on-failure" },
    webServer: [
      {
        // The portal erasure journey uses the API log to see when its background link request finishes.
        command:
          "mkdir -p frontend/test-results && exec bash -c 'exec cargo run --locked --quiet -p ats-api --no-default-features --example phone_ce 2> >(tee frontend/test-results/community-api.log >&2)'",
        cwd: "..",
        gracefulShutdown: { signal: "SIGTERM", timeout: 30_000 },
        env: {
          ...apiEnvironment(apiPort, communityOrigin, "ce", smtpPort, { fakeLlm: true }),
          // Screening over the stand-in, with fixed test-only keys.
          WHATSAPP_GRAPH_BASE_URL: `http://127.0.0.1:${inspectorPort}/v21.0`,
          SCREENING_HASH_KEY: Buffer.alloc(32, 0x44).toString("base64"),
          SCREENING_PAGE_TOKEN_KEY: Buffer.alloc(32, 0x55).toString("base64"),
          SCREENING_TURN_DEBOUNCE_SECONDS: "0",
          // Interview scheduling against the calendar stand-in, with its fixed client secret.
          GOOGLE_OAUTH_CLIENT_ID: "e2e-google-client",
          GOOGLE_OAUTH_CLIENT_SECRET: "calendar-mock-client-secret",
          GOOGLE_OAUTH_BASE_URL: calendarMockOrigin(),
          GOOGLE_CALENDAR_BASE_URL: calendarMockOrigin(),
          MICROSOFT_OAUTH_CLIENT_ID: "e2e-microsoft-client",
          MICROSOFT_OAUTH_CLIENT_SECRET: "calendar-mock-client-secret",
          MICROSOFT_LOGIN_BASE_URL: calendarMockOrigin(),
          MICROSOFT_GRAPH_BASE_URL: calendarMockOrigin(),
          RUST_LOG: "info",
          NO_COLOR: "1",
        },
        url: `${apiOrigin}/healthz`,
        timeout: 15 * 60_000,
        reuseExistingServer: false,
        stdout: "pipe",
      },
      {
        // Start after phone_ce publishes its throwaway database and before bootstrap.
        command: "exec cargo run --locked --quiet -p ats-api --no-default-features --example board_writer",
        cwd: "..",
        gracefulShutdown: { signal: "SIGTERM", timeout: 30_000 },
        env: apiEnvironment(boardWriterPort, boardWriterOrigin(), "ce", smtpPort, { fakeLlm: true }),
        url: `${boardWriterOrigin()}/healthz`,
        timeout: 15 * 60_000,
        reuseExistingServer: false,
      },
      {
        // Serves the built static files, so `pnpm --dir frontend build` must run first. The API's
        // paths are forwarded to the API, as a same-origin deployment does (`scripts/api-proxy.ts`).
        command: `node e2e/static-server.ts --port ${port} --host 127.0.0.1 --api-origin ${apiOrigin}`,
        url: baseURL,
        reuseExistingServer: false,
        stdout: "pipe",
      },
      {
        // Each edition owns a throwaway database, queues and recording directory.
        command: "exec cargo run --locked --quiet -p ats-ee --features enterprise --example phone_ee",
        cwd: "..",
        gracefulShutdown: { signal: "SIGTERM", timeout: 30_000 },
        env: {
          ...apiEnvironment(enterpriseApiPort, enterpriseOrigin, "ee", smtpPort, { privateIssuers: true }),
          // Signed with the committed test key, which only test servers trust.
          VEYTOR_LICENSE_KEY: E2E_LICENSE_KEY,
        },
        url: `${enterpriseApiOrigin}/healthz`,
        timeout: 15 * 60_000,
        reuseExistingServer: false,
        stdout: "pipe",
      },
      {
        // The same built app, served with the Enterprise API behind it.
        command: `node e2e/static-server.ts --port ${enterpriseWebPort} --host 127.0.0.1 --api-origin ${enterpriseApiOrigin}`,
        url: enterpriseOrigin,
        reuseExistingServer: false,
        stdout: "pipe",
      },
      {
        // Stands in for the calendar provider: consent, free/busy, and events.
        command: "exec cargo run --locked --quiet -p ats-calendar-mock --features bin",
        cwd: "..",
        env: { CALENDAR_MOCK_PORT: String(ports.calendarMockPort) },
        port: ports.calendarMockPort,
        timeout: 15 * 60_000,
        reuseExistingServer: false,
      },
      {
        // Stands in for the WhatsApp Cloud API, and signs the candidate's replies to the API.
        command: "exec cargo run --locked --quiet -p ats-channel-inspector --features bin",
        cwd: "..",
        env: {
          ...inspectorEnvironment,
          INSPECTOR_PORT: String(inspectorPort),
          INSPECTOR_VEYTOR_URL: apiOrigin,
        },
        port: inspectorPort,
        timeout: 15 * 60_000,
        reuseExistingServer: false,
      },
    ],
  };
}

/**
 * Remote (`e2e/support/target.ts`): an app that is already deployed, such as staging. No server, no
 * `bootstrap`, no database: one existing account signs in. Only the scenarios tagged `@remote` run,
 * and they never fail a sign-in, so the account is never locked. One worker keeps the projects'
 * sign-ins one after another. No trace is recorded and no HTML report is written, because both
 * store `fill()` values in archives; the secret scan fails the run if the password reaches any
 * output it writes.
 */
function remoteConfig(baseURL: string): PlaywrightTestConfig<AppOptions> {
  return {
    ...shared,
    testMatch: "sign-in.spec.ts",
    grep: new RegExp(REMOTE_TAG),
    fullyParallel: false,
    workers: 1,
    reporter: [
      ["list"],
      ["json", { outputFile: "test-results/remote-report.json" }],
      ["./e2e/support/secret-scan-reporter.ts", { variable: REMOTE_VARIABLES.password }],
    ],
    use: { ...browser, baseURL, trace: "off", screenshot: "off" },
  };
}

export default defineConfig<AppOptions>(target.kind === "remote" ? remoteConfig(target.baseURL) : localConfig());
