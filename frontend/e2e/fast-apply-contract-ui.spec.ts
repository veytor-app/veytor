import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { expectLocalizedStrings, PageMonitor } from "./support/audits";
import {
  type FastApplyFixtureOptions,
  fastApplyFixture,
  fastApplyFixtureCode,
  fastApplyForm,
  fastApplyIntake,
  fastApplyStaffPaths,
  fastApplyFixtureIds as ids,
  installFastApplyFixture,
} from "./support/fast-apply";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { actOffline } from "./support/offline";
import { installPipelineFixture, pipelineFixtureIds as pipeline, pipelineFixture } from "./support/pipeline";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});
scenario.use({ viewport: { width: 390, height: 844 } });

const applyPath = `/careers/${ids.organizationSlug}/jobs/${ids.job}/apply`;

async function openForm(
  page: Page,
  locale: AppOptions["appLocale"],
  options?: FastApplyFixtureOptions,
  beforeLoad?: () => Promise<unknown>,
) {
  await installFastApplyFixture(page, options);
  await beforeLoad?.();
  await page.goto(applyPath);
  await expect(page.getByTestId("apply-form")).toBeVisible();
  if (locale !== "en-US") {
    await chooseLocale(page, locale);
    await expect(page.locator("html")).toHaveAttribute("lang", locale);
  }
}

async function fill(page: Page) {
  await page.getByTestId("apply-full_name").fill("Example Candidate");
  await page.getByTestId("apply-resume").setInputFiles({
    name: "resume.jpg",
    mimeType: "image/jpeg",
    buffer: Buffer.from([0xff, 0xd8, 0xff, 0xe0]),
  });
  await page.getByTestId(`apply-question-${ids.question}-yes`).check();
}

scenario("applies by email, with no consent ticked", async ({ page, appLocale }, testInfo) => {
  await openForm(page, appLocale);
  await expect(page.getByTestId("apply-contact-toggle")).toHaveCount(0);
  await expect(page.getByTestId("apply-consent-ai_scoring")).not.toBeChecked();
  await expect(page.getByTestId("apply-consent-talent_pool")).not.toBeChecked();
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-error-email")).toHaveText(
    translate(appLocale, "jobs.fastApply.errors.emailRequired"),
  );
  await fill(page);
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await expect(page.getByTestId(/^apply-error-/)).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("apply-form.png"), fullPage: true });
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-reference")).toHaveText("0123-ABCD");
  await expect(page.getByTestId("apply-receipt-text")).toHaveText(translate(appLocale, "jobs.fastApply.receipt.email"));
  await expect(page.getByTestId("apply-code")).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("apply-receipt.png"), fullPage: true });
});

scenario("applies by phone and confirms with the code", async ({ page, appLocale, baseURL }) => {
  const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
  await openForm(page, appLocale, { contact: "phone" });
  await page.getByTestId("apply-contact-toggle").click();
  await expect(page.getByTestId("apply-email")).toHaveCount(0);
  await fill(page);
  await page.getByTestId("apply-phone").fill("+1 202 555 0100");
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-receipt-text")).toHaveText(translate(appLocale, "jobs.fastApply.receipt.phone"));
  expect(monitor.consoleErrors).toEqual([]);
  await page.getByTestId("apply-code").fill("000000");
  await page.getByTestId("apply-code-confirm").click();
  await expect(page.getByTestId("apply-code-error")).toHaveText(
    translate(appLocale, "jobs.fastApply.code.errors.code"),
  );
  await page.getByTestId("apply-code-resend").click();
  await expect(page.getByTestId("apply-code-status")).toHaveText(translate(appLocale, "jobs.fastApply.code.resent"));
  await page.getByTestId("apply-code").fill(fastApplyFixtureCode);
  await page.getByTestId("apply-code-confirm").click();
  await expect(page.getByTestId("confirmation-consent-none_ticked")).toBeVisible();
  await expectLocalizedStrings(page, appLocale);
});

scenario("keeps the referral and the job board on the way back to the job", async ({ page }) => {
  await installFastApplyFixture(page);
  await page.goto(`${applyPath}?ref=fixture-ref&utm_source=fixture-board`);
  const back = page.getByTestId("apply-back");
  await expect(back).toHaveAttribute("href", /[?&]ref=fixture-ref(&|$)/);
  await expect(back).toHaveAttribute("href", /[?&]utm_source=fixture-board(&|$)/);
});

