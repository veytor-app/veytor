import type { Page } from "@playwright/test";

import { type AppDriver, expect } from "./app-test";

export async function openCandidate(page: Page, app: AppDriver, unit: string, name: string, id: string) {
  await app.open("/candidates");
  const current = page.getByTestId("business-unit-current-name");
  await expect(current).toBeVisible();
  const currentText = await current.textContent();
  if (currentText !== name) {
    await page.getByTestId("business-unit-switcher-trigger").click();
    await page.getByTestId(`business-unit-option-${unit}`).click();
    await expect(current).toHaveText(name);
  }
  await app.open(`/candidates/${id}`);
}
