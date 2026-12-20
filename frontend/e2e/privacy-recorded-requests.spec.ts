import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";

test("raising today's limit only increases the recovery allowance", async ({ page, app }) => {
  await useOwnClientAddress(page);
  const url = new URL("v1/privacy/code-channel", app.monitor.apiBase).href;
  const initial = page.waitForResponse(url);
  await app.open("/settings/privacy");
  const before: components["schemas"]["CodeChannelStatus"] = await (await initial).json();
  const lanes = ["public", "confirm", "notice", "recovery"] as const;
  for (const lane of lanes) {
    await expect(page.getByTestId(`channel-${lane}`)).toHaveText(
      app.t("channel.usage", {
        sent: String(before.lanes[lane].sent),
        allowance: String(before.lanes[lane].allowance),
      }),
    );
  }
  const today = before.today_ceiling + 1;
  await page.getByTestId("channel-today").fill(String(today));
  const raised = page.waitForResponse(`${url}/today`);
  await page.getByTestId("channel-today-save").click();
  const response = await raised;
  expect(response.status()).toBe(200);
  expect(response.request().postDataJSON()).toEqual({ today_ceiling: today });
  await expect(page.getByTestId("channel-saved")).toHaveText(app.t("channel.saved"));
  for (const lane of lanes) {
    const { sent, allowance } = before.lanes[lane];
    await expect(page.getByTestId(`channel-${lane}`)).toHaveText(
      app.t("channel.usage", {
        sent: String(sent),
        allowance: String(lane === "recovery" ? allowance + 1 : allowance),
      }),
    );
  }
  await app.expectGlobalCriteria("nav.settingsPrivacy", {
    apiRequests: [url, `${url}/today`, new URL("v1/privacy-requests", app.monitor.apiBase).href],
  });
});
