import { expect, type Locator, type Page } from "@playwright/test";

/**
 * Starts an action while the browser is offline, expects the page to answer with `text`, and
 * reconnects. The action must end without a request: a sent one fails the page monitor.
 */
export async function actOffline(page: Page, act: () => Promise<unknown>, message: Locator, text: string) {
  await page.context().setOffline(true);
  await act();
  await expect(message).toContainText(text);
  await page.context().setOffline(false);
}
