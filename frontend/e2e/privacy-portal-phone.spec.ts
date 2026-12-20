import { expect, test } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { phoneDeliveries } from "./support/phone-delivery";
import { OwnerApi } from "./support/team-api";
import { randomInt } from "node:crypto";

test.beforeEach(async ({ page }) => {
  await useOwnClientAddress(page);
});

test("recovery clears the fragment and masks the code", async ({ app, account, page }) => {
  await app.open(`/privacy/${account.organizationSlug}/recover#fixture-handle`, { layout: "auth" });
  await expect(page.getByTestId("page-privacy-recover")).toBeVisible();
  await expect.poll(() => new URL(page.url()).hash.length).toBe(0);
  await expect(page.getByTestId("portal-code")).toHaveAttribute("type", "password");
  await expect(page.getByTestId("portal-phone")).toHaveCount(0);
});

test("an unknown phone receives no message and sees the same code form and help", async ({ app, account, page }) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const organization_id = await owner.organizationId();
    const destination = `+55119${randomInt(10000000, 100000000)}`;
    app.monitor.expectErrorResponse({ url: new URL("v1/portal/me", app.monitor.apiBase).href, status: 401 });
    await app.open(`/privacy/${account.organizationSlug}`, { layout: "auth" });
    await page.getByTestId("portal-phone-option").click();
    await page.getByTestId("portal-phone").fill(destination);
    const help = page.getByTestId("portal-code-help");
    await expect(help).toBeVisible();
    const before = (await help.textContent()) ?? "";
    expect(before.trim()).not.toBe("");
    await phoneDeliveries(
      { organization_id, destination, kind: "code" },
      async () => {
        const accepted = page.waitForResponse(
          (response) =>
            response.request().method() === "POST" &&
            response.url() === new URL("v1/portal/codes", app.monitor.apiBase).href,
        );
        await page.getByTestId("portal-code-request").click();
        const response = await accepted;
        expect(response.status()).toBe(202);
        expect(response.request().postDataJSON()).toEqual({
          organization_slug: account.organizationSlug,
          phone: destination,
          locale: app.locale,
        });
      },
      0,
    );
    await expect(page.getByTestId("portal-code")).toBeVisible();
    await expect(help).toHaveText(before);
    await expect(page.getByTestId("portal-code")).toHaveAttribute("type", "password");
    await expect(page.getByTestId("page-privacy-recover")).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});