for (const codeConsent of ["not_recorded", "portal_only"] as const) {
  scenario(`says what happened to the consent: ${codeConsent}`, async ({ page, appLocale }) => {
    await openForm(page, appLocale, { contact: "phone", codeConsent });
    await page.getByTestId("apply-contact-toggle").click();
    await fill(page);
    await page.getByTestId("apply-phone").fill("+1 202 555 0100");
    await page.getByTestId("apply-submit").click();
    await page.getByTestId("apply-code").fill(fastApplyFixtureCode);
    await page.getByTestId("apply-code-confirm").click();
    await expect(page.getByTestId(`confirmation-consent-${codeConsent}`)).toHaveText(
      translate(appLocale, `jobs.fastApply.outcome.${codeConsent}`).replace("{{organization}}", "Northstar"),
    );
  });
}

scenario("shows the new consent state in the portal after a confirmation", async ({ page, appLocale }) => {
  let confirmed = false;
  const notice = { version: 1, sha256: "a".repeat(64), text: "Fixture notice." };
  const none = { status: "none" } as const;
  const overview = (): components["schemas"]["PortalMe"] => ({
    session_reference: "fixture-session",
    signed_in_with: "email_link",
    can_grant_consent: true,
    candidate: { full_name: "Example Candidate", email: "candidate@example.test", locale: "en-US" },
    consents: {
      ai_scoring: confirmed ? { status: "active", since: "2026-01-01T09:00:00Z" } : none,
      interview_recording: none,
      talent_pool: none,
    },
    controller: { organization_name: "Northstar", business_unit_name: "Engineering", country_code: "US" },
    notices: { privacy: notice, ai_scoring: notice, interview_recording: notice, talent_pool: notice },
    profile: { response_days: { export: 15, erasure: 15, review: 15 }, retention_until: "2028-01-01T09:00:00Z" },
    requests: [],
    ai_evaluations: [],
  });
  await openForm(page, appLocale);
  await page.route(
    ({ pathname }) => pathname === "/v1/portal/me",
    (route) => route.fulfill({ json: overview() }),
  );
  await page.route(
    ({ pathname }) => pathname.endsWith(`/application-submissions/${ids.submission}/confirmation`),
    async (route) => {
      confirmed = true;
      await route.fallback();
    },
  );
  // Redeeming the link opens the fixture's session, which the portal home then reads.
  await page.goto(`/privacy/${ids.organizationSlug}/confirm#token=fixture-link`);
  await expect(page.getByTestId(`submission-${ids.submission}`)).toBeVisible();
  // A portal sign-in also records which organization it opened, and the portal home requires it.
  const record = {
    organizationSlug: ids.organizationSlug,
    organizationName: "Northstar",
    businessUnitName: "Engineering",
  };
  await page.evaluate(
    (value) => {
      // biome-ignore lint/suspicious/noDocumentCookie: the app reads this same first-party cookie.
      document.cookie = `veytor_portal_org=${value}; Path=/privacy; SameSite=Strict`;
    },
    encodeURIComponent(JSON.stringify(record)),
  );
  await page.goto(`/privacy/${ids.organizationSlug}`);
  const card = page.getByTestId("consent-card-ai_scoring");
  await expect(card).toHaveAttribute("data-status", "none");
  const confirmSubmission = () => page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await actOffline(
    page,
    confirmSubmission,
    page.getByTestId("submission-error"),
    translate(appLocale, "errors.notSent"),
  );
  // A confirmation whose answer is lost stays unconfirmed through a later offline attempt.
  await page.route(
    ({ pathname }) => pathname.endsWith(`/application-submissions/${ids.submission}/confirmation`),
    (route) => route.abort("connectionreset"),
    { times: 1 },
  );
  const unconfirmed = translate(appLocale, "jobs.fastApply.toConfirm.unconfirmed");
  await confirmSubmission();
  await expect(page.getByTestId("submission-error")).toHaveText(unconfirmed);
  await actOffline(page, confirmSubmission, page.getByTestId("submission-error"), unconfirmed);
  await page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await expect(page.getByTestId("confirmation-consent-granted")).toBeVisible();
  await expect(card).toHaveAttribute("data-status", "active");
});

