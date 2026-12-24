import { expect, type Page } from "@playwright/test";

import type { AppOptions } from "./app-test";

/** Picks a language in the language menu, as a person does. The caller asserts what follows. */
export async function chooseLocale(page: Page, locale: AppOptions["appLocale"]) {
  await page.getByTestId("locale-switcher").click();
  await expect(page.getByTestId("locale-menu")).toBeVisible();
  await page.getByTestId(`locale-option-${locale}`).click();
}
