/**
 * The page behind the link of a WhatsApp screening message (screening spec §7.13). The links come
 * from the messages the API really sent to the channel inspector.
 */
import { type APIRequestContext, type Page, request } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { screeningAccountFor } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { e2ePorts } from "./support/editions";
import type { AppLocale } from "./support/locale-bundles";
import { inspectorAccount } from "./support/screening";
import { OwnerApi } from "./support/team-api";

type Schema = components["schemas"];
type Sent = { id: string; to: string; text: string };

const PROJECTS = ["en-US-light", "en-US-dark", "pt-BR-light", "pt-BR-dark"];
const STOP_WORD = { "en-US": "STOP", "pt-BR": "PARAR" } as const;
const PRIVACY_CONTACT = "privacy@example.com";

const api = (app: AppDriver) => new URL("v1/screening/current", app.monitor.apiBase).href;

async function sentTo(inspector: APIRequestContext, number: string): Promise<Sent[]> {
  const response = await inspector.get("/inspector/messages");
  const body = (await response.json()) as { messages: Sent[] };
  return body.messages.filter((message) => message.to.replace("+", "") === number.replace("+", ""));
}

/** The `count`th message to `number`, and the link it carries. */
async function message(inspector: APIRequestContext, number: string, count: number) {
  await expect.poll(async () => (await sentTo(inspector, number)).length).toBeGreaterThanOrEqual(count);
  const sent = (await sentTo(inspector, number))[count - 1] as Sent;
  const link = /https?:\/\/\S+\/screening\/open#token=[A-Za-z0-9_-]+/.exec(sent.text)?.[0];
  expect(link, sent.text).toBeTruthy();
  return { id: sent.id, link: link as string };
}

/** A job in Brazil with a screening question, and the organization's WhatsApp account. */
async function arrange(owner: OwnerApi, index: number) {
  const provider = inspectorAccount(index);
  const languages = { "en-US": "en_US", "pt-BR": "pt_BR" };
  const account = await owner.write<{ id: string }>("post", "/v1/messaging/accounts", {
    kind: "whatsapp",
    display_name: "Recruiting",
    sender_id: provider.phoneNumberId,
    provider_account_id: provider.businessAccountId,
    access_secret: provider.accessToken,
    webhook_secret: provider.appSecret,
    templates: {
      opening: { name: "screening_opening", languages },
      resume: { name: "screening_resume", languages },
    },
  });
  const units = await owner.read<Schema["BusinessUnitList"]>("/v1/business-units");
  const unit = units.business_units[0]?.id;
  expect(unit).toBeTruthy();
  const jobs = `/v1/business-units/${unit}/jobs`;
  const job = await owner.write<{ id: string }>("post", jobs, {
    title: "Support Analyst",
    description: "Answer customers.",
    contract_type: "clt",
    location_country_code: "BR",
    location_subdivision_code: "BR-SP",
    requirements_json: {
      criteria: [{ name: "Portuguese", description: "Native.", weight: 100, must_have: true }],
    },
  });
  const submitted = await owner.write<{ pending_approval: { id: string } }>("post", `${jobs}/${job.id}/submit`);
  await owner.write("post", `${jobs}/${job.id}/approve`, { approval_id: submitted.pending_approval.id });
  await owner.write("put", `${jobs}/${job.id}/screening-questions`, {
    questions: [{ text: "Which shifts can you work?", criteria: [{ text: "Names at least one shift" }] }],
  });

  const start = async (number: string, locale: AppLocale) => {
    const candidate = await owner.write<{ id: string }>("post", `/v1/business-units/${unit}/candidates`, {
      full_name: "Sam Example",
      phone: number,
      locale,
    });
    const application = await owner.write<{ id: string }>("post", `${jobs}/${job.id}/applications`, {
      candidate_id: candidate.id,
    });
    await owner.write("post", `/v1/business-units/${unit}/applications/${application.id}/screening-sessions`, {
      contact_attestation: true,
    });
  };
  const reply = async (inspector: APIRequestContext, number: string, button: "1" | "2", context: string) => {
    const response = await inspector.post("/inspector/whatsapp/inbound", {
      data: { account_id: account.id, phone_number_id: provider.phoneNumberId, from: number, button, context },
    });
    expect(((await response.json()) as { status: number }).status).toBe(200);
  };
  return { unit: unit as string, start, reply };
}