scenario("opens the language menu again right after a choice", async ({ page, appLocale }) => {
  const other = appLocale === "en-US" ? "pt-BR" : "en-US";
  await openForm(page, appLocale);
  // Holds any closing animation, so the second click lands while the menu is still closing.
  await page.addStyleTag({
    content: "[data-slot=dropdown-menu-content][data-state=closed] { animation-duration: 10s !important; }",
  });
  await chooseLocale(page, other);
  await expect(page.locator("html")).toHaveAttribute("lang", other);
  await page.getByTestId("locale-switcher").click();
  await expect(page.getByTestId("locale-switcher")).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByTestId(`locale-option-${other}`)).toHaveAttribute("aria-checked", "true");
});

for (const noticeVersion of [1, 2]) {
  const outcome =
    noticeVersion === 1 ? "keeps the tick when the notice did not change" : "clears the tick when the notice changed";
  scenario(`${outcome} across a language switch`, async ({ page, appLocale }) => {
    const other = appLocale === "en-US" ? "pt-BR" : "en-US";
    await openForm(page, appLocale);
    await fill(page);
    await page.getByTestId("apply-consent-ai_scoring").check();
    // The other language's form is read after the choice, so it can carry a newer notice.
    await page.route(
      (url) => url.pathname.endsWith("/application-form") && url.searchParams.get("locale") === other,
      (route) => {
        const purposes = fastApplyForm.privacy.purposes.map(({ purpose, notice }) => ({
          purpose,
          notice: { ...notice, version: purpose === "ai_scoring" ? noticeVersion : notice.version },
        }));
        return route.fulfill({ json: { ...fastApplyForm, privacy: { ...fastApplyForm.privacy, purposes } } });
      },
    );
    await chooseLocale(page, other);
    await expect(page.locator("html")).toHaveAttribute("lang", other);
    await expect(page.getByTestId("apply-submit")).toBeEnabled();
    const tick = page.getByTestId("apply-consent-ai_scoring");
    if (noticeVersion === 1) {
      await expect(tick).toBeChecked();
      await expect(page.getByTestId("apply-notice-changed")).toHaveCount(0);
    } else {
      await expect(tick).not.toBeChecked();
      await expect(page.getByTestId("apply-notice-changed")).toHaveText(
        translate(other, "jobs.fastApply.errors.noticeChanged"),
      );
    }
    await expect(page.getByTestId(`apply-question-${ids.question}-yes`)).toBeChecked();
  });
}

scenario("keeps the fields and the file when the questions changed", async ({ page, appLocale }) => {
  await openForm(page, appLocale, { submitProblem: { status: 409, type: "form-changed" } });
  await fill(page);
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-error")).toHaveText(translate(appLocale, "jobs.fastApply.errors.formChanged"));
  await expect(page.getByTestId(`apply-question-${ids.question}-yes`)).not.toBeChecked();
  await expect(page.getByTestId("apply-email")).toHaveValue("candidate@example.test");
  await page.getByTestId(`apply-question-${ids.question}-no`).check();
  // The file is still chosen, so answering again is all it takes.
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-reference")).toBeVisible();
});

scenario("lists from the emailed link and confirms only on request", async ({ page, appLocale, baseURL }, testInfo) => {
  const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
  await openForm(page, appLocale);
  await page.goto(`/privacy/${ids.organizationSlug}/confirm#token=fixture-link`);
  await expect(page.getByTestId(`submission-${ids.submission}`)).toBeVisible();
  await expect(page).not.toHaveURL(/token/);
  await expect(page.getByTestId("submission-linked")).toBeVisible();
  await expect(page.getByTestId("submission-reference")).toHaveText("0123-ABCD");
  await expect(page.getByTestId("to-confirm-result")).toHaveCount(0);
  await expectLocalizedStrings(page, appLocale);
  await page.screenshot({ path: testInfo.outputPath("to-confirm.png"), fullPage: true });
  await page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await expect(page.getByTestId("confirmation-consent-granted")).toBeVisible();
  await expect(page.getByTestId("to-confirm-done")).toBeVisible();
  expect(monitor.consoleErrors).toEqual([]);
  await page.getByTestId("to-confirm-sign-out").click();
  await expect(page).toHaveURL(new RegExp(`/privacy/${ids.organizationSlug}(\\?|$)`));
});

