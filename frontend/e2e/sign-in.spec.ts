/**
 * Sign-in and sign-out in the app (multi-tenant workspaces spec §11 S2), against the real API
 * through the one-origin static server. Each project signs in to its own organization, created by
 * the API's `bootstrap` command (`support/global-setup.ts`). Runs in every project: `en-US` and
 * `pt-BR`, Light and Dark.
 *
 * The scenario tagged `@remote` also runs against a deployed app, such as staging (spec §11 S2s,
 * `support/target.ts`). It signs in only with the right password, and no assertion of it may print
 * the password: a failing one would put it in the run's output.
 */
import {
  type Frame,
  type Locator,
  type Page,
  type Request,
  type Response,
  type Route,
  request,
} from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { candidatesListRequests } from "./support/candidates";
import { createActiveUnit } from "./support/career-journey";
import { jobsListRequests } from "./support/jobs-list";
import { overviewRequests } from "./support/overview";
import { endSessionThroughApi } from "./support/session";
import { REMOTE_TAG } from "./support/target";
import { OwnerApi } from "./support/team-api";

const SESSION_COOKIE = "__Host-veytor_session";

function field(page: Page, testId: string): Locator {
  return page.getByTestId(`field-${testId}`);
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/**
 * Enters a password the way the browser's own input does, through the value setter and an `input`
 * event, without `fill()`: Playwright writes `fill()`, `type()`, and `insertText()` values into the
 * titles of its steps, which reports keep, and a remote run's password must reach no report.
 */
async function enterPassword(input: Locator, password: string): Promise<void> {
  await input.focus();
  await input.evaluate((element, value) => {
    const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
    setValue?.call(element, value);
    element.dispatchEvent(new Event("input", { bubbles: true }));
  }, password);
  await expect(input, "the password field holds the password").not.toHaveValue("");
}

/** Fills the sign-in form and submits it with Enter, as a keyboard user would. */
async function submitSignIn(
  app: AppDriver,
  { organization, email, password }: { organization?: string; email?: string; password: string },
): Promise<Response> {
  const { page, account, monitor } = app;
  await field(page, "organization").fill(organization ?? account.organizationSlug);
  await field(page, "email").fill(email ?? account.email);
  await enterPassword(field(page, "password"), password);
  const answer = page.waitForResponse(
    (response) => response.url() === monitor.signInUrl() && response.request().method() === "POST",
  );
  await field(page, "password").press("Enter");
  return answer;
}

/** The signed-in Overview, with the user menu in the header. */
async function expectOverview(app: AppDriver): Promise<void> {
  const { page } = app;
  await expect(page).toHaveURL("/");
  await expect(page.getByTestId("page-overview")).toBeVisible();
  await expect(page.getByTestId("app-sidebar")).toBeVisible();
  await expect(page.getByTestId("user-menu")).toBeVisible();
}

/** The sign-in page, with no signed-in content anywhere. */
async function expectSignInPage(app: AppDriver): Promise<void> {
  const { page } = app;
  await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
  await expect(page.getByTestId("app-sidebar")).toHaveCount(0);
  await expect(page.getByTestId("user-menu")).toHaveCount(0);
  await expect(page.getByTestId("page-overview")).toHaveCount(0);
}

/**
 * The expired-session contract, compared through booleans with fixed messages, so a failure never
 * prints a response body.
 */
function expectUnauthenticated(label: string, status: number, contentType: unknown, body: unknown): void {
  const problem = (body ?? {}) as { type?: unknown; status?: unknown };
  expect(status === 401, `${label}: the status is 401`).toBe(true);
  expect(contentType === "application/problem+json", `${label}: the content type is Problem Details`).toBe(true);
  expect(problem.type === "urn:talvoro:problem:unauthenticated", `${label}: the problem type`).toBe(true);
  expect(problem.status === 401, `${label}: the problem status`).toBe(true);
}

/** The pathname and the decoded `redirect` parameter of the page's URL. */
function signInLocation(page: Page): { pathname: string; redirect: string | null } {
  const url = new URL(page.url());
  return { pathname: url.pathname, redirect: url.searchParams.get("redirect") };
}

test.describe("Sign-in and sign-out", () => {
  const ownUnits: { owner: OwnerApi; id: string }[] = [];

  /**
   * Gives the signed-in browser an active business unit of its own: another worker can archive any
   * unit it did not create.
   */
  async function openOwnUnit(app: AppDriver): Promise<string> {
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
    const id = await createActiveUnit(app, owner);
    ownUnits.push({ owner, id });
    return id;
  }

  test.afterEach(async () => {
    for (const { owner, id } of ownUnits.splice(0)) {
      await owner.archiveUnit(id);
      await owner.dispose();
    }
  });

  test(
    "signs in, shows the Overview and the user menu, signs out, and Back shows no signed-in content",
    {
      tag: REMOTE_TAG,
    },
    async ({ app, page, context, monitor }, testInfo) => {
      await app.open("/auth/sign-in", { layout: "auth" });
      await expectSignInPage(app);
      // A first visit on this device: nothing to prefill.
      await expect(field(page, "organization")).toHaveValue("");
      await expect(page.getByTestId("auth-no-account")).toHaveText(app.t("auth.signIn.noAccount"));
      await app.expectGlobalCriteria("auth.signIn.title");
      await screenshot(page, `sign-in-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      // AC 2: the form calls `POST /v1/auth/sessions` through the generated client, from the app's origin.
      const answer = await submitSignIn(app, { password: app.account.password });
      expect(answer.status()).toBe(200);
      const request = answer.request();
      expect(request.resourceType()).toBe("fetch");
      expect(await request.headerValue("accept")).toBe("application/json, application/problem+json");
      expect(await request.headerValue("origin")).toBe(monitor.appOrigin);
      // The password is compared outside the matcher, so a failure never prints it.
      const { password: sentPassword, ...sent } = request.postDataJSON() as Record<string, unknown>;
      expect(sent).toEqual({ organization_slug: app.account.organizationSlug, email: app.account.email });
      expect(sentPassword === app.account.password, "the request sends the password that was typed").toBe(true);
      // One origin (AC 1): the API answers the app's origin without any CORS header.
      expect(Object.keys(await answer.allHeaders()).filter((name) => name.startsWith("access-control-"))).toEqual([]);
      app.signedIn();

      // No redirect parameter: the Overview.
      await expectOverview(app);

      // AC 8: the session cookie arrives unchanged on the E2E origin in the pinned browser.
      const cookies = (await context.cookies()).filter(({ name }) => name === SESSION_COOKIE);
      expect(cookies).toHaveLength(1);
      expect(cookies[0]).toMatchObject({ httpOnly: true, secure: true, sameSite: "Lax", path: "/" });
      // The session cookie, then the clear of its 1.0.0 name.
      const [setCookie = "", cleared = ""] = await answer.headerValues("set-cookie");
      expect(cleared).toMatch(/^__Host-talvoro_session=;.*Max-Age=0$/);
      expect(setCookie).toMatch(new RegExp(`^${SESSION_COOKIE}=[^;]+;`));
      expect(setCookie).toMatch(/;\s*HttpOnly\b/i);
      expect(setCookie).toMatch(/;\s*Secure\b/i);
      expect(setCookie).toMatch(/;\s*SameSite=Lax\b/i);
      expect(setCookie).toMatch(/;\s*Path=\/(;|$)/i);
      expect(setCookie).not.toMatch(/;\s*Domain=/i);

      // AC 5: the user menu shows the display name, the email, and the organization name.
      const { displayName, organizationName } = await app.ownerNames();
      const trigger = page.getByTestId("user-menu");
      await expect(trigger).toHaveAccessibleName(app.t("shell.userMenu.trigger", { name: displayName }));
      await app.expectGlobalCriteria("nav.overview", {
        apiRequests: [monitor.signInUrl(), ...overviewRequests(monitor)],
      });
      await trigger.click();
      const menu = page.getByTestId("user-menu-content");
      await expect(menu).toBeVisible();
      await expect(page.getByTestId("user-menu-name")).toHaveText(displayName);
      await expect(page.getByTestId("user-menu-email")).toHaveText(app.account.email);
      await expect(page.getByTestId("user-menu-organization")).toHaveText(organizationName);
      await expect(menu.getByText(app.t("shell.userMenu.organization"))).toBeVisible();
      await expect(page.getByTestId("sign-out")).toHaveText(app.t("shell.userMenu.signOut"));
      await app.expectGlobalCriteria("nav.overview", {
        apiRequests: [monitor.signInUrl(), ...overviewRequests(monitor)],
      });
      await page.screenshot({ path: testInfo.outputPath(`user-menu-${testInfo.project.name}.png`) });
      await page.keyboard.press("Escape");
      await expect(menu).toBeHidden();

      // Another app page, then sign out from there: `DELETE /v1/auth/sessions/current`, then sign-in.
      await page.getByTestId("nav-jobs").click();
      await expect(page.getByTestId("page-jobs")).toBeVisible();
      await page.getByTestId("user-menu").click();
      const signedOut = page.waitForResponse(
        (response) => response.url() === monitor.signOutUrl() && response.request().method() === "DELETE",
      );
      app.signedOut();
      await page.getByTestId("sign-out").click();
      const signOut = await signedOut;
      expect(signOut.status()).toBe(204);
      expect(await signOut.request().headerValue("origin")).toBe(monitor.appOrigin);
      await expect(page).toHaveURL("/auth/sign-in");
      await expectSignInPage(app);
      expect((await context.cookies()).filter(({ name }) => name === SESSION_COOKIE)).toEqual([]);

      // Back returns to the Jobs URL, whose guard sends the signed-out browser to sign-in again.
      await page.goBack();
      await expect.poll(() => signInLocation(page)).toEqual({ pathname: "/auth/sign-in", redirect: "/jobs" });
      await expectSignInPage(app);
      await app.expectGlobalCriteria("auth.signIn.title", {
        apiRequests: [
          monitor.signInUrl(),
          monitor.signOutUrl(),
          ...overviewRequests(monitor),
          ...jobsListRequests(monitor),
          ...candidatesListRequests(monitor),
        ],
      });
      await screenshot(page, `signed-out-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    },
  );

  test("a browser last used with 1.0.0 stays signed in and keeps its theme and language", async ({
    app,
    page,
    context,
  }, testInfo) => {
    await app.open("/auth/sign-in", { layout: "auth" });
    expect((await submitSignIn(app, { password: app.account.password })).status()).toBe(200);
    app.signedIn();
    await expectOverview(app);

    // What 1.0.0 left in this browser: the session and the preferences under the old names (ADR 0019).
    const [session] = (await context.cookies()).filter(({ name }) => name === SESSION_COOKIE);
    if (!session) throw new Error("no session cookie after sign-in");
    await context.clearCookies({ name: SESSION_COOKIE });
    await context.addCookies([{ ...session, name: "__Host-talvoro_session" }]);
    const stored = await page.evaluate(() => {
      const names = ["theme", "locale"];
      return names.map((name) => {
        const value = localStorage.getItem(`veytor.${name}`);
        if (value !== null) localStorage.setItem(`talvoro.${name}`, value);
        localStorage.removeItem(`veytor.${name}`);
        return value;
      });
    });
    const lang = await page.locator("html").getAttribute("lang");
    const dark = await page.locator("html.dark").count();

    await page.reload();

    await expectOverview(app);
    await expect(page.locator("html")).toHaveAttribute("lang", lang ?? "");
    await expect(page.locator("html.dark")).toHaveCount(dark);
    await expect
      .poll(() => page.evaluate(() => ["theme", "locale"].map((name) => localStorage.getItem(`veytor.${name}`))))
      .toEqual(stored);
    await screenshot(page, `from-1-0-0-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
  });

  test("a wrong password shows one translated error that names no field, then signing in works", async ({
    app,
    page,
    monitor,
  }, testInfo) => {
    await app.open("/auth/sign-in", { layout: "auth" });
    monitor.expectErrorResponse({ url: monitor.signInUrl(), status: 401 });

    const wrong = await submitSignIn(app, { password: `${app.account.password}-wrong` });
    expect(wrong.status()).toBe(401);
    expect(await wrong.json()).toMatchObject({ type: "urn:talvoro:problem:invalid-credentials", status: 401 });

    // AC 3: one message, announced, and no field is marked as the wrong one.
    const error = page.getByTestId("auth-error");
    await expect(error).toHaveText(app.t("auth.signIn.errors.invalidCredentials"));
    await expect(page.getByRole("alert")).toContainText(app.t("auth.signIn.errors.invalidCredentials"));
    for (const name of ["organization", "email", "password"]) {
      await expect(field(page, name)).not.toHaveAttribute("aria-invalid", "true");
      await expect(page.getByTestId(`field-${name}-error`)).toHaveCount(0);
    }
    // The password is cleared and focused for the next try; the rest is kept.
    await expect(field(page, "password")).toHaveValue("");
    await expect(field(page, "password")).toBeFocused();
    await expect(field(page, "organization")).toHaveValue(app.account.organizationSlug);
    await expect(field(page, "email")).toHaveValue(app.account.email);
    await expect(page).toHaveURL("/auth/sign-in");
    await expectSignInPage(app);
    await app.expectGlobalCriteria("auth.signIn.title", { apiRequests: [monitor.signInUrl()] });
    await screenshot(page, `sign-in-wrong-password-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    // An unknown organization gets exactly the same message.
    const unknown = await submitSignIn(app, { organization: "no-such-organization", password: app.account.password });
    expect(unknown.status()).toBe(401);
    await expect(error).toHaveText(app.t("auth.signIn.errors.invalidCredentials"));

    // The right password signs in (and clears this account's failed attempts in the API).
    const right = await submitSignIn(app, { password: app.account.password });
    expect(right.status()).toBe(200);
    app.signedIn();
    await expectOverview(app);
    await expect(page.getByTestId("auth-error")).toHaveCount(0);
  });

  test("too many attempts shows a translated try-again-later message from Retry-After", async ({
    app,
    page,
    monitor,
  }, testInfo) => {
    // The API's real limit would lock this account for 15 minutes for every other scenario of the
    // run, so this one answer is stubbed with the API's documented `429` body and header.
    await page.route(monitor.signInUrl(), (route) =>
      route.fulfill({
        status: 429,
        headers: { "content-type": "application/problem+json", "retry-after": "120" },
        body: JSON.stringify({
          type: "urn:talvoro:problem:rate-limited",
          title: "Rate Limited",
          status: 429,
          detail: "Too many requests.",
        }),
      }),
    );
    monitor.expectErrorResponse({ url: monitor.signInUrl(), status: 429 });
    await app.open("/auth/sign-in", { layout: "auth" });

    const answer = await submitSignIn(app, { password: app.account.password });
    expect(answer.status()).toBe(429);
    await expect(page.getByTestId("auth-error")).toHaveText(
      app.t("auth.signIn.errors.rateLimited_other", { count: "2" }),
    );
    await expect(page).toHaveURL("/auth/sign-in");
    await app.expectGlobalCriteria("auth.signIn.title", { apiRequests: [monitor.signInUrl()] });
    await screenshot(page, `sign-in-rate-limited-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
  });

  test("an app page sends a signed-out visitor to sign-in and back to that page after signing in", async ({
    app,
    page,
    monitor,
  }) => {
    // AC 4: `GET /v1/me` answers 401, so the app opens sign-in with the path as `redirect`.
    await app.open("/settings/team?view=all", { layout: "auth" });
    await expect
      .poll(() => signInLocation(page))
      .toEqual({
        pathname: "/auth/sign-in",
        redirect: "/settings/team?view=all",
      });
    await expectSignInPage(app);

    // AC 2: success opens the `redirect` path.
    expect((await submitSignIn(app, { password: app.account.password })).status()).toBe(200);
    app.signedIn();
    await expect(page).toHaveURL("/settings/team?view=all");
    await expect(page.getByTestId("page-settings-team")).toBeVisible();
    await expect(page.getByTestId("user-menu")).toBeVisible();
    await expect(page.getByTestId("team-users-table")).toBeVisible();
    // The Team page lists the users and the invitations (spec §11 S7).
    const teamUrls = ["v1/users", "v1/invitations"].map((path) => new URL(path, monitor.apiBase).toString());
    await app.expectGlobalCriteria("nav.settingsTeam", { apiRequests: [monitor.signInUrl(), ...teamUrls] });
  });

  test("a redirect to another origin is ignored: signing in opens the Overview", async ({ app, page }) => {
    await app.open("/auth/sign-in?redirect=%2F%2Fevil.example%2Fjobs", { layout: "auth" });
    expect((await submitSignIn(app, { password: app.account.password })).status()).toBe(200);
    app.signedIn();
    await expectOverview(app);
    expect(new URL(page.url()).origin).toBe(app.monitor.appOrigin);
  });

  test("the organization is remembered on this device after a reload", async ({ app, page }) => {
    await app.open("/auth/sign-in", { layout: "auth" });
    expect((await submitSignIn(app, { password: app.account.password })).status()).toBe(200);
    app.signedIn();
    await expectOverview(app);

    // Signing out keeps the remembered organization; only the session ends.
    app.signedOut();
    await page.getByTestId("user-menu").click();
    await page.getByTestId("sign-out").click();
    await expectSignInPage(app);

    await page.reload();
    await expectSignInPage(app);
    await expect(field(page, "organization")).toHaveValue(app.account.organizationSlug);
    await expect(field(page, "email")).toHaveValue("");
    await expect(field(page, "password")).toHaveValue("");
    await app.expectGlobalCriteria("auth.signIn.title", {
      apiRequests: [app.monitor.signInUrl(), app.monitor.signOutUrl(), ...overviewRequests(app.monitor)],
    });
  });

  test("a signed-in user opening sign-in goes to the Overview", async ({ app }) => {
    // `open` signs in first and waits for the app shell, which only shows after the redirect.
    await app.open("/auth/sign-in");
    await expectOverview(app);
    await app.expectGlobalCriteria("nav.overview", { apiRequests: overviewRequests(app.monitor) });
  });

  for (const firstResponse of ["session", "candidates"] as const) {
    const title =
      firstResponse === "session"
        ? "an expired session sends the user to sign-in once from its session check 401, with a Candidates request, if one starts, held until sign-in"
        : `an expired session sends the user to sign-in once when the ${firstResponse} response arrives first`;
    test(title, async ({ app, page, monitor }, testInfo) => {
      const unitId = await openOwnUnit(app);
      const sessionUrl = monitor.sessionUrl();
      const isSessionCheck = (request: Request) => request.url() === sessionUrl && request.method() === "GET";
      await app.open("/jobs");
      await expect(page.getByTestId("page-jobs")).toBeVisible();
      const listUrl = new URL(`v1/business-units/${unitId}/candidates?limit=100`, monitor.apiBase).href;
      await monitor.idle();

      // The session ends in the API (an expiry, or a sign-out on another tab).
      await endSessionThroughApi(page, monitor.appOrigin);
      app.signedOut();
      monitor.expectErrorResponse({ url: listUrl, status: 401 });

      const sessionChecks = () => monitor.apiRequests().filter((url) => url === sessionUrl).length;
      const checksBefore = sessionChecks();
      const listResponses: Response[] = [];
      const redirects: string[] = [];
      const recordListResponse = (response: Response) => {
        if (/\/v1\/business-units\/[^/]+\/candidates\/?$/.test(new URL(response.url()).pathname)) {
          listResponses.push(response);
        }
      };
      const recordRedirect = (frame: Frame) => {
        if (frame === page.mainFrame() && new URL(frame.url()).pathname === "/auth/sign-in") {
          redirects.push(frame.url());
        }
      };
      page.on("response", recordListResponse);
      page.on("framenavigated", recordRedirect);

      // Hold the delayed response back from the browser until sign-in. In the candidates-first
      // case the pending session check is held and the redirect can cancel it. In the
      // session-first case the session check's 401 drives the single redirect, and a
      // Candidates request, if one starts, stays held until sign-in.
      //
      // The handler snapshots the fetched upstream response (status, content type and problem
      // body) before holding it and before any release or discard, so a browser cancellation
      // (`net::ERR_ABORTED`) cannot leave that attempt's contract unasserted: the snapshot is
      // asserted in the test flow below whether or not the browser ever receives the response.
      const delayedUrl = firstResponse === "session" ? listUrl : sessionUrl;
      let releaseResponse!: () => void;
      const redirected = new Promise<void>((resolve) => {
        releaseResponse = resolve;
      });
      const heldUpstream: { status: number; contentType: string | undefined; problem: unknown }[] = [];
      // One settle promise per handler invocation: teardown awaits every one that started.
      const heldHandlers: Promise<void>[] = [];
      let heldHandlerErrors = 0;
      const holdResponse = async (route: Route) => {
        const response = await route.fetch();
        try {
          heldUpstream.push({
            status: response.status(),
            contentType: response.headers()["content-type"],
            problem: await response.json().catch(() => null),
          });
          await redirected;
          // Chromium can cancel the intercepted request while the response is held.
          if (!route.request().failure()) {
            await route.fulfill({ response });
          }
        } finally {
          await response.dispose();
        }
      };
      await page.route(delayedUrl, (route) => {
        const settled = holdResponse(route).catch(() => {
          heldHandlerErrors += 1;
        });
        heldHandlers.push(settled);
        return settled;
      });
      let sessionRequest: Request;
      try {
        [sessionRequest] = await Promise.all([
          page.waitForRequest(isSessionCheck),
          page.getByTestId("nav-candidates").click(),
        ]);
        await page.waitForURL(
          (url) => url.pathname === "/auth/sign-in" && url.searchParams.get("redirect") === "/candidates",
        );
        await expectSignInPage(app);
        if (firstResponse === "session") {
          expect((await sessionRequest.response())?.status()).toBe(401);
          expect(listResponses).toHaveLength(0);
        } else {
          expect(listResponses).toHaveLength(1);
        }
      } finally {
        releaseResponse();
        await Promise.all(heldHandlers);
        await page.unroute(delayedUrl);
        await Promise.all(heldHandlers);
      }
      expect(heldHandlerErrors, "held-route handler errors").toBe(0);

      // Count browser requests before signing in again. A pending session check can be
      // canceled by the redirect, so check its terminal event instead of requiring headers.
      await monitor.idle();
      expect(sessionChecks() - checksBefore).toBe(1);
      const sessionFailure = sessionRequest.failure();
      const sessionResponse = await sessionRequest.response();
      if (sessionResponse) {
        // Delivered to the browser: the session check itself carries the full contract.
        expectUnauthenticated(
          "delivered session check",
          sessionResponse.status(),
          await sessionResponse.headerValue("content-type"),
          await sessionResponse.json().catch(() => null),
        );
      }
      if (sessionFailure || !sessionResponse) {
        expect(sessionFailure?.errorText).toBe("net::ERR_ABORTED");
      }

      // The held attempt's upstream response, snapshotted before it was held, released or
      // discarded. This runs even when the redirect canceled browser delivery above, so the
      // expired-session contract is asserted for every fetched upstream response.
      if (firstResponse === "candidates") {
        // The held session check is the one session check counted above: it always started.
        expect(heldHandlers.length, "held session checks").toBe(1);
      } else {
        expect(heldHandlers.length, "held Candidates requests").toBeLessThanOrEqual(1);
      }
      expect(heldUpstream.length, "upstream snapshots per held request").toBe(heldHandlers.length);
      for (const upstream of heldUpstream) {
        expectUnauthenticated("held response", upstream.status, upstream.contentType, upstream.problem);
      }
      testInfo.annotations.push({
        type: "Expired session check",
        description: sessionFailure?.errorText ?? "HTTP 401",
      });
      page.off("response", recordListResponse);
      expect(listResponses.length).toBeLessThanOrEqual(1);
      for (const response of listResponses) {
        expect(response.request().method()).toBe("GET");
        expect(response.url()).toBe(listUrl);
        expectUnauthenticated(
          "delivered Candidates response",
          response.status(),
          await response.headerValue("content-type"),
          await response.json().catch(() => null),
        );
      }
      const signInUrl = new URL("/auth/sign-in", monitor.appOrigin);
      signInUrl.searchParams.set("redirect", "/candidates");
      expect(redirects).toEqual([signInUrl.href]);
      expect(signInLocation(page)).toEqual({ pathname: "/auth/sign-in", redirect: "/candidates" });
      await screenshot(page, `expired-${firstResponse}-first-${testInfo.project.name}.png`, (name) =>
        testInfo.outputPath(name),
      );

      // Signing in again returns to that page and the same list request succeeds.
      const candidateList = page.waitForResponse(
        (response) => response.url() === listUrl && response.request().method() === "GET",
      );
      expect((await submitSignIn(app, { password: app.account.password })).status()).toBe(200);
      app.signedIn();
      await expect(page).toHaveURL("/candidates");
      await expect(page.getByTestId("page-candidates")).toBeVisible();
      expect((await candidateList).status()).toBe(200);
      await app.expectGlobalCriteria("nav.candidates", {
        apiRequests: [monitor.signInUrl(), ...jobsListRequests(monitor), ...candidatesListRequests(monitor)],
      });
      const listErrors = monitor.errorResponses.filter(({ url, status }) => url === listUrl && status === 401);
      expect(listErrors).toHaveLength(listResponses.length);
      expect(redirects).toEqual([signInUrl.href]);
    });
  }

  test("an expired session's Candidates list request completes with 401 unauthenticated", async ({
    app,
    page,
    context,
    monitor,
  }) => {
    // Separate deterministic contract check, outside the browser journeys above: those let the
    // redirect cancel the Candidates GET during session cleanup, so its response assertions can go
    // unexercised. Here nothing navigates while a request is in flight, and each awaited `fetch`
    // must complete against the real API before any assertion runs. The expired phase sends the
    // session cookie the API just revoked, not no cookie: ending the session through the page's
    // own request context would clear the page's cookie jar, and its 401 would then only prove
    // the missing-cookie branch. So the session ends through a separate API context carrying the
    // captured cookie, and the page's jar keeps holding it for the fetch below. The cookie value
    // itself is never asserted on or printed: only booleans derived from it are.
    const unitId = await openOwnUnit(app);
    await app.open("/jobs");
    await expect(page.getByTestId("page-jobs")).toBeVisible();
    const listUrl = new URL(`v1/business-units/${unitId}/candidates?limit=100`, monitor.apiBase).href;
    await monitor.idle();

    const listRequestCount = () => monitor.apiRequests().filter((url) => url === listUrl).length;
    const fetchCandidates = () =>
      page.evaluate(async (url) => {
        const response = await fetch(url, {
          headers: { Accept: "application/json, application/problem+json" },
        });
        return {
          url: response.url,
          status: response.status,
          contentType: response.headers.get("content-type"),
          problem: (await response.json().catch(() => null)) as { type?: unknown; status?: unknown } | null,
        };
      }, listUrl);

    // Capture the session cookie before the session ends. Only booleans derived from it are
    // asserted on below, so a failure can never print its value.
    const [sessionCookie] = (await context.cookies()).filter(({ name }) => name === SESSION_COOKIE);
    const hasSessionCookie = sessionCookie !== undefined && sessionCookie.value.length > 0;
    expect(hasSessionCookie, "the browser holds a session cookie").toBe(true);
    if (sessionCookie === undefined) {
      throw new Error("the browser holds a session cookie");
    }

    // Each phase is bound to its own Candidates GET and to the cookie that GET really sent.
    const fetchBoundToRequest = async () => {
      const [sent, answer] = await Promise.all([
        page.waitForRequest((candidate) => candidate.url() === listUrl && candidate.method() === "GET"),
        fetchCandidates(),
      ]);
      const cookieHeader = (await sent.allHeaders()).cookie ?? "";
      const sentCapturedCookie = cookieHeader.split("; ").includes(`${SESSION_COOKIE}=${sessionCookie.value}`);
      return { answer, sentCapturedCookie };
    };

    // Live phase: the same GET succeeds while the session is live.
    const liveRequestsBefore = listRequestCount();
    const { answer: live, sentCapturedCookie: liveSentCookie } = await fetchBoundToRequest();
    expect(liveSentCookie, "the live GET sends the captured session cookie").toBe(true);
    expect(live.url).toBe(listUrl);
    expect(live.status).toBe(200);
    await monitor.idle();
    expect(listRequestCount() - liveRequestsBefore, "Candidates GETs in the live phase").toBe(1);

    // The session ends in the API (an expiry, or a sign-out on another tab), through a separate
    // API context carrying the captured cookie, so this page's cookie jar is not cleared.
    const endingContext = await request.newContext({ baseURL: monitor.appOrigin });
    try {
      const ended = await endingContext
        .delete("/v1/auth/sessions/current", {
          headers: { Origin: monitor.appOrigin, Cookie: `${SESSION_COOKIE}=${sessionCookie.value}` },
        })
        .catch(() => {
          // A transport error's call log holds the request headers, so it is replaced.
          throw new Error("sign-out through a separate API context did not complete");
        });
      expect(ended.status(), "sign-out through a separate API context").toBe(204);
    } finally {
      await endingContext.dispose();
    }
    app.signedOut();
    monitor.expectErrorResponse({ url: listUrl, status: 401 });

    // The page still holds the original cookie, now revoked server-side, so the fetch below
    // sends it: its 401 can only come from the server-side invalidation, not a missing cookie.
    const [heldCookie] = (await context.cookies()).filter(({ name }) => name === SESSION_COOKIE);
    const stillHoldsOriginal = heldCookie?.value === sessionCookie.value;
    expect(stillHoldsOriginal, "the page still holds the original session cookie").toBe(true);

    // Expired phase: the same GET, carrying the revoked cookie, is refused as unauthenticated.
    const expiredRequestsBefore = listRequestCount();
    const { answer: expired, sentCapturedCookie: expiredSentCookie } = await fetchBoundToRequest();
    expect(expiredSentCookie, "the expired GET sends the captured session cookie").toBe(true);
    expect(expired.url).toBe(listUrl);
    expectUnauthenticated("expired Candidates GET", expired.status, expired.contentType, expired.problem);
    await monitor.idle();
    expect(listRequestCount() - expiredRequestsBefore, "Candidates GETs in the expired phase").toBe(1);
    expect(monitor.errorResponses.filter(({ url, status }) => url === listUrl && status === 401)).toHaveLength(1);
  });

  test("when the API cannot answer the session check, an app page shows a retry, never its content", async ({
    app,
    page,
    monitor,
  }, testInfo) => {
    // The API is unreachable for the session check: a gateway error on every attempt.
    await page.route(monitor.sessionUrl(), (route) =>
      route.fulfill({ status: 502, contentType: "text/plain", body: "Bad Gateway\n" }),
    );
    monitor.expectErrorResponse({ url: monitor.sessionUrl(), status: 502 });
    await app.open("/jobs", { layout: "auth", signedIn: true });

    const unavailable = page.getByTestId("page-session-unavailable");
    await expect(unavailable).toBeVisible();
    await expect(unavailable.getByRole("heading", { level: 1 })).toHaveText(app.t("errors.unavailable.title"));
    await expect(page.getByTestId("page-jobs")).toHaveCount(0);
    await expect(page.getByTestId("app-sidebar")).toHaveCount(0);
    await expect(page).toHaveURL("/jobs");
    await app.expectGlobalCriteria("errors.unavailable.title");
    await screenshot(page, `session-unavailable-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    // The API is back: "Try again" checks the session again and opens the page.
    await page.unroute(monitor.sessionUrl());
    await page.getByTestId("session-retry").click();
    await expect(page.getByTestId("page-jobs")).toBeVisible();
    await expect(page.getByTestId("user-menu")).toBeVisible();
  });

  test("/auth/sign-up no longer exists: it shows the not-found page", async ({ app, page }) => {
    // AC 7 (Board answer 2A): accounts come from the bootstrap command and, later, invitations.
    await app.open("/auth/sign-up");
    await expect(page.getByTestId("page-not-found")).toBeVisible();
    await expect(page.getByTestId("page-auth-sign-up")).toHaveCount(0);
    await expect(page.locator('a[href*="sign-up"]')).toHaveCount(0);
    await app.expectGlobalCriteria("errors.notFound.title");
  });
});
