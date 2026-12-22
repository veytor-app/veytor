import { test as base, expect, type Page } from "@playwright/test";

import { accountFor, type E2eAccount } from "./accounts";
import { animationsFinished, expectLocalizedStrings, findContrastFailures, PageMonitor } from "./audits";
import { type AppLocale, translate } from "./locale-bundles";
import { phoneDirectory, phoneEdition } from "./phone-launch";
import { signInThroughApi } from "./session";
import { e2eTarget } from "./target";
import { join } from "node:path";

const target = e2eTarget();

export type AppTheme = "light" | "dark";

/** The app shell (sidebar and header) or the minimal auth layout of `/auth/*`. */
export type AppLayout = "app" | "auth";

export type AppOptions = {
  appLocale: AppLocale;
  appTheme: AppTheme;
};

type AppFixtures = {
  phoneEnvironment: undefined;
  monitor: PageMonitor;
  account: E2eAccount;
  app: AppDriver;
};

export type OpenOptions = {
  layout?: AppLayout;
  /**
   * Whether the browser holds a session when the page opens. App pages need one (spec §11 S2,
   * AC 4), so it defaults to `true` for the app layout and `false` for the auth layout.
   */
  signedIn?: boolean;
};

export class AppDriver {
  /** The layout the last `open` waited for. */
  private layout: AppLayout = "app";
  private hasSession = false;
  /** Whether the browser has held a session in this test, so the app shell may have rendered. */
  private hadSession = false;

  constructor(
    readonly page: Page,
    readonly locale: AppLocale,
    readonly theme: AppTheme,
    readonly monitor: PageMonitor,
    readonly account: E2eAccount,
  ) {}

  /** Signs this browser in through the API (see `signInThroughApi`). */
  async signIn(): Promise<void> {
    await signInThroughApi(this.page, this.monitor.appOrigin, this.account);
    this.signedIn();
  }

  /**
   * Records that the browser no longer holds a session, so the guards' `401` on `GET /v1/me` is
   * expected from now on.
   */
  signedOut(): void {
    this.hasSession = false;
    this.monitor.expectSignedOutSessionCheck();
  }

  /** Records a sign-in the test did through the page itself. */
  signedIn(): void {
    this.hasSession = true;
    this.hadSession = true;
  }

  /**
   * The signed-in owner's display name and organization name. A local account was created with
   * them; a remote account's come from `GET /v1/me`, after checking it is the account signed in.
   */
  async ownerNames(): Promise<{ displayName: string; organizationName: string }> {
    const { displayName, organizationName, email, organizationSlug } = this.account;
    if (displayName !== null && organizationName !== null) {
      return { displayName, organizationName };
    }
    // The API client's base, as a deployment built with `VITE_API_BASE_URL` (such as `/api`) sends it.
    const response = await this.page.request.get(new URL("v1/me", this.monitor.apiBase).toString());
    expect(response.status(), "GET /v1/me").toBe(200);
    const me = (await response.json()) as {
      user: { display_name: string; email: string };
      organization: { name: string; slug: string };
    };
    expect({ email: me.user.email, organizationSlug: me.organization.slug }).toEqual({ email, organizationSlug });
    return { displayName: me.user.display_name, organizationName: me.organization.name };
  }

  t(key: string, values?: Record<string, string>): string {
    return translate(this.locale, key, values);
  }

  /**
   * Opens a path on a first visit. The theme comes from `prefers-color-scheme` (the project's
   * color scheme); `pt-BR` is chosen through the locale switcher, as a user would.
   */
  async open(path: string, { layout = "app", signedIn = layout === "app" }: OpenOptions = {}): Promise<void> {
    this.layout = layout;
    if (signedIn && !this.hasSession) {
      await this.signIn();
    }
    if (!this.hasSession) {
      this.signedOut();
    }
    await this.page.goto(path);
    await expect(this.page.getByTestId(layout === "app" ? "app-sidebar" : "auth-layout")).toBeVisible();
    await this.expectTheme(this.theme);
    if (this.locale !== "en-US") {
      await this.switchLocale(this.locale);
    }
    await expect(this.page.locator("html")).toHaveAttribute("lang", this.locale);
  }

  async expectTheme(theme: AppTheme): Promise<void> {
    const html = this.page.locator("html");
    if (theme === "dark") {
      await expect(html).toHaveClass(/\bdark\b/);
    } else {
      await expect(html).not.toHaveClass(/\bdark\b/);
    }
  }

