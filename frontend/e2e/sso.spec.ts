/**
 * Single sign-on in the app (multi-tenant workspaces spec §9.2, §11 S11b), against the real API
 * through the one-origin static server and a local test identity provider (`support/oidc-provider.ts`,
 * the `oidc-provider` package on a loopback port, started by the global setup). The restore test holds the first provider navigation on the current document.
 *
 * - The Enterprise scenarios run against the Enterprise API (`support/editions.ts`), in an
 *   organization of their own per project (`ssoAccountFor`): the configuration belongs to the
 *   organization, so they run one after another.
 * - The Community scenarios run in the default Community run: no SSO action, no navigation entry,
 *   and a notice at `/settings/sso` that never calls the configuration API.
 *
 * Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import { type Page, request } from "@playwright/test";

import { ssoAccountFor } from "./support/accounts";
import { type AppDriver, test as appTest, expect } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { enterpriseAppOrigin, identityProviderOrigin } from "./support/editions";
import { loseAnswer } from "./support/lost-answer";
import { SSO_CLIENT } from "./support/oidc-provider";
import { type CreatedUser, OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

function api(app: AppDriver, path: string): string {
  return new URL(path, app.monitor.apiBase).toString();
}

const SSO_ERRORS = ["cancelled", "expired", "no_account", "failed"] as const;

/** The organization's allowed email domain: the one the E2E users' addresses are in. */
function domainOf(app: AppDriver): string {
  return `${app.account.organizationSlug}.example.com`;
}

/** An address in the allowed domain that belongs to no user. */
function ghostEmail(app: AppDriver): string {
  return `ghost-${randomUUID().slice(0, 8)}@${domainOf(app)}`;
}

/** Removes the organization's configuration through the API (idempotent), as the owner. */
async function removeConfiguration(app: AppDriver): Promise<void> {
  const origin = app.monitor.appOrigin;
  const context = await request.newContext({ baseURL: origin, extraHTTPHeaders: { Origin: origin } });
  try {
    const { organizationSlug, email, password } = app.account;
    const signedIn = await context.post("/v1/auth/sessions", {
      data: { organization_slug: organizationSlug, email, password },
    });
    expect(signedIn.status(), "owner sign-in through the API").toBe(200);
    expect((await context.delete("/v1/sso/oidc")).status(), "remove the configuration").toBe(204);
  } finally {
    await context.dispose();
  }
}

/** Saves the test provider's configuration through the API, as the owner. */
async function saveConfiguration(app: AppDriver, { enabled = true } = {}): Promise<void> {
  const origin = app.monitor.appOrigin;
  const context = await request.newContext({ baseURL: origin, extraHTTPHeaders: { Origin: origin } });
  try {
    const { organizationSlug, email, password } = app.account;
    const signedIn = await context.post("/v1/auth/sessions", {
      data: { organization_slug: organizationSlug, email, password },
    });
    expect(signedIn.status(), "owner sign-in through the API").toBe(200);
    const saved = await context.put("/v1/sso/oidc", {
      data: {
        issuer: identityProviderOrigin(),
        client_id: SSO_CLIENT.id,
        client_secret: SSO_CLIENT.secret,
        allowed_email_domains: [domainOf(app)],
        enabled,
      },
    });
    expect(saved.status(), "save the configuration").toBe(200);
  } finally {
    await context.dispose();
  }
}

/** The colleague: a second owner session that reads and replaces the configuration. */
async function colleagueConfiguration(app: AppDriver) {
  const colleague = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
  return {
    read: () => colleague.read<Record<string, unknown>>("/v1/sso/oidc"),
    save: (change: Record<string, unknown>) =>
      colleague.write("put", "/v1/sso/oidc", {
        issuer: identityProviderOrigin(),
        client_id: SSO_CLIENT.id,
        allowed_email_domains: [domainOf(app)],
        enabled: true,
        ...change,
      }),
    dispose: () => colleague.dispose(),
  };
}

/** An owner of the SSO organization, with the configuration for the test provider and a recruiter. */
async function arrange(app: AppDriver): Promise<CreatedUser> {
  await saveConfiguration(app);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
  try {
    const unit = await owner.createUnit(`SSO ${randomUUID().slice(0, 8)}`);
    return await owner.createUser("sso-recruiter", "member", [{ business_unit_id: unit, role: "recruiter" }]);
  } finally {
    await owner.dispose();
  }
}