/** Opens a link of a message, as the candidate does: no session, a first visit. */
async function openLink(app: AppDriver, link: string) {
  // A link that differs only in its fragment would load nothing: each one is a fresh visit.
  await app.page.goto("about:blank");
  await app.page.goto(link);
  await expect(app.page.getByTestId("auth-layout")).toBeVisible();
  await app.expectTheme(app.theme);
}

async function audit(app: AppDriver, page: Page, locale: AppLocale) {
  await app.monitor.idle();
  app.monitor.expectNoErrorResponses();
  expect(app.monitor.pageErrors).toEqual([]);
  expect(app.monitor.foreignRequests()).toEqual([]);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
  await expectLocalizedStrings(page, locale);
  await animationsFinished(page);
  expect(await findContrastFailures(page)).toEqual([]);
  // REL-07 and a phone's width: nothing scrolls sideways.
  expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)).toBeLessThanOrEqual(0);
}

/** Everything the page tells a candidate whose screening is open. */
async function expectPage(app: AppDriver, page: Page, locale: AppLocale, choice: string) {
  await expect(page.getByTestId("screening-job-title")).toHaveText("Support Analyst");
  await expect(page.getByTestId("screening-state")).toHaveText(app.t("screeningPage.open"));
  await expect(page.getByTestId("screening-choice")).toContainText(app.t(`screeningPage.choice.${choice}`));
  await expect(page.getByTestId("screening-people-review")).toHaveText(app.t("screeningPage.choice.peopleReview"));
  await expect(page.getByTestId("screening-stop")).toContainText(STOP_WORD[locale]);
  await expect(page.getByTestId("screening-withdraw")).toContainText(app.t("screeningPage.withdraw.portal"));
  for (const kind of ["privacy", "ai_scoring", "interview_recording"]) {
    const notice = page.getByTestId(`screening-notice-${kind}`);
    await expect(notice).toBeVisible();
    await expect(notice).not.toContainText("{");
  }
  await expect(page.locator("main :is(form, input, textarea, button)")).toHaveCount(0);
}