scenario("says that a closed job deleted the submission", async ({ page, appLocale }) => {
  await openForm(page, appLocale, { jobClosed: true });
  await page.goto(`/privacy/${ids.organizationSlug}/confirm#token=fixture-link`);
  await page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await expect(page.getByTestId("to-confirm-jobClosed")).toHaveText(
    translate(appLocale, "jobs.fastApply.code.errors.jobClosed"),
  );
  await expect(page.getByTestId(`submission-${ids.submission}`)).toHaveCount(0);
});

scenario("keeps what was typed when the other language fails to load", async ({ page, appLocale }, testInfo) => {
  const other = appLocale === "en-US" ? "pt-BR" : "en-US";
  await openForm(page, appLocale);
  await fill(page);
  await page.getByTestId("apply-consent-ai_scoring").check();
  let failing = true;
  await page.route(
    (url) => url.pathname.endsWith("/application-form") && url.searchParams.get("locale") === other,
    (route) => (failing ? route.fulfill({ status: 500 }) : route.fulfill({ json: fastApplyForm })),
  );
  await chooseLocale(page, other);
  await expect(page.getByTestId("apply-language-error")).toContainText(
    translate(other, "jobs.fastApply.languageFailed"),
  );
  await expect(page.getByTestId("apply-submit")).toBeDisabled();
  await expect(page.getByTestId("apply-full_name")).toHaveValue("Example Candidate");
  await expect(page.getByTestId(`apply-question-${ids.question}-yes`)).toBeChecked();
  await expect(page.getByTestId("apply-consent-ai_scoring")).toBeChecked();
  await expect(page.getByTestId("apply-resume")).toHaveJSProperty("files.length", 1);
  await page.screenshot({ path: testInfo.outputPath("apply-language-error.png"), fullPage: true });
  failing = false;
  await page.getByTestId("apply-language-error-retry").click();
  await expect(page.getByTestId("apply-submit")).toBeEnabled();
  await expect(page.getByTestId("apply-language-error")).toHaveCount(0);
  await expect(page.getByTestId("apply-full_name")).toHaveValue("Example Candidate");
});

scenario(
  "says that the job is gone when it stops being public before a language switch",
  async ({ page, appLocale }, testInfo) => {
    const other = appLocale === "en-US" ? "pt-BR" : "en-US";
    await openForm(page, appLocale);
    await fill(page);
    await page.route(
      (url) => url.pathname.endsWith("/application-form"),
      (route) => route.fulfill({ status: 404 }),
    );
    await chooseLocale(page, other);
    await expect(page.getByTestId("apply-not-found")).toContainText(translate(other, "jobs.careers.notFoundTitle"));
    await expect(page.getByTestId("apply-form")).toHaveCount(0);
    await expect(page.getByTestId("apply-language-error")).toHaveCount(0);
    await page.screenshot({ path: testInfo.outputPath("apply-not-found.png"), fullPage: true });
  },
);

scenario("says that the outcome is unknown when no answer arrives", async ({ page, appLocale }, testInfo) => {
  await openForm(page, appLocale);
  await page.route(
    ({ pathname }) => pathname.endsWith("/applications"),
    (route) => route.abort(),
  );
  await fill(page);
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-error")).toHaveText(
    translate(appLocale, "jobs.fastApply.errors.unknownOutcome"),
  );
  await page.screenshot({ path: testInfo.outputPath("apply-unknown-outcome.png"), fullPage: true });
});

scenario(
  "says that nothing was sent when it starts offline, and sends nothing on reconnect",
  async ({ page, appLocale }, testInfo) => {
    await openForm(page, appLocale);
    await fill(page);
    await page.getByTestId("apply-email").fill("candidate@example.test");
    let sent = 0;
    page.on("request", (request) => {
      if (request.url().endsWith("/applications") && request.method() === "POST") sent += 1;
    });
    await page.context().setOffline(true);
    await page.getByTestId("apply-submit").click();
    await expect(page.getByTestId("apply-error")).toHaveText(translate(appLocale, "jobs.fastApply.errors.offline"));
    await page.screenshot({ path: testInfo.outputPath("apply-offline.png"), fullPage: true });
    await page.context().setOffline(false);
    // The form and the chosen file stay, so one more press sends the one application.
    await page.getByTestId("apply-submit").click();
    await expect(page.getByTestId("apply-reference")).toHaveText("0123-ABCD");
    expect(sent).toBe(1);
  },
);