/** Fills organization and email on the sign-in page and clicks "Sign in with SSO". */
async function startSso(app: AppDriver, email: string): Promise<void> {
  const { page } = app;
  await page.getByTestId("field-organization").fill(app.account.organizationSlug);
  await page.getByTestId("field-email").fill(email);
  await page.getByTestId("sso-sign-in").click();
}

/** The test identity provider's login page. */
async function expectProviderLogin(page: Page): Promise<void> {
  await page.waitForURL(`${identityProviderOrigin()}/interaction/**`);
  await expect(page.getByTestId("idp-form")).toBeVisible();
}

/** The message the sign-in page shows for an SSO result, and no `sso_error` left in the address. */
async function expectSsoResult(app: AppDriver, result: (typeof SSO_ERRORS)[number]): Promise<void> {
  const { page } = app;
  await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
  await expect(page.getByTestId("sso-result")).toHaveText(app.t(`auth.signIn.sso.results.${result}`));
  await expect.poll(() => new URL(page.url()).searchParams.has("sso_error")).toBe(false);
  expect(new URL(page.url()).pathname).toBe("/auth/sign-in");
}

/** A read of the configuration that the page starts by itself, as after a minute in the background. */
async function backgroundRead(page: Page, url: string): Promise<void> {
  await page.clock.fastForward("01:00");
  const read = page.waitForResponse((response) => response.url() === url);
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await read;
}

/**
 * Lets the server take the next `PUT` to `url` and store it, then drops the answer. With `offline`,
 * the connection is gone from then on, so the page cannot read what is stored.
 */
async function loseNextAnswer(app: AppDriver, url: string, { offline = false } = {}): Promise<void> {
  let lost = false;
  app.monitor.expectFailedRequest(url);
  await app.page.route(url, async (route) => {
    if (lost || route.request().method() !== "PUT") {
      await route.fallback();
      return;
    }
    lost = true;
    const response = await route.fetch();
    expect(response.ok(), "the server stored the write").toBe(true);
    if (offline) {
      await app.page.context().setOffline(true);
    }
    await route.abort();
  });
}

const enterpriseTest = appTest.extend({
  // biome-ignore lint/correctness/noEmptyPattern: Playwright requires a destructured fixture parameter.
  account: async ({}, use, testInfo) => {
    await use(ssoAccountFor(testInfo.project.name));
  },
});