test("the link of each message opens the privacy notices without a sign-in", async ({
  app,
  appLocale,
  baseURL,
  page,
}, testInfo) => {
  const index = PROJECTS.indexOf(testInfo.project.name);
  expect(index).toBeGreaterThanOrEqual(0);
  const owner = await OwnerApi.signIn(baseURL as string, screeningAccountFor(testInfo.project.name));
  const inspector = await request.newContext({ baseURL: `http://127.0.0.1:${e2ePorts().inspectorPort}` });
  const screening = await arrange(owner, index);
  const [first, second] = [`+551198765${index}001`, `+551198765${index}002`];
  await page.setViewportSize({ width: 390, height: 844 });

  await screening.start(first, appLocale);
  const opening = await message(inspector, first, 1);
  const urls: string[] = [];
  const consoleLines: string[] = [];
  page.on("request", (sent) => urls.push(sent.url()));
  page.on("console", (line) => consoleLines.push(line.text()));
  await openLink(app, opening.link);
  await expectPage(app, page, appLocale, "pending");
  await expect(page.getByTestId("screening-privacy-contact")).toHaveCount(0);

  // The token leaves the address bar, and is in no storage, request URL, or log line.
  const token = new URL(opening.link).hash.replace("#token=", "");
  await expect.poll(() => new URL(page.url()).hash).toBe("");
  const stored = await page.evaluate(() =>
    JSON.stringify([{ ...localStorage }, { ...sessionStorage }, document.cookie]),
  );
  expect(stored).not.toContain(token);
  // The first is the document itself, whose fragment the browser never sends.
  expect(urls.filter((url) => url.includes(token) && url !== opening.link)).toEqual([]);
  expect(consoleLines.join("\n")).not.toContain(token);
  await audit(app, page, appLocale);
  await page.screenshot({ path: testInfo.outputPath("screening-page.png"), fullPage: true });
  await page.keyboard.press("Tab");
  await page.keyboard.press("Tab");
  await expect(page.getByTestId("screening-portal-link")).toBeFocused();

  // The acknowledgement of a `2`, with a privacy contact.
  await owner.write("patch", `/v1/business-units/${screening.unit}`, { privacy_contact_email: PRIVACY_CONTACT });
  await screening.reply(inspector, first, "2", opening.id);
  const declined = await message(inspector, first, 2);
  await openLink(app, declined.link);
  await expectPage(app, page, appLocale, "declined");
  await expect(page.getByTestId("screening-privacy-contact")).toContainText(PRIVACY_CONTACT);
  await audit(app, page, appLocale);

  // The acknowledgement of a `1` that no enrolled number backs.
  await screening.start(second, appLocale);
  const other = await message(inspector, second, 1);
  await screening.reply(inspector, second, "1", other.id);
  const unverified = await message(inspector, second, 2);
  await openLink(app, unverified.link);
  await expectPage(app, page, appLocale, "unverified");

  // A recorded grant, and an ended screening, over the page's real answer.
  let ended: Schema["CurrentScreening"]["ai_consents_ended"] = [];
  await page.route("**/v1/screening/current", async (route) => {
    const response = await route.fetch();
    const body = (await response.json()) as Schema["CurrentScreening"];
    await route.fulfill({
      response,
      json: { ...body, ai_review: "granted", ai_review_refusal: null, ai_consents_ended: ended, open: false },
    });
  });
  await openLink(app, unverified.link);
  await expect(page.getByTestId("screening-choice")).toContainText(app.t("screeningPage.choice.granted"));
  await expect(page.getByTestId("screening-state")).toHaveText(app.t("screeningPage.ended"));
  await expect(page.getByTestId(/^screening-consent-ended-/)).toHaveCount(0);
  await audit(app, page, appLocale);

  // The same grant after a withdrawal: the recorded choice stays, and the page says which
  // consent is no longer active.
  ended = ["ai_scoring", "interview_recording"];
  await openLink(app, unverified.link);
  await expect(page.getByTestId("screening-choice")).toContainText(app.t("screeningPage.choice.granted"));
  for (const purpose of ended) {
    await expect(page.getByTestId(`screening-consent-ended-${purpose}`)).toHaveText(
      app.t(`screeningPage.choice.ended.${purpose}`),
    );
  }
  await audit(app, page, appLocale);
  await page.screenshot({ path: testInfo.outputPath("screening-page-consent-ended.png"), fullPage: true });
  await page.unrouteAll();

  await inspector.dispose();
  await owner.dispose();
});

test("a link that cannot be used says so, without a way to the staff sign-in", async ({ app, appLocale, page }) => {
  app.monitor.expectErrorResponse({ url: api(app), status: 400 });
  for (const link of ["/screening/open#token=nonsense", "/screening/open"]) {
    await app.page.goto("about:blank");
    await page.goto(link);
    // No answer names a language here, so the page is in the browser's stored one.
    if (appLocale !== "en-US") await app.switchLocale(appLocale);
    await expect(page.getByTestId("screening-invalid")).toContainText(app.t("screeningPage.invalid.body"));
    await expect(page.locator("a[href]")).toHaveCount(0);
  }
  await audit(app, page, appLocale);
});

for (const failure of ["an unavailable service", "a lost connection", "too many requests"] as const) {
  test(`${failure} offers to try again, and never calls the link invalid`, async ({ app, page }) => {
    const status = failure === "an unavailable service" ? 503 : 429;
    if (failure === "a lost connection") app.monitor.expectFailedRequest(api(app));
    else app.monitor.expectErrorResponse({ url: api(app), status });
    app.monitor.expectErrorResponse({ url: api(app), status: 400 });
    await page.route("**/v1/screening/current", (route) =>
      failure === "a lost connection"
        ? route.abort("connectionreset")
        : route.fulfill({
            status,
            contentType: "application/problem+json",
            body: JSON.stringify({ type: "about:blank", title: failure, status }),
          }),
    );
    await page.goto("/screening/open#token=any-token");
    await expect(page.getByTestId("screening-page-error")).toBeVisible();
    await expect(page.getByTestId("screening-invalid")).toHaveCount(0);

    // The retry reaches the API, which refuses this made-up token.
    await page.unrouteAll();
    await page.getByTestId("screening-page-error-retry").click();
    await expect(page.getByTestId("screening-invalid")).toBeVisible();
  });
}