scenario("keeps a lost submission unknown through an offline attempt", async ({ page, appLocale }) => {
  await openForm(page, appLocale);
  await fill(page);
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await page.route("**/applications", (route) => route.abort("connectionreset"), { times: 1 });
  const submit = () => page.getByTestId("apply-submit").click();
  const error = page.getByTestId("apply-error");
  const unknown = translate(appLocale, "jobs.fastApply.errors.unknownOutcome");
  await submit();
  await expect(error).toHaveText(unknown);
  await actOffline(page, submit, error, unknown);
});

for (const written of ["2024", "true", "1e5", "12345678901234567890"]) {
  scenario(`sends the attribution as the link writes it: ${written}`, async ({ page }) => {
    await installFastApplyFixture(page);
    await page.goto(`${applyPath}?ref=${written}&utm_source=${written}`);
    await fill(page);
    await page.getByTestId("apply-email").fill("candidate@example.test");
    await expect(page.getByTestId("apply-back")).toHaveAttribute(
      "href",
      new RegExp(`\\?ref=${written}&utm_source=${written}$`),
    );
    const request = page.waitForRequest((sent) => sent.url().endsWith("/applications") && sent.method() === "POST");
    await page.getByTestId("apply-submit").click();
    const body = (await request).postData() ?? "";
    expect(body).toContain(`"referral_code":"${written}"`);
    expect(body).toContain(`"utm_source":"${written}"`);
  });
}

scenario("ties each error to its control", async ({ page }) => {
  await openForm(page, "en-US");
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-resume")).toHaveAttribute(
    "aria-describedby",
    "apply-resume-hint apply-error-resume",
  );
  await expect(page.getByTestId(`apply-question-${ids.question}`)).toHaveAttribute(
    "aria-describedby",
    `apply-error-${ids.question}`,
  );
});

for (const type of ["notice-changed", "form-changed"] as const) {
  scenario(`says ${type} once, until the person chooses again`, async ({ page, appLocale }) => {
    // Every notice is longer than a phone screen, as real ones are.
    const long = (text: string) => Array.from({ length: 40 }, () => text).join("\n\n");
    let refused = false;
    await openForm(page, appLocale, { submitProblem: { status: 409, type } }, () =>
      page.route(
        ({ pathname }) => pathname.endsWith("/application-form"),
        (route) =>
          route.fulfill({
            json: {
              ...fastApplyForm,
              // The reload after the refusal reads newer texts.
              form_revision: refused ? "newer-revision" : fastApplyForm.form_revision,
              privacy: {
                ...fastApplyForm.privacy,
                privacy_notice: { ...fastApplyForm.privacy.privacy_notice, version: refused ? 2 : 1 },
                purposes: fastApplyForm.privacy.purposes.map(({ purpose, notice }) => ({
                  purpose,
                  notice: { ...notice, text: long(notice.text) },
                })),
              },
            },
          }),
      ),
    );
    await fill(page);
    await page.getByTestId("apply-email").fill("candidate@example.test");
    refused = true;
    await page.getByTestId("apply-submit").click();
    const [section, key] =
      type === "notice-changed"
        ? (["apply-notice-changed", "noticeChanged"] as const)
        : (["apply-questions-changed", "formChanged"] as const);
    const message = page.getByText(translate(appLocale, `jobs.fastApply.errors.${key}`));
    await expect(page.getByTestId(section)).toBeInViewport();
    await expect(page.getByTestId(section)).toBeFocused();
    await expect(message).toHaveCount(1);
    if (type === "notice-changed") await page.getByTestId("apply-consent-ai_scoring").check();
    else await page.getByTestId(`apply-question-${ids.question}-no`).check();
    await expect(message).toHaveCount(0);
  });
}

