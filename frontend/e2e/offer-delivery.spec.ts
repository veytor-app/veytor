import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { openJob } from "./support/pipeline-job";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

/** A screenshot taken while a dialog or the drawer still animates in is faded or clipped. */
const settled = (page: Page) =>
  page.evaluate(async () => {
    const finite = document
      .getAnimations()
      .filter((animation) => animation.effect?.getComputedTiming().iterations !== Number.POSITIVE_INFINITY);
    await Promise.all(finite.map((animation) => animation.finished));
  });

// The offer itself is synthetic: a contact correction after approval, a 429, a 503 and a missing
// clipboard cannot all be produced on demand by the live server.
test("the drawer names a changed contact, a busy server and a link that cannot be copied", async ({
  account,
  app,
  page,
}, testInfo) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  const unit = await owner.createUnit(`Offers ${randomUUID().slice(0, 8)}`);
  const recruiter = await owner.createUser("offer-recruiter", "member", [
    { business_unit_id: unit, role: "recruiter" },
  ]);
  const manager = await owner.createUser("offer-manager", "member", [
    { business_unit_id: unit, role: "hiring_manager" },
  ]);
  const email = `offer-${randomUUID()}@example.com`;
  const candidateId = await owner.createCandidate(unit, {
    fullName: `Offer Candidate ${randomUUID().slice(0, 8)}`,
    email,
    locale: app.locale,
  });
  const job = await openJob(app, unit, recruiter, manager);
  const added = await page.request.post(
    new URL(`v1/business-units/${unit}/jobs/${job.id}/applications`, app.monitor.apiBase).toString(),
    { headers: { Origin: origin }, data: { candidate_id: candidateId } },
  );
  expect(added.status(), "add the application").toBe(201);
  const { id: application }: { id: string } = await added.json();

  // `navigator.clipboard` does not exist on a plain HTTP origin.
  await page.addInitScript(() => Object.defineProperty(navigator, "clipboard", { value: undefined }));

  const offerId = randomUUID();
  const now = "2026-01-05T12:00:00Z";
  const offer: Schema["Offer"] = {
    id: offerId,
    application_id: application,
    job_id: job.id,
    job_opening_id: randomUUID(),
    candidate: { id: candidateId, full_name: "Offer Candidate" },
    status: "approved",
    revision: 1,
    contract_type: { id: "clt", label: "CLT" },
    start_date: null,
    currency: "BRL",
    base_salary_cents: 1_200_000,
    salary_period: "month",
    sign_on_bonus_cents: null,
    variable_pay_target_cents: null,
    additional_terms: null,
    letter_body: null,
    rendered_letter: null,
    letter_sha256: null,
    pay_findings: [],
    approvers: [],
    approvals_history: [],
    submitted_by: null,
    submitted_at: now,
    recipient: { has_email: true, email, tag: "tag", changed_since_submission: true },
    approved_at: now,
    expires_in_days: 7,
    sent_at: null,
    expires_at: null,
    answer: null,
    deliveries: [],
    link_delivery: null,
    created_by: { kind: "user", id: randomUUID() },
    created_at: now,
    updated_at: now,
  };
  const api = (path: string) => new URL(`v1/business-units/${unit}/${path}`, app.monitor.apiBase).toString();
  await page.route(api(`applications/${application}/offers`), (route) => route.fulfill({ json: { items: [offer] } }));
  const send = api(`offers/${offerId}/send`);
  let refusal = { status: 429, wait: "30" };
  // A busy server names itself: an untyped `503` reads as a send that may have happened.
  await page.route(send, (route) =>
    route.fulfill({
      status: refusal.status,
      headers: { "Retry-After": refusal.wait },
      ...(refusal.status === 503 && {
        contentType: "application/problem+json",
        body: JSON.stringify({
          type: "urn:talvoro:problem:service-unavailable",
          title: "Service unavailable",
          status: 503,
        }),
      }),
    }),
  );
  await page.route(api(`offers/${offerId}/share`), (route) =>
    route.fulfill({ json: { url: `${origin}/offer/open#synthetic`, offer } }),
  );

  const drawer = `${job.path}?application=${application}`;
  await app.open(job.path);
  await page.goto(drawer);

  await test.step("the send confirmation says that the contact changed", async () => {
    await page.getByTestId("offer-send").click();
    const warning = page.getByTestId("offer-confirm-contact-changed");
    await expect(warning).toContainText(app.t("offers.confirm.contactChanged"));
    await expect(warning).toContainText(email);
    await settled(page);
    await page.screenshot({ path: testInfo.outputPath("send-contact-changed.png") });
  });

  await test.step("a rate limit and a busy server name the wait", async () => {
    app.monitor.expectErrorResponse({ url: send, status: 429 });
    await page.getByTestId("offer-confirm-submit").click();
    await expect(page.getByTestId("offer-action-error")).toHaveText(
      app.t("offers.errors.rateLimited_other", { count: "30" }),
    );
    refusal = { status: 503, wait: "5" };
    app.monitor.expectErrorResponse({ url: send, status: 503 });
    await page.getByTestId("offer-send").click();
    await page.getByTestId("offer-confirm-submit").click();
    await expect(page.getByTestId("offer-action-error")).toHaveText(app.t("offers.errors.busy_other", { count: "5" }));
  });

  await test.step("a shared link made before the change is not said to work", async () => {
    offer.status = "sent_to_candidate";
    offer.link_delivery = "shared";
    await page.reload();
    await expect(page.getByTestId("offer-delivery-link")).toHaveText(app.t("offers.delivery.sharedEarlier"));
    await expect(page.getByTestId("offer-delivery-contact-changed")).toHaveText(
      app.t("offers.delivery.contactChanged"),
    );
    await settled(page);
    await page.getByTestId("offer-delivery-contact-changed").scrollIntoViewIfNeeded();
    await page.screenshot({ path: testInfo.outputPath("delivery-contact-changed.png") });
  });

  await test.step("without a clipboard the link is selected for copying by hand", async () => {
    await page.getByTestId("offer-share").click();
    await page.getByTestId("offer-confirm-submit").click();
    await page.getByTestId("offer-share-copy").click();
    await expect(page.getByTestId("offer-share-copy-status")).toHaveText(app.t("offers.share.failed"));
    const link = page.getByTestId("offer-share-url");
    await expect(link).toBeFocused();
    expect(
      await link.evaluate((input: HTMLInputElement) =>
        input.value.slice(input.selectionStart ?? 0, input.selectionEnd ?? 0),
      ),
    ).toBe(`${origin}/offer/open#synthetic`);
    await settled(page);
    await page.screenshot({ path: testInfo.outputPath("share-copy-failed.png") });
  });

  await test.step("an unchanged contact shows no warning", async () => {
    offer.recipient.changed_since_submission = false;
    await page.reload();
    await expect(page.getByTestId("offer-delivery-link")).toHaveText(app.t("offers.delivery.shared"));
    await expect(page.getByTestId("offer-delivery-contact-changed")).toHaveCount(0);
  });
});