  async switchLocale(locale: AppLocale): Promise<void> {
    const menu = this.page.getByTestId("locale-menu");
    await this.page.getByTestId("locale-switcher").click();
    await expect(menu).toBeVisible();
    await this.page.getByTestId(`locale-option-${locale}`).click();
    await expect(this.page.locator("html")).toHaveAttribute("lang", locale);
    await expect(menu).toBeHidden();
  }

  /**
   * AC-G1 to AC-G8 for the page as it is rendered now. `apiRequests` lists the API URLs the test
   * itself made the page call (a sign-in, for example), besides the ones every page may send.
   */
  async expectGlobalCriteria(
    pageHeadingKey: string,
    { apiRequests = [] }: { apiRequests?: string[] } = {},
  ): Promise<void> {
    const { page, monitor } = this;
    // Fonts and images finish loading, and every request has its response, before the request,
    // status, and contrast audits.
    await page.evaluate(() =>
      Promise.all([
        document.fonts.ready,
        ...[...document.images].map((image) => image.decode().catch(() => undefined)),
      ]).then(() => undefined),
    );
    await monitor.idle();

    expect(monitor.consoleErrors, "console errors (AC-G1)").toEqual([]);
    expect(monitor.pageErrors, "uncaught page errors (AC-G1)").toEqual([]);
    monitor.expectNoErrorResponses();
    await expectLocalizedStrings(page, this.locale);
    expect(monitor.foreignRequests(), "third-party requests (AC-G5)").toEqual([]);
    // AC-G6: the route guards check the session, `GET /v1/me` (spec §11 S2, AC 4); the auth layout
    // calls nothing else. The app shell, which only renders with a session, also sends its
    // readiness probe, `GET /readyz` through the generated client (shared core spec S7, AC 5).
    const allowedApiRequests = [
      monitor.sessionUrl(),
      ...(this.layout === "app" || this.hadSession ? [monitor.readinessUrl()] : []),
      // The sign-in page asks which edition this is, to offer SSO only in the Enterprise build; a
      // session that signed in again has visited it.
      ...(this.layout === "auth" || this.hadSession ? [monitor.editionUrl()] : []),
      ...apiRequests,
    ];
    expect(
      monitor.apiRequests().filter((url) => !allowedApiRequests.includes(url)),
      "API requests (AC-G6)",
    ).toEqual([]);
    // Contrast multiplies in ancestor opacity, so an element that is still fading in must settle first.
    await animationsFinished(page);
    expect(await findContrastFailures(page), `contrast in ${this.theme} mode (AC-G7)`).toEqual([]);
    await expect(page).toHaveTitle(this.t("common.titleTemplate", { page: this.t(pageHeadingKey) }));
    await expect(page.locator("html")).toHaveAttribute("lang", this.locale);
  }
}

export const test = base.extend<AppOptions & AppFixtures>({
  phoneEnvironment: [
    // biome-ignore lint/correctness/noEmptyPattern: Automatic fixture with no dependencies.
    async ({}, use, testInfo) => {
      const edition = phoneEdition(testInfo.project.name);
      if (!edition || target.kind !== "local") return use(undefined);
      process.env.VEYTOR_E2E_PHONE_DIR = phoneDirectory(edition);
      process.env.VEYTOR_E2E_PHONE_DRAIN = join(import.meta.dirname, "phone-drain.mjs");
      try {
        await use(undefined);
      } finally {
        delete process.env.VEYTOR_E2E_PHONE_DIR;
        delete process.env.VEYTOR_E2E_PHONE_DRAIN;
      }
    },
    { auto: true },
  ],
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
  monitor: async ({ page, baseURL }, use, testInfo) => {
    if (!baseURL) {
      throw new Error("The Playwright config must set `use.baseURL`.");
    }
    const monitor = new PageMonitor(page, new URL(baseURL).origin);
    await use(monitor);
    // Every test, not only those that run the global audit, fails on an undeclared error response.
    if (testInfo.status === testInfo.expectedStatus) {
      await monitor.idle();
      monitor.expectNoErrorResponses();
    }
  },
  // biome-ignore lint/correctness/noEmptyPattern: Playwright reads a fixture's dependencies from this pattern; it has none.
  account: async ({}, use, testInfo) => {
    await use(target.kind === "remote" ? target.account : accountFor(testInfo.project.name));
  },
  app: async ({ page, appLocale, appTheme, monitor, account }, use) => {
    await use(new AppDriver(page, appLocale, appTheme, monitor, account));
  },
});

export { expect };
