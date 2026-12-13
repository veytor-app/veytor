import type { Locator, Page } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { focusRingUsesRingToken } from "./support/audits";
import { translate } from "./support/locale-bundles";

type FieldCase = {
  testId: string;
  labelKey: string;
  type: string;
  autocomplete: string;
  /** A value that passes validation. */
  valid: string;
};

type AuthRoute = {
  key: string;
  path: string;
  testId: string;
  titleKey: string;
  descriptionKey: string;
  submitKey: string;
  fields: readonly FieldCase[];
  /** The error each field shows when the form is submitted empty. */
  emptyErrors: Record<string, string>;
  /** Cross-links (AC-A4): test ID, label key, and target path. */
  links: readonly { testId: string; labelKey: string; path: string }[];
};

const ORGANIZATION: FieldCase = {
  testId: "organization",
  labelKey: "auth.fields.organization",
  type: "text",
  autocomplete: "organization",
  valid: "acme",
};

const EMAIL: FieldCase = {
  testId: "email",
  labelKey: "auth.fields.email",
  type: "email",
  autocomplete: "email",
  valid: "ada@example.com",
};

const SIGN_IN: AuthRoute = {
  key: "sign-in",
  path: "/auth/sign-in",
  testId: "page-auth-sign-in",
  titleKey: "auth.signIn.title",
  descriptionKey: "auth.signIn.description",
  submitKey: "auth.signIn.submit",
  fields: [
    ORGANIZATION,
    EMAIL,
    {
      testId: "password",
      labelKey: "auth.fields.password",
      type: "password",
      autocomplete: "current-password",
      valid: "correct horse battery",
    },
  ],
  emptyErrors: {
    organization: "auth.validation.organizationRequired",
    email: "auth.validation.emailRequired",
    password: "auth.validation.passwordRequired",
  },
  links: [
    { testId: "auth-link-forgot-password", labelKey: "auth.signIn.forgotPasswordLink", path: "/auth/forgot-password" },
  ],
};

const FORGOT_PASSWORD: AuthRoute = {
  key: "forgot-password",
  path: "/auth/forgot-password",
  testId: "page-auth-forgot-password",
  titleKey: "auth.forgotPassword.title",
  descriptionKey: "auth.forgotPassword.description",
  submitKey: "auth.forgotPassword.submit",
  // Organization and email (multi-tenant workspaces spec §7.4). What a submit shows, whatever the
  // API answers, is in `team.spec.ts` (spec §11 S7 AC 3).
  fields: [ORGANIZATION, EMAIL],
  emptyErrors: { organization: "auth.validation.organizationRequired", email: "auth.validation.emailRequired" },
  links: [{ testId: "auth-link-sign-in", labelKey: "auth.forgotPassword.backToSignIn", path: "/auth/sign-in" }],
};

const AUTH_ROUTES: readonly AuthRoute[] = [SIGN_IN, FORGOT_PASSWORD];

function field(page: Page, testId: string): Locator {
  return page.getByTestId(`field-${testId}`);
}

/** AC-A1: the auth layout with the theme's wordmark, the theme toggle, and the locale switcher, and no sidebar. */
async function expectAuthLayout(app: AppDriver, route: AuthRoute): Promise<void> {
  const { page } = app;
  await expect(page.getByTestId("auth-layout")).toBeVisible();
  await expect(page.getByTestId("app-sidebar")).toHaveCount(0);
  await expect(page.getByTestId("app-header")).toHaveCount(0);
  await expect(page.getByRole("main")).toHaveCount(1);

  const [shown, hidden, src] =
    app.theme === "dark"
      ? ["auth-wordmark-dark-theme", "auth-wordmark-light-theme", "/veytor-wordmark-light.svg"]
      : ["auth-wordmark-light-theme", "auth-wordmark-dark-theme", "/veytor-wordmark-dark.svg"];
  const wordmark = page.getByTestId(shown);
  await expect(wordmark).toBeVisible();
  await expect(wordmark).toHaveAttribute("src", src);
  expect(await wordmark.evaluate((image: HTMLImageElement) => image.complete && image.naturalWidth > 0)).toBe(true);
  await expect(page.getByTestId(hidden)).toBeHidden();
  await expect(page.getByTestId("auth-home")).toHaveAccessibleName(app.t("shell.home"));
  await expect(page.getByTestId("theme-toggle")).toBeVisible();
  await expect(page.getByTestId("locale-switcher")).toBeVisible();

  const card = page.getByTestId(route.testId);
  await expect(card).toBeVisible();
  await expect(card.getByRole("heading", { level: 1 })).toHaveText(app.t(route.titleKey));
  await expect(card).toHaveAccessibleName(app.t(route.titleKey));
  await expect(card.getByText(app.t(route.descriptionKey))).toBeVisible();
  await expect(page.getByTestId("auth-submit")).toHaveText(app.t(route.submitKey));
}