enterpriseTest.describe("Single sign-on (Enterprise)", () => {
  enterpriseTest.use({ baseURL: enterpriseAppOrigin() });
  // One configuration per organization: the scenarios must not change it at the same time.
  enterpriseTest.describe.configure({ mode: "serial" });

  enterpriseTest(
    "an owner configures SSO for the test provider; after a reload the page shows the secret set and never the secret",
    async ({ app, page }, testInfo) => {
      enterpriseTest.setTimeout(180_000);
      const configUrl = api(app, "v1/sso/oidc");
      const secret = `e2e-secret-${randomUUID()}`;
      const answers: Promise<string>[] = [];
      page.on("response", (response) => {
        if (response.url() === configUrl) {
          answers.push(response.text().catch(() => ""));
        }
      });
      const consoleLines: string[] = [];
      page.on("console", (message) => consoleLines.push(message.text()));

      await removeConfiguration(app);
      // No configuration yet: the API answers `404`, which the page reads as "not configured".
      app.monitor.expectErrorResponse({ url: configUrl, status: 404 });
      await app.open("/settings/sso");
      const root = page.getByTestId("page-settings-sso");
      await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.settingsSso"));
      await expect(page.getByTestId("nav-settings-sso")).toHaveAttribute("aria-current", "page");
      await expect(page.getByTestId("sso-empty")).toHaveText(app.t("settings.sso.status.emptyHint"));
      await expect(page.getByTestId("sso-secret-status")).toHaveAttribute("data-secret-set", "false");
      await expect(page.getByTestId("sso-remove")).toHaveCount(0);
      await expect(page.getByTestId("sso-redirect-uri")).toHaveValue(`${app.monitor.appOrigin}/v1/auth/sso/callback`);
      await expect(page.getByTestId("field-client-secret")).toHaveAttribute("data-secret-required", "true");
      await app.expectGlobalCriteria("nav.settingsSso", { apiRequests: [configUrl] });
      await screenshot(page, `sso-settings-empty-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      await enterpriseTest.step("the browser checks presence before it calls the API", async () => {
        await page.getByTestId("sso-save").click();
        await expect(page.getByTestId("field-issuer-error")).toHaveText(
          app.t("settings.sso.validation.issuerRequired"),
        );
        await expect(page.getByTestId("field-client-id-error")).toHaveText(
          app.t("settings.sso.validation.clientIdRequired"),
        );
        await expect(page.getByTestId("field-domain-error")).toHaveText(
          app.t("errors.fields.allowed_email_domains.required"),
        );
      });

      await enterpriseTest.step(
        "allowed domains are added, refused when they are not domains, and removed",
        async () => {
          await page.getByTestId("field-domain").fill("not a domain");
          await page.getByTestId("sso-domain-add").click();
          await expect(page.getByTestId("field-domain-error")).toHaveText(
            app.t("errors.fields.allowed_email_domains.invalid"),
          );
          await page.getByTestId("field-domain").fill("Spare.Example.COM");
          await page.getByTestId("sso-domain-add").click();
          await expect(page.getByTestId("sso-domain-spare.example.com")).toBeVisible();
          const remove = page.getByTestId("sso-domain-remove-spare.example.com");
          const viewport = page.viewportSize();
          for (const width of [1440, 1024, 768, 390]) {
            await page.setViewportSize({ width, height: 900 });
            await expect(remove).toHaveCSS("width", "32px");
            await expect(remove).toHaveCSS("height", "32px");
            await screenshot(page, `sso-domain-${width}-${testInfo.project.name}.png`, (name) =>
              testInfo.outputPath(name),
            );
          }
          if (viewport) await page.setViewportSize(viewport);
          await remove.click();
          await expect(page.getByTestId("sso-domain-spare.example.com")).toHaveCount(0);
          await page.getByTestId("field-domain").fill(domainOf(app));
          await page.getByTestId("field-domain").press("Enter");
          await expect(page.getByTestId(`sso-domain-${domainOf(app)}`)).toBeVisible();
        },
      );

      await page.getByTestId("field-issuer").fill(identityProviderOrigin());
      await page.getByTestId("field-client-id").fill(SSO_CLIENT.id);

      await enterpriseTest.step("a first save needs the secret", async () => {
        await page.getByTestId("sso-save").click();
        await expect(page.getByTestId("field-client-secret-error")).toHaveText(
          app.t("errors.fields.client_secret.required"),
        );
        await expect(page.getByTestId("field-client-secret")).toBeFocused();
      });

      await enterpriseTest.step("a server error shows on its field, translated", async () => {
        await page.getByTestId("field-issuer").fill("http://127.0.0.1:1");
        await page.getByTestId("field-client-secret").fill(secret);
        app.monitor.expectErrorResponse({ url: configUrl, status: 422 });
        await page.getByTestId("sso-save").click();
        await expect(page.getByTestId("field-issuer-error")).toHaveText(app.t("errors.fields.issuer.unreachable"));
        await expect(page.getByTestId("sso-secret-status")).toHaveAttribute("data-secret-set", "false");
        await screenshot(page, `sso-settings-error-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      await enterpriseTest.step("the save stores the configuration and empties the secret field at once", async () => {
        await page.getByTestId("field-issuer").fill(identityProviderOrigin());
        const answer = page.waitForResponse(
          (response) => response.url() === configUrl && response.request().method() === "PUT",
        );
        await page.getByTestId("sso-save").click();
        const saved = await answer;
        expect(saved.status()).toBe(200);
        expect(saved.request().postDataJSON()).toEqual({
          issuer: identityProviderOrigin(),
          client_id: SSO_CLIENT.id,
          client_secret: secret,
          allowed_email_domains: [domainOf(app)],
          enabled: true,
          expected_version: null,
        });
        await expect(page.getByTestId("sso-outcome")).toHaveText(app.t("settings.sso.status.saved"));
        await expect(page.getByTestId("sso-secret-status")).toHaveText(app.t("settings.sso.status.secretSet"));
        await expect(page.getByTestId("sso-enabled-status")).toHaveAttribute("data-enabled", "true");
        await expect(page.getByTestId("field-client-secret")).toHaveValue("");
        await expect(page.getByTestId("field-client-secret")).toHaveAttribute("data-secret-required", "false");
      });

      await enterpriseTest.step("after a reload: the stored values and 'secret set', never the secret", async () => {
        await page.reload();
        await expect(page.getByTestId("sso-secret-status")).toHaveText(app.t("settings.sso.status.secretSet"));
        await expect(page.getByTestId("field-issuer")).toHaveValue(identityProviderOrigin());
        await expect(page.getByTestId("field-client-id")).toHaveValue(SSO_CLIENT.id);
        await expect(page.getByTestId(`sso-domain-${domainOf(app)}`)).toBeVisible();
        await expect(page.getByTestId("field-client-secret")).toHaveValue("");
        expect(await page.content(), "the page").not.toContain(secret);
        for (const body of await Promise.all(answers)) {
          expect(body, "an answer of the configuration endpoint").not.toContain(secret);
        }
        expect(
          consoleLines.filter((line) => line.includes(secret)),
          "console lines with the secret",
        ).toEqual([]);
        await screenshot(page, `sso-settings-saved-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      await enterpriseTest.step("changing the client ID asks for the secret again and says why (P12)", async () => {
        await expect(page.getByTestId("sso-identity-notice")).toHaveCount(0);
        await page.getByTestId("field-client-id").fill(`${SSO_CLIENT.id}-other`);
        await expect(page.getByTestId("sso-identity-notice")).toHaveText(app.t("settings.sso.form.identityChanged"));
        await expect(page.getByTestId("field-client-secret")).toHaveAttribute("data-secret-required", "true");
        await page.getByTestId("sso-save").click();
        await expect(page.getByTestId("field-client-secret-error")).toHaveText(
          app.t("errors.fields.client_secret.required"),
        );
        await page.getByTestId("field-client-id").fill(SSO_CLIENT.id);
        await expect(page.getByTestId("sso-identity-notice")).toHaveCount(0);
      });

      await enterpriseTest.step("changing the issuer asks for the secret again and says why (P12)", async () => {
        await expect(page.getByTestId("sso-identity-notice")).toHaveCount(0);
        await page.getByTestId("field-issuer").fill(`${identityProviderOrigin()}/other`);
        await expect(page.getByTestId("sso-identity-notice")).toHaveText(app.t("settings.sso.form.identityChanged"));
        await expect(page.getByTestId("field-client-secret")).toHaveAttribute("data-secret-required", "true");
        await page.getByTestId("sso-save").click();
        await expect(page.getByTestId("field-client-secret-error")).toHaveText(
          app.t("errors.fields.client_secret.required"),
        );
        await page.getByTestId("field-issuer").fill(identityProviderOrigin());
        await expect(page.getByTestId("sso-identity-notice")).toHaveCount(0);
      });

      await enterpriseTest.step("turning SSO off keeps the stored secret", async () => {
        await page.getByTestId("field-enabled").click();
        const answer = page.waitForResponse(
          (response) => response.url() === configUrl && response.request().method() === "PUT",
        );
        await page.getByTestId("sso-save").click();
        const saved = await answer;
        expect(saved.status()).toBe(200);
        expect(saved.request().postDataJSON()).not.toHaveProperty("client_secret");
        await expect(page.getByTestId("sso-enabled-status")).toHaveAttribute("data-enabled", "false");
        await expect(page.getByTestId("sso-secret-status")).toHaveAttribute("data-secret-set", "true");
        await page.getByTestId("field-enabled").scrollIntoViewIfNeeded();
        await page
          .getByTestId("field-enabled")
          .screenshot({ path: testInfo.outputPath(`sso-switch-off-${app.theme}-${testInfo.project.name}.png`) });
      });
    },
  );

  enterpriseTest("only an owner sees the SSO page; an admin gets the 403 page", async ({ app, page }) => {
    await saveConfiguration(app);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
    const admin = await owner.createUser("sso-admin", "admin");
    await owner.dispose();
    await signInAs(page, app.monitor.appOrigin, admin);
    app.signedIn();
    await app.open("/settings/team");
    await expect(page.getByTestId("settings-subnav")).toBeVisible();
    await expect(page.getByTestId("nav-settings-sso")).toHaveCount(0);
    await page.goto("/settings/sso");
    await expect(page.getByTestId("forbidden-page")).toBeVisible();
    await expect(page.getByTestId("page-settings-sso")).toHaveCount(0);
    // The configuration API is never called for a page the user may not open.
    expect(app.monitor.apiRequests()).not.toContain(api(app, "v1/sso/oidc"));
  });

  enterpriseTest(
    "the sign-in page offers SSO, and an email outside the allowed domains stays in the app",
    async ({ app, page }, testInfo) => {
      await saveConfiguration(app);
      await useOwnClientAddress(page);
      const startUrl = api(app, "v1/auth/sso/start");
      await app.open("/auth/sign-in", { layout: "auth" });
      const action = page.getByTestId("sso-sign-in");
      await expect(action).toHaveText(app.t("auth.signIn.sso.action"));
      await app.expectGlobalCriteria("auth.signIn.title");
      await screenshot(page, `sso-sign-in-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      await enterpriseTest.step("it needs the organization and the email, not the password", async () => {
        const requestsBefore = app.monitor.requests.length;
        await action.click();
        await expect(page.getByTestId("field-organization-error")).toHaveText(
          app.t("auth.validation.organizationRequired"),
        );
        await expect(page.getByTestId("field-email-error")).toHaveText(app.t("auth.validation.emailRequired"));
        await expect(page.getByTestId("field-password-error")).toHaveCount(0);
        expect(app.monitor.requests.slice(requestsBefore), "requests on an invalid start").toEqual([]);
      });

      for (const [status, key] of [
        [502, "auth.signIn.sso.errors.providerUnavailable"],
        [429, "auth.signIn.errors.rateLimitedLater"],
      ] as const) {
        app.monitor.expectErrorResponse({ url: startUrl, status });
        await page.route(startUrl, (route) => route.fulfill({ status, json: { status, title: "SSO start failed" } }), {
          times: 1,
        });
        await startSso(app, app.account.email);
        await expect(page.getByTestId("auth-error")).toHaveText(app.t(key));
        await expect(action).toBeEnabled();
      }

      await enterpriseTest.step("an email outside the allowed domains gets the not-available message", async () => {
        app.monitor.expectErrorResponse({ url: startUrl, status: 400 });
        const answer = page.waitForResponse((response) => response.url() === startUrl);
        await startSso(app, `someone@elsewhere-${randomUUID().slice(0, 8)}.example.org`);
        expect((await answer).status()).toBe(400);
        await expect(page.getByTestId("auth-error")).toHaveText(app.t("auth.signIn.sso.errors.notAvailable"));
        await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
        expect(new URL(page.url()).origin).toBe(app.monitor.appOrigin);
        await screenshot(page, `sso-not-available-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });
    },
  );

  enterpriseTest(
    "a recruiter of the organization signs in with SSO, lands on the Overview, and signs out",
    async ({ app, page }, testInfo) => {
      enterpriseTest.setTimeout(180_000);
      const recruiter = await arrange(app);
      await useOwnClientAddress(page);
      const startUrl = api(app, "v1/auth/sso/start");
      await app.open("/auth/sign-in", { layout: "auth" });
      await expect(page.getByTestId("sso-sign-in")).toBeVisible();

      const started = page.waitForRequest((request) => request.url() === startUrl);
      await startSso(app, recruiter.email);
      expect((await started).postDataJSON()).toEqual({
        organization_slug: app.account.organizationSlug,
        email: recruiter.email,
      });
      await expectProviderLogin(page);
      await expect(page.getByTestId("idp-email")).toHaveValue(recruiter.email);
      await screenshot(page, `sso-provider-login-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      await page.getByTestId("idp-sign-in").click();

      app.signedIn();
      await expect(page).toHaveURL(`${app.monitor.appOrigin}/`);
      await expect(page.getByTestId("page-overview")).toBeVisible();
      await expect(page.getByTestId("user-menu-name")).toBeHidden();
      await page.getByTestId("user-menu").click();
      await expect(page.getByTestId("user-menu-email")).toHaveText(recruiter.email);
      await expect(page.getByTestId("user-menu-organization")).toHaveText(app.account.organizationName ?? "");
      await screenshot(page, `sso-signed-in-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      await page.getByTestId("sign-out").click();
      app.signedOut();
      await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
      await expect(page.getByTestId("user-menu")).toHaveCount(0);
      await expect(page.getByTestId("field-organization")).toHaveValue(app.account.organizationSlug);
    },
  );

  enterpriseTest("a restored sign-in page can restart SSO without an invalid redirect", async ({ app, page }) => {
    enterpriseTest.setTimeout(180_000);
    const recruiter = await arrange(app);
    await useOwnClientAddress(page);
    await app.open("/auth/sign-in?redirect=%2Fjobs%3Fq%3Da%5Cb", { layout: "auth" });
    const startUrl = api(app, "v1/auth/sso/start");
    const button = page.getByTestId("sso-sign-in");
    // The real start succeeds. A 204 on the first navigation preserves the
    // document and mutation state even in browsers that disable bfcache.
    await page.route(`${identityProviderOrigin()}/**`, (route) => route.fulfill({ status: 204 }), { times: 1 });
    const navigation = page.waitForResponse(
      (response) => new URL(response.url()).origin === identityProviderOrigin() && response.status() === 204,
    );
    const first = page.waitForRequest((request) => request.url() === startUrl);
    await startSso(app, recruiter.email);
    expect((await first).postDataJSON()).not.toHaveProperty("redirect");
    await navigation;
    await expect(button).toBeDisabled();
    await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })));
    await expect(button).toBeEnabled();
    const second = page.waitForRequest((request) => request.url() === startUrl);
    await button.click();
    expect((await second).postDataJSON()).not.toHaveProperty("redirect");
    await expectProviderLogin(page);
  });

  enterpriseTest(
    "the redirect of the sign-in page is passed on and opened after an SSO sign-in",
    async ({ app, page }) => {
      enterpriseTest.setTimeout(180_000);
      const recruiter = await arrange(app);
      await useOwnClientAddress(page);
      const startUrl = api(app, "v1/auth/sso/start");
      await app.open("/auth/sign-in?redirect=%2Fpipeline", { layout: "auth" });
      const started = page.waitForRequest((request) => request.url() === startUrl);
      await startSso(app, recruiter.email);
      expect((await started).postDataJSON()).toMatchObject({ redirect: "/pipeline" });
      await expectProviderLogin(page);
      await page.getByTestId("idp-sign-in").click();
      app.signedIn();
      await expect(page).toHaveURL(`${app.monitor.appOrigin}/pipeline`);
      await expect(page.getByTestId("page-pipeline")).toBeVisible();
    },
  );

  enterpriseTest(
    "an identity with no account in the organization returns to sign-in with the no-account message",
    async ({ app, page }) => {
      enterpriseTest.setTimeout(180_000);
      await arrange(app);
      await useOwnClientAddress(page);
      await app.open("/auth/sign-in", { layout: "auth" });
      await startSso(app, ghostEmail(app));
      await expectProviderLogin(page);
      await page.getByTestId("idp-sign-in").click();
      await expectSsoResult(app, "no_account");
      await expect(page.getByTestId("user-menu")).toHaveCount(0);
      // The message shows once: after a reload it is gone.
      await page.reload();
      await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
      await expect(page.getByTestId("sso-result")).toHaveCount(0);
    },
  );

  enterpriseTest("cancelling at the provider returns to sign-in with the cancelled message", async ({ app, page }) => {
    enterpriseTest.setTimeout(180_000);
    const recruiter = await arrange(app);
    await useOwnClientAddress(page);
    await app.open("/auth/sign-in", { layout: "auth" });
    await startSso(app, recruiter.email);
    await expectProviderLogin(page);
    await page.getByTestId("idp-cancel").click();
    await expectSsoResult(app, "cancelled");
    await expect(page.getByTestId("user-menu")).toHaveCount(0);
  });

  enterpriseTest(
    "each result of the callback shows its translated message once and leaves the address clean",
    async ({ app, page }, testInfo) => {
      await useOwnClientAddress(page);
      for (const result of SSO_ERRORS) {
        await app.open(`/auth/sign-in?sso_error=${result}`, { layout: "auth" });
        await expectSsoResult(app, result);
      }
      // An unknown result is ignored.
      await app.open("/auth/sign-in?sso_error=unknown", { layout: "auth" });
      await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
      await expect(page.getByTestId("sso-result")).toHaveCount(0);

      await app.open("/auth/sign-in?sso_error=no_account", { layout: "auth" });
      await expectSsoResult(app, "no_account");
      await app.expectGlobalCriteria("auth.signIn.title");
      await screenshot(page, `sso-result-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    },
  );

  enterpriseTest(
    "an out-of-date save is refused and keeps only what the person changed",
    async ({ app, page }, testInfo) => {
      await saveConfiguration(app);
      const url = api(app, "v1/sso/oidc");
      const colleague = await colleagueConfiguration(app);
      const notice = page.getByTestId("sso-save-notice");
      const save = async () => {
        const answer = page.waitForResponse((r) => r.url() === url && r.request().method() === "PUT");
        await page.getByTestId("sso-save").click();
        return answer;
      };
      try {
        const started = (await colleague.read()).version;
        await page.clock.install();
        await app.open("/settings/sso");
        await expect(page.getByTestId("field-client-id")).toHaveValue(SSO_CLIENT.id);

        // The person replaces only the secret; the colleague pauses SSO and adds a domain.
        const typed = `e2e-secret-${randomUUID()}`;
        await page.getByTestId("field-client-secret").fill(typed);
        await colleague.save({ allowed_email_domains: [domainOf(app), "theirs.example.com"], enabled: false });
        await backgroundRead(page, url);
        app.monitor.expectErrorResponse({ url, status: 409 });
        const refused = await save();
        expect(refused.status()).toBe(409);
        expect(refused.request().postDataJSON()).toMatchObject({ expected_version: started });
        await expect(notice).toHaveText(app.t("settings.sso.notice.changed"));
        await expect(page.getByTestId("sso-domain-theirs.example.com")).toBeVisible();
        await expect(page.getByTestId("field-enabled")).not.toBeChecked();
        await expect(page.getByTestId("field-client-secret")).toHaveValue(typed);
        await screenshot(page, `sso-changed-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
        expect((await save()).status()).toBe(200);
        expect(await colleague.read()).toMatchObject({
          enabled: false,
          allowed_email_domains: expect.arrayContaining(["theirs.example.com"]),
        });

        // A typed secret never follows a configuration that moved to another client.
        await page.getByTestId("field-client-secret").fill(typed);
        await colleague.save({ client_id: "another-client", client_secret: "another-secret" });
        app.monitor.expectErrorResponse({ url, status: 409 });
        expect((await save()).status()).toBe(409);
        await expect(notice).toContainText(app.t("settings.sso.notice.secretCleared"));
        await expect(page.getByTestId("field-client-secret")).toHaveValue("");
        await expect(page.getByTestId("field-client-id")).toHaveValue("another-client");
      } finally {
        await colleague.dispose();
      }
    },
  );

  enterpriseTest(
    "after a background read, a save over a changed client is still sent and refused as out of date",
    async ({ app, page }) => {
      await saveConfiguration(app);
      const url = api(app, "v1/sso/oidc");
      const colleague = await colleagueConfiguration(app);
      try {
        const started = (await colleague.read()).version;
        await page.clock.install();
        await app.open("/settings/sso");
        await expect(page.getByTestId("field-client-id")).toHaveValue(SSO_CLIENT.id);
        await page.getByTestId("field-enabled").click();
        await colleague.save({ client_id: "another-client", client_secret: "another-secret" });
        await backgroundRead(page, url);

        // The edit still is for the client it started from, so no secret is asked for.
        await expect(page.getByTestId("field-client-secret")).toHaveAttribute("data-secret-required", "false");
        await expect(page.getByTestId("sso-identity-notice")).toHaveCount(0);
        app.monitor.expectErrorResponse({ url, status: 409 });
        const answer = page.waitForResponse((r) => r.url() === url && r.request().method() === "PUT");
        await page.getByTestId("sso-save").click();
        const refused = await answer;
        expect(refused.status()).toBe(409);
        expect(refused.request().postDataJSON()).toMatchObject({ expected_version: started });
        await expect(page.getByTestId("sso-save-notice")).toHaveText(app.t("settings.sso.notice.changed"));
        await expect(page.getByTestId("field-enabled")).not.toBeChecked();
        await expect(page.getByTestId("field-client-id")).toHaveValue("another-client");
      } finally {
        await colleague.dispose();
      }
    },
  );

  enterpriseTest(
    "a save whose connection drops is reported as unconfirmed, also while offline",
    async ({ app, page }) => {
      await saveConfiguration(app);
      const url = api(app, "v1/sso/oidc");
      await app.open("/settings/sso");
      await expect(page.getByTestId("field-client-id")).toHaveValue(SSO_CLIENT.id);
      await page.getByTestId("field-client-secret").fill(`e2e-secret-${randomUUID()}`);
      await page.getByTestId("field-enabled").click();
      await loseNextAnswer(app, url, { offline: true });
      try {
        await page.getByTestId("sso-save").click();
        await expect(page.getByTestId("sso-save-notice")).toContainText(app.t("settings.sso.notice.unconfirmedUnread"));
        // The notice asks for the secret again, so the field must not still hold it.
        await expect(page.getByTestId("sso-save-notice")).toContainText(app.t("settings.sso.notice.secretUnchecked"));
        await expect(page.getByTestId("field-client-secret")).toHaveValue("");
        await expect(page.getByTestId("sso-save")).toBeEnabled();
        await expect(page.getByTestId("field-enabled")).not.toBeChecked();
      } finally {
        await page.context().setOffline(false);
      }
    },
  );

  enterpriseTest(
    "a save whose answer is lost is reported as unconfirmed, with what is stored",
    async ({ app, page }, testInfo) => {
      await saveConfiguration(app);
      const url = api(app, "v1/sso/oidc");
      await app.open("/settings/sso");
      await expect(page.getByTestId("field-client-id")).toHaveValue(SSO_CLIENT.id);
      await page.getByTestId("field-client-secret").fill(`e2e-secret-${randomUUID()}`);
      await page.getByTestId("field-enabled").click();
      await loseNextAnswer(app, url);
      await page.getByTestId("sso-save").click();

      const notice = page.getByTestId("sso-save-notice");
      await expect(notice).toContainText(app.t("settings.sso.notice.unconfirmed"));
      await expect(notice).toContainText(app.t("settings.sso.notice.secretUnchecked"));
      await expect(page.getByTestId("sso-outcome")).toHaveCount(0);
      await expect(page.getByTestId("sso-form-error")).toHaveCount(0);
      await expect(page.getByTestId("sso-enabled-status")).toHaveAttribute("data-enabled", "false");
      await expect(page.getByTestId("field-client-secret")).toHaveValue("");
      await screenshot(page, `sso-unconfirmed-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    },
  );

  enterpriseTest("removing the configuration asks for confirmation", async ({ app, page }, testInfo) => {
    await saveConfiguration(app);
    const configUrl = api(app, "v1/sso/oidc");
    await app.open("/settings/sso");
    await expect(page.getByTestId("sso-secret-status")).toHaveAttribute("data-secret-set", "true");

    await page.getByTestId("sso-remove").click();
    await expect(page.getByTestId("sso-remove-dialog")).toBeVisible();
    await screenshot(page, `sso-remove-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    await page.getByTestId("sso-remove-cancel").click();
    await expect(page.getByTestId("sso-remove-dialog")).toHaveCount(0);
    await expect(page.getByTestId("sso-secret-status")).toHaveAttribute("data-secret-set", "true");

    await page.getByTestId("sso-remove").click();
    const answer = page.waitForResponse(
      (response) => response.url() === configUrl && response.request().method() === "DELETE",
    );
    app.monitor.expectFailedRequest(configUrl);
    await loseAnswer(page, {
      url: configUrl,
      method: "DELETE",
      act: () => page.getByTestId("sso-remove-confirm").click(),
      message: page.getByTestId("sso-remove-error"),
      text: app.t("errors.unconfirmed"),
    });
    await page.getByTestId("sso-remove-confirm").click();
    expect((await answer).status()).toBe(204);
    await expect(page.getByTestId("sso-outcome")).toHaveText(app.t("settings.sso.status.removed"));
    await expect(page.getByTestId("sso-empty")).toBeVisible();
    await expect(page.getByTestId("field-issuer")).toHaveValue("");
  });
});

appTest.describe("Single sign-on (Community)", () => {
  appTest("the sign-in page has no SSO action", async ({ app, page }) => {
    const edition = page.waitForResponse((response) => response.url() === api(app, "v1/edition"));
    await app.open("/auth/sign-in", { layout: "auth" });
    expect((await (await edition).json()) as { edition: string }).toEqual({ edition: "community" });
    await expect(page.getByTestId("auth-submit")).toBeVisible();
    await expect(page.getByTestId("sso-sign-in")).toHaveCount(0);
    await app.expectGlobalCriteria("auth.signIn.title");
  });

  appTest(
    "settings navigation has no SSO entry, and /settings/sso shows the Enterprise notice without calling the API",
    async ({ app, page }, testInfo) => {
      const configUrl = api(app, "v1/sso/oidc");
      await app.open("/settings/team");
      await expect(page.getByTestId("settings-subnav")).toBeVisible();
      await expect(page.getByTestId("nav-settings-team")).toBeVisible();
      await expect(page.getByTestId("nav-settings-sso")).toHaveCount(0);

      await page.goto("/settings/sso");
      const notice = page.getByTestId("sso-enterprise-notice");
      await expect(notice).toBeVisible();
      await expect(notice).toContainText(app.t("settings.sso.enterprise.title"));
      await expect(notice).toContainText(app.t("settings.sso.enterprise.description"));
      await expect(page.getByTestId("sso-form")).toHaveCount(0);
      await app.expectGlobalCriteria("nav.settingsSso", {
        apiRequests: [api(app, "v1/users"), api(app, "v1/invitations")],
      });
      expect(app.monitor.apiRequests(), "the configuration API is never called").not.toContain(configUrl);
      await screenshot(page, `sso-community-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    },
  );
});