scenario("words a lost confirmation of a talent pool request as a request", async ({ page, appLocale }) => {
  await openForm(page, appLocale, { talentPoolEntry: true });
  await page.goto(`/privacy/${ids.organizationSlug}/confirm#token=fixture-link`);
  await page.route(
    ({ pathname }) => pathname.endsWith(`/application-submissions/${ids.submission}/confirmation`),
    (route) => route.abort("connectionreset"),
    { times: 1 },
  );
  await page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await expect(page.getByTestId("submission-error")).toHaveText(
    translate(appLocale, "jobs.fastApply.toConfirm.unconfirmedTalentPool"),
  );
});

scenario("drops the pending card at once while the list reloads", async ({ page, appLocale }) => {
  await openForm(page, appLocale);
  await page.goto(`/privacy/${ids.organizationSlug}/confirm#token=fixture-link`);
  await expect(page.getByTestId(`submission-${ids.submission}`)).toBeVisible();
  // The reload is held until the page has been checked.
  let release = () => {};
  const released = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(
    ({ pathname }) => pathname.endsWith("/application-submissions"),
    async (route) => {
      await released;
      await route.fallback();
    },
  );
  await page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await expect(page.getByTestId("to-confirm-result")).toBeVisible();
  await expect(page.getByTestId(`submission-${ids.submission}`)).toHaveCount(0);
  release();
});

scenario("says that an expired submission can no longer be confirmed", async ({ page, appLocale }, testInfo) => {
  await openForm(page, appLocale, { expired: true });
  await page.goto(`/privacy/${ids.organizationSlug}/confirm#token=fixture-link`);
  await page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await expect(page.getByTestId("to-confirm-gone")).toHaveText(translate(appLocale, "jobs.fastApply.code.errors.gone"));
  await expect(page.getByTestId(`submission-${ids.submission}`)).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("to-confirm-gone.png"), fullPage: true });
});

