/**
 * Candidate PII masking in the browser (consent, privacy, and AI audit spec §9 S9 AC 4; multi-tenant
 * spec §3, §9.1), against the Enterprise Edition API (`support/editions.ts`): a `client_reviewer`
 * of an external-client unit sees each candidate's name shortened to the given name and the
 * initial of the last name, and no email or phone, on the candidates list and the candidate's page.
 * The owner arranges the scenario through the API: an external-client unit, a candidate, and the
 * client reviewer invited and accepted through the emailed link. Nothing is stubbed.
 *
 * Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import type { Page } from "@playwright/test";

import { enterpriseAccountFor } from "./support/accounts";
import { expect, test } from "./support/app-test";
import { candidatesListRequests } from "./support/candidates";
import { enterpriseAppOrigin } from "./support/editions";
import { OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

// Every page of this file is served with the Enterprise API behind it.
test.use({ baseURL: enterpriseAppOrigin() });

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

test.describe("Candidate PII masking (Enterprise)", () => {
  test("a client reviewer of an external-client unit sees shortened names and no emails on the candidate pages", async ({
    app,
    page,
  }, testInfo) => {
    test.setTimeout(180_000);
    const account = enterpriseAccountFor(testInfo.project.name);
    const origin = app.monitor.appOrigin;
    expect(origin, "the Enterprise origin").toBe(enterpriseAppOrigin());
    const suffix = randomUUID().slice(0, 8);
    // Three words: the reviewer sees the first and the initial of the last, "Ana S.".
    const fullName = `Ana Maria${suffix} Souza`;
    const shortName = "Ana S.";
    const email = uniqueEmail(account, "candidate");
    const phone = "+5511912345678";

    const linkedinUrl = `https://www.linkedin.com/in/candidate-${suffix}`;
    const taxId = { kind: "cpf", value: "529.982.247-25" };
    const owner = await OwnerApi.signIn(origin, account);
    const unitId = await owner.createUnit(`Client Globex ${suffix}`, { externalClient: true });
    const candidateId = await owner.createCandidate(unitId, {
      fullName,
      email,
      phone,
      linkedinUrl,
      taxId,
      locale: app.locale,
    });
    const reviewer = await owner.createUser("client-reviewer", "member", [
      { business_unit_id: unitId, role: "client_reviewer" },
    ]);
    await owner.dispose();
    const listed = () => candidatesListRequests(app.monitor);
    const candidateUrl = new URL(
      `v1/business-units/${unitId}/candidates/${candidateId}`,
      app.monitor.apiBase,
    ).toString();

    /** Neither the full name, nor the email, nor the phone is anywhere on the page. */
    async function expectNoCandidatePii(): Promise<void> {
      const text = (await page.locator("body").textContent()) ?? "";
      expect(text).not.toContain(email);
      expect(text).not.toContain(fullName);
      expect(text).not.toContain(`Maria${suffix}`);
      expect(text).not.toContain(phone);
      expect(text).not.toContain(linkedinUrl);
      expect(text).not.toContain(taxId.value);
      expect(await page.content()).not.toContain(email);
    }

    await test.step("the candidates list shows the shortened name and hides the email", async () => {
      await signInAs(page, origin, reviewer);
      app.signedIn();
      await app.open("/candidates");
      await expect(page.getByTestId("page-candidates").getByRole("heading", { level: 1 })).toHaveText(
        app.t("nav.candidates"),
      );
      // A client reviewer reads candidates; only `candidates.manage` adds them.
      await expect(page.getByTestId("candidate-create")).toHaveCount(0);
      const row = page.getByTestId(`candidate-row-${candidateId}`);
      await expect(row.getByTestId("candidate-row-name")).toHaveText(shortName);
      await expect(row.getByTestId("candidate-row-name")).toHaveAttribute("data-masked", "true");
      // The tooltip shows the masked name too, never the full one.
      await expect(row.getByTestId("candidate-row-link")).toHaveAttribute("title", shortName);
      await expect(row.getByTestId("candidate-row-email")).toHaveText(app.t("candidates.masked"));
      for (const field of ["email", "phone", "linkedin_url", "tax_id"]) {
        await expect(row.getByTestId(`candidate-row-${field}`)).toHaveAttribute("data-masked", "true");
      }
      await expect(row.getByTestId("candidate-row-consent-ai_scoring-status")).toHaveText(
        app.t("privacy.consents.status.none"),
      );
      await expectNoCandidatePii();
      await app.expectGlobalCriteria("nav.candidates", { apiRequests: listed() });
      await screenshot(page, `candidates-masked-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    });

    await test.step("the candidate's page shows the shortened name and hides the email and phone", async () => {
      const answered = page.waitForResponse(
        (response) => response.url() === candidateUrl && response.request().method() === "GET",
      );
      await page.getByTestId(`candidate-row-${candidateId}`).getByTestId("candidate-row-link").click();
      expect((await answered).status()).toBe(200);
      const root = page.getByTestId("page-candidate");
      await expect(root).toHaveAttribute("data-candidate-id", candidateId);
      await expect(root).toHaveAttribute("data-masked", "true");
      await expect(page.getByTestId("candidate-heading")).toHaveText(shortName);
      await expect(root.getByText(app.t("candidates.detail.maskedNote"))).toBeVisible();
      for (const field of ["candidate-email", "candidate-phone", "candidate-linkedin_url", "candidate-tax_id"]) {
        await expect(page.getByTestId(field)).toHaveText(app.t("candidates.masked"));
        await expect(page.getByTestId(field)).toHaveAttribute("data-masked", "true");
      }
      // A client reviewer neither manages candidates nor reads the AI audit log.
      await expect(page.getByTestId("candidate-requests-restricted")).toBeVisible();
      await expect(page.getByTestId("candidate-ai-restricted")).toBeVisible();
      await expectNoCandidatePii();
      await app.expectGlobalCriteria("candidates.detail.pageTitle", {
        apiRequests: [
          ...listed(),
          candidateUrl,
          `${candidateUrl}/applications`,
          `${candidateUrl}/documents`,
          `${candidateUrl}/resume-parses`,
        ],
      });
      await screenshot(page, `candidate-masked-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    });
  });
});
