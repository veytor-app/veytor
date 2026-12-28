import { expect, type Locator, type Page } from "@playwright/test";

/**
 * Starts an action, lets its `method` request to `url` get no answer, and expects the page to say
 * `text`. The server never sees the request, so the scenario can then do the action for real.
 */
export async function loseAnswer(
  page: Page,
  {
    url,
    method,
    act,
    message,
    text,
  }: {
    url: string;
    method: string;
    act: () => Promise<unknown>;
    message: Locator;
    text: string;
  },
) {
  const drop: Parameters<Page["route"]>[1] = (route) =>
    route.request().method() === method ? route.abort() : route.fallback();
  await page.route(url, drop);
  await act();
  await expect(message).toContainText(text);
  await page.unroute(url, drop);
}