scenario.describe("for staff", () => {
  scenario.use({ viewport: { width: 1440, height: 900 } });

  scenario("shows the intake drops, the intake details, and the resume", async ({ page, appLocale }, testInfo) => {
    const fetchPipeline = pipelineFixture(1);
    const fetchFastApply = fastApplyFixture();
    const staff = async (path: string) => {
      const response = await fetchFastApply(new Request(new URL(path, "http://fixture.test")));
      return response.json();
    };
    const me: components["schemas"]["Me"] = {
      business_units: [
        {
          id: pipeline.businessUnit,
          name: "Engineering",
          archived: false,
          country_code: "US",
          currency_code: "USD",
          distance_unit: "mi",
          is_external_client: false,
        },
      ],
      organization: { id: pipeline.businessUnit, name: "Example", slug: "example" },
      edition: "community",
      enterprise_modules: [],
      permissions: {
        organization: ["organization.read"],
        business_units: { [pipeline.businessUnit]: ["applications.read", "candidates.read", "jobs.read"] },
      },
      user: { id: pipeline.candidate, org_role: "owner", display_name: "Example Recruiter", email: "r@example.test" },
    };
    await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
    await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
    await installPipelineFixture(page, async (request) => {
      const { pathname } = new URL(request.url);
      if (pathname.endsWith("/intake-drops")) {
        const drops: components["schemas"]["JobIntakeDrops"] = await staff(fastApplyStaffPaths.drops);
        return Response.json({ ...drops, confirmation_email_ceiling_reached_at: "2026-01-01T09:00:00Z" });
      }
      const response = await fetchPipeline(request);
      if (!pathname.endsWith(`/applications/${pipeline.application}`)) return response;
      const intake: components["schemas"]["ApplicationIntake"] = {
        ...fastApplyIntake,
        knockout_flagged: true,
        submissions: fastApplyIntake.submissions.map((submission) => ({
          ...submission,
          // A masked contact field arrives as null.
          submitted_contact: { ...submission.submitted_contact, email: null, phone: "+12025550100" },
          identity_mismatch: ["full_name"],
          duplicate_hints: [{ candidate_id: ids.candidate, keys: ["phone"] }],
        })),
      };
      return Response.json({ ...(await response.json()), intake });
    });
    // The first list is older than the submission: the drawer reads it again by itself.
    let documentReads = 0;
    await page.route("**/candidates/*/documents", async (route) => {
      const list: components["schemas"]["CandidateDocumentList"] = await staff(fastApplyStaffPaths.documents);
      documentReads += 1;
      return route.fulfill({ json: documentReads === 1 ? { ...list, items: [] } : list });
    });
    await page.goto(`/jobs/${pipeline.job}/pipeline`);
    await expect(page.getByTestId("pipeline-board")).toBeVisible();
    if (appLocale !== "en-US") {
      await chooseLocale(page, appLocale);
      await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
    }
    await expect(page.getByTestId("intake-drop-expired")).toHaveText(
      translate(appLocale, "jobs.fastApply.drops.reasons.expired_other").replace("{{count}}", "2"),
    );
    await expect(page.getByTestId("intake-ceiling")).toContainText(
      translate(appLocale, "jobs.fastApply.drops.ceiling"),
    );
    await page.goto(`/jobs/${pipeline.job}/pipeline?application=${pipeline.application}`);
    await expect(page.getByTestId("application-intake")).toBeVisible();
    await expect(page.getByTestId("intake-knockout-flag")).toBeVisible();
    await expect(page.getByTestId("intake-source")).toContainText(
      translate(appLocale, "jobs.fastApply.intake.sources.career_site"),
    );
    await expect(page.getByTestId("intake-mismatch")).toContainText(
      translate(appLocale, "jobs.fastApply.intake.fields.full_name"),
    );
    await expect(page.getByTestId(`intake-duplicate-${ids.candidate}`)).toHaveAttribute(
      "href",
      `/candidates/${ids.candidate}`,
    );
    await expect(page.getByTestId("intake-contact-phone")).toBeVisible();
    await expect(page.getByTestId("intake-contact-email")).toHaveCount(0);
    await expect(page.getByTestId(`document-download-${ids.document}`)).toBeVisible();
    await page.screenshot({ path: testInfo.outputPath("intake-drawer.png") });
  });

  scenario("lists the resume on the candidate page", async ({ page, appLocale }, testInfo) => {
    const me: components["schemas"]["Me"] = {
      business_units: [
        {
          id: ids.businessUnit,
          name: "Engineering",
          archived: false,
          country_code: "US",
          currency_code: "USD",
          distance_unit: "mi",
          is_external_client: false,
        },
      ],
      organization: { id: ids.businessUnit, name: "Example", slug: "example" },
      edition: "community",
      enterprise_modules: [],
      permissions: {
        organization: ["organization.read"],
        business_units: { [ids.businessUnit]: ["candidates.read"] },
      },
      user: { id: ids.candidate, org_role: "member", display_name: "Example Recruiter", email: "r@example.test" },
    };
    const none: components["schemas"]["ConsentStateBody"] = { status: "none" };
    const candidate: components["schemas"]["CandidateBody"] = {
      id: ids.candidate,
      business_unit_id: ids.businessUnit,
      full_name: "Example Candidate",
      email: "candidate@example.test",
      locale: "en-US",
      consents: { ai_scoring: none, interview_recording: none, talent_pool: none },
      job_preferences: null,
      masked_fields: [],
      phone_revision: 0,
      created_at: "2026-01-01T09:00:00Z",
      last_activity_at: "2026-01-01T09:00:00Z",
      retention_until: "2028-01-01T09:00:00Z",
      resume: null,
    };
    await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
    await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
    await installFastApplyFixture(page);
    await page.route(
      ({ pathname }) => pathname === `/v1/business-units/${ids.businessUnit}/candidates/${ids.candidate}`,
      (route) => route.fulfill({ json: candidate }),
    );
    await page.goto(`/candidates/${ids.candidate}`);
    await expect(page.getByTestId("candidate-documents")).toBeVisible();
    if (appLocale !== "en-US") {
      await chooseLocale(page, appLocale);
      await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
    }
    await expect(page.getByTestId("candidate-documents")).toContainText(
      translate(appLocale, "jobs.fastApply.documents.title"),
    );
    await expect(page.getByTestId(`candidate-document-${ids.document}`)).toContainText("resume.pdf");
    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await page.getByTestId("candidate-documents").scrollIntoViewIfNeeded();
      await expect(page.getByTestId(`document-download-${ids.document}`)).toBeInViewport();
      await page.screenshot({ path: testInfo.outputPath(`candidate-documents-${width}.png`) });
    }
    const download = page.waitForRequest((request) => request.url().endsWith(`/documents/${ids.document}/download`));
    await page.getByTestId(`document-download-${ids.document}`).click();
    expect((await download).method()).toBe("POST");
  });
});
