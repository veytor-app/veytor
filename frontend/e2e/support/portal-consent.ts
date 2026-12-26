// A candidate granting AI consent in the privacy portal, in a browser of their own.

import type { Browser } from "@playwright/test";

import { type AppDriver, expect } from "./app-test";
import { PageMonitor } from "./audits";
import { useOwnClientAddress as sendFromOwnAddress } from "./client-address";
import { emailedPortalLink } from "./mailpit";

export async function grantAiScoring(browser: Browser, app: AppDriver, email: string): Promise<void> {
  const context = await browser.newContext({ baseURL: app.monitor.appOrigin, colorScheme: app.theme });
  const page = await context.newPage();
  const monitor = new PageMonitor(page, app.monitor.appOrigin);
  await sendFromOwnAddress(page);
  try {
    const link = await emailedPortalLink(email, app.account.organizationSlug, 1);
    await page.goto(link.toString());
    await page.getByTestId("consent-grant-ai_scoring").click();
    await expect(page.getByTestId("consent-status-ai_scoring")).toHaveAttribute("data-status", "active");
    expect(monitor.pageErrors).toEqual([]);
  } finally {
    await context.close();
  }
}