/** AC-A5 and labels: each input's type, autocomplete, and accessible name. */
async function expectFieldAttributes(app: AppDriver, route: AuthRoute): Promise<void> {
  const inputs = app.page.getByTestId("auth-form").locator("input");
  await expect(inputs).toHaveCount(route.fields.length);
  for (const spec of route.fields) {
    const input = field(app.page, spec.testId);
    await expect(input).toHaveAttribute("type", spec.type);
    await expect(input).toHaveAttribute("autocomplete", spec.autocomplete);
    await expect(input).toHaveAccessibleName(app.t(spec.labelKey));
    await expect(input).not.toHaveAttribute("aria-invalid", "true");
  }
}

/** AC-A2: a field shows the translated error, is marked invalid, and points at the error by `aria-describedby`. */
async function expectFieldError(app: AppDriver, testId: string, messageKey: string): Promise<void> {
  const { page } = app;
  const input = field(page, testId);
  const error = page.getByTestId(`field-${testId}-error`);
  const message = app.t(messageKey);
  await expect(error).toHaveText(message);
  await expect(input).toHaveAttribute("aria-invalid", "true");
  const errorId = await error.getAttribute("id");
  expect(errorId, `${testId} error id`).toBeTruthy();
  const describedBy = ((await input.getAttribute("aria-describedby")) ?? "").split(/\s+/);
  expect(describedBy, `${testId} aria-describedby`).toContain(errorId);
  await expect(input).toHaveAccessibleDescription(new RegExp(message.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

test.describe("Auth shells", () => {
  for (const route of AUTH_ROUTES) {
    test(`${route.path} renders its form shell in the auth layout`, async ({ app, page }, testInfo) => {
      await app.open(route.path, { layout: "auth" });
      await expect(page).toHaveURL(route.path);

      await expectAuthLayout(app, route);
      await expectFieldAttributes(app, route);
      await app.expectGlobalCriteria(route.titleKey);
      await screenshot(page, `auth-${route.key}-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    });

    test(`${route.path} shows translated field errors linked by aria-describedby`, async ({ app, page }, testInfo) => {
      await app.open(route.path, { layout: "auth" });
      const requestsBefore = app.monitor.requests.length;

      await page.getByTestId("auth-submit").click();
      for (const spec of route.fields) {
        await expectFieldError(app, spec.testId, route.emptyErrors[spec.testId] ?? "");
      }
      // The first invalid field takes focus, so a keyboard user lands on what to fix.
      await expect(field(page, route.fields[0]?.testId ?? "")).toBeFocused();

      // An email that is not an address gets its own message.
      await field(page, "email").fill("not-an-email");
      await page.getByTestId("auth-submit").click();
      await expectFieldError(app, "email", "auth.validation.emailInvalid");

      // The organization hint stays linked next to the error.
      await expect(field(page, "organization")).toHaveAccessibleDescription(
        new RegExp(app.t("auth.fields.organizationHint").replace(/[.*+?^${}()|[\]\\]/g, "\\$&")),
      );

      await app.expectGlobalCriteria(route.titleKey);
      expect(app.monitor.requests.slice(requestsBefore), "requests on an invalid submit").toEqual([]);
      await screenshot(page, `auth-${route.key}-errors-${testInfo.project.name}.png`, (name) =>
        testInfo.outputPath(name),
      );
    });
  }

  test("the auth pages link to each other", async ({ app, page }) => {
    await app.open(SIGN_IN.path, { layout: "auth" });

    // Sign-in links to forgot password, which links back to sign-in (AC-A4). There is no sign-up
    // page (multi-tenant workspaces spec §11 S2, AC 7).
    await expect(page.getByTestId("auth-link-sign-up")).toHaveCount(0);
    await expect(page.locator('a[href*="sign-up"]')).toHaveCount(0);
    for (const target of [FORGOT_PASSWORD]) {
      const link = SIGN_IN.links.find(({ path }) => path === target.path);
      expect(link, `sign-in links to ${target.path}`).toBeDefined();
      await expect(page.getByTestId(link?.testId ?? "")).toHaveText(app.t(link?.labelKey ?? ""));
      await page.getByTestId(link?.testId ?? "").click();
      await expect(page).toHaveURL(target.path);
      await expectAuthLayout(app, target);
      await expect(page).toHaveTitle(app.t("common.titleTemplate", { page: app.t(target.titleKey) }));

      const [back] = target.links;
      await expect(page.getByTestId(back?.testId ?? "")).toHaveText(app.t(back?.labelKey ?? ""));
      await page.getByTestId(back?.testId ?? "").click();
      await expect(page).toHaveURL(SIGN_IN.path);
      await expectAuthLayout(app, SIGN_IN);
    }
    await app.expectGlobalCriteria(SIGN_IN.titleKey);

    // The wordmark leads to the app, which sends a signed-out visitor back to sign-in.
    await page.getByTestId("auth-home").click();
    await expect(page).toHaveURL("/auth/sign-in?redirect=%2F");
    await expectAuthLayout(app, SIGN_IN);
    await expect(page.getByTestId("app-sidebar")).toHaveCount(0);
    expect(app.monitor.consoleErrors).toEqual([]);
  });

  test("/auth opens sign-in", async ({ app, page }) => {
    await app.open("/auth", { layout: "auth" });
    await expect(page).toHaveURL(SIGN_IN.path);
    await expectAuthLayout(app, SIGN_IN);
    await app.expectGlobalCriteria(SIGN_IN.titleKey);
  });

  test("the theme toggle and locale switcher work in the auth layout, errors included", async ({ app, page }) => {
    await app.open(SIGN_IN.path, { layout: "auth" });
    await page.getByTestId("auth-submit").click();
    await expectFieldError(app, "email", "auth.validation.emailRequired");

    // Keyboard only: the toggle takes a --ring focus ring and Enter switches the theme.
    const other = app.theme === "dark" ? "light" : "dark";
    // The invalid submit focused the first field, the organization; Shift+Tab walks back to the
    // header controls.
    await expect(field(page, "organization")).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await expect(page.getByTestId("theme-toggle")).toBeFocused();
    await expect.poll(() => focusRingUsesRingToken(page)).toBe(true);
    await page.keyboard.press("Enter");
    await app.expectTheme(other);
    await expect(page.getByTestId(`auth-wordmark-${other}-theme`)).toBeVisible();

    // Switching the locale re-translates the page, the title, and the visible errors.
    const otherLocale = app.locale === "en-US" ? "pt-BR" : "en-US";
    await app.switchLocale(otherLocale);
    const title = translate(otherLocale, SIGN_IN.titleKey);
    await expect(page.getByTestId("page-auth-sign-in").getByRole("heading", { level: 1 })).toHaveText(title);
    await expect(page.getByTestId("field-email-error")).toHaveText(
      translate(otherLocale, "auth.validation.emailRequired"),
    );
    await expect(page).toHaveTitle(translate(otherLocale, "common.titleTemplate", { page: title }));
    expect(app.monitor.consoleErrors).toEqual([]);
    expect(app.monitor.pageErrors).toEqual([]);
  });
});
