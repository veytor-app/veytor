// The application drawer's offer and assessment sections over board reloads. The HTTP responses are synthetic:
// the test decides when a reload answers, and with what.

import { expect, type Page, test } from "@playwright/test";

import type { components as Preview } from "../../openapi/assessment-contract.gen";
import type { components } from "../src/lib/api-types.gen";
import { type AppLocale, translate } from "./support/locale-bundles";
import { pipelineFixtureIds as ids, installPipelineFixture, pipelineFixture } from "./support/pipeline";

type Schema = components["schemas"];
type Offer = Schema["Offer"];
/** How the application read answers: as it is, or as a reload that the test controls. */
type Reload = "current" | "held" | "failing" | "erased" | "gone";

const unit = ids.businessUnit;
const user = "10000000-0000-4000-8000-000000000011";
const offerId = "10000000-0000-4000-8000-000000000012";
const replacementId = "10000000-0000-4000-8000-000000000014";
const link = "https://careers.example.test/offer#token=synthetic";
const at = "2026-01-01T00:00:00Z";
/** A read of the application that fails is made this often: once, then its two retries. */
const failedReadAttempts = 3;

type Submission = Preview["schemas"]["AssessmentSubmission"];
const assessmentLink = "https://careers.example.test/assessment#token=synthetic";

function submission(id: string, changes: Partial<Submission>): Submission {
  return {
    id,
    application_id: ids.application,
    candidate: { id: ids.candidate, full_name: "Example Candidate" },
    template: { id: "template", title: "Synthetic assessment", kind: "technical" },
    status: "invited",
    invited_by: {},
    invited_at: at,
    expires_at: "2026-01-08T00:00:00Z",
    invited_stage_id: ids.applied,
    invitation_email: "sent",
    link_version: 1,
    time_limit_minutes: 20,
    started_at: null,
    deadline_at: null,
    finalized_at: null,
    cancel_reason: null,
    advance_to_stage_id: null,
    passing_score: null,
    score: null,
    passed: null,
    knockout_flagged: null,
    progression: null,
    results_erased: false,
    results_voided: false,
    disc: null,
    disc_incomplete: false,
    ideal_disc: null,
    disc_distance: null,
    ...changes,
  };
}

function offer(status: Offer["status"]): Offer {
  return {
    id: offerId,
    application_id: ids.application,
    job_id: ids.job,
    job_opening_id: "10000000-0000-4000-8000-000000000013",
    status,
    revision: 1,
    additional_terms: null,
    answer: null,
    approvals_history: [],
    approved_at: null,
    approvers: [],
    base_salary_cents: 10_000_000,
    candidate: { id: ids.candidate, full_name: "Example Candidate" } as Offer["candidate"],
    contract_type: { id: "permanent", label: "Permanent" } as Offer["contract_type"],
    created_at: at,
    created_by: { kind: "user", id: user } as unknown as Offer["created_by"],
    currency: "USD",
    deliveries: [],
    expires_at: null,
    expires_in_days: 7,
    letter_body: "Synthetic letter",
    letter_sha256: null,
    link_delivery: null,
    pay_findings: [],
    recipient: {
      has_email: true,
      email: "candidate@example.test",
      changed_since_submission: false,
      tag: "synthetic-tag",
    },
    rendered_letter: null,
    salary_period: "year",
    sent_at: null,
    sign_on_bonus_cents: null,
    start_date: "2026-03-01",
    submitted_at: null,
    submitted_by: null,
    updated_at: at,
    variable_pay_target_cents: null,
  };
}

async function openDrawer(page: Page, status: Offer["status"], failTemplates = false) {
  // What the API answers for the assessment templates and writes.
  const assessments = { failTemplates, templateReads: 0, cancelled: 0 };
  const state: { reload: Reload; held: (() => void)[]; reads: number; unanswered: number; failures: number } = {
    reload: "current",
    held: [],
    reads: 0,
    unanswered: 0,
    failures: 0,
  };
  // What the API answers for the offers now, and whether each read of them was marked as background.
  // A `replacement` is the offer a colleague created after withdrawing the first one.
  const server = {
    status,
    revision: 1,
    replacement: false,
    replacementStatus: "draft" as Offer["status"],
    offerReads: [] as boolean[],
  };
  const me: Schema["Me"] = {
    business_units: [
      {
        id: unit,
        name: "Engineering",
        archived: false,
        country_code: "US",
        currency_code: "USD",
        distance_unit: "mi",
        is_external_client: false,
      },
    ],
    organization: { id: unit, name: "Example", slug: "example" },
    edition: "community",
    enterprise_modules: [],
    permissions: {
      organization: ["organization.read"],
      business_units: {
        [unit]: [
          "applications.read",
          "jobs.read",
          "offers.read",
          "offers.manage",
          "offers.approve",
          "assessments.read",
          "assessments.manage",
        ],
      },
    },
    user: { id: user, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
  };
  // The first route is the last resort: nothing here may reach a real API.
  await page.route("**/v1/**", (route) => route.fulfill({ status: 404, json: { status: 404 } }));
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  const fetch = pipelineFixture();
  /** The application read, answered as the test's reload says. */
  async function readApplication(request: Request) {
    if (state.reload === "held") await new Promise<void>((resolve) => state.held.push(resolve));
    if (state.reload === "failing") {
      state.failures += 1;
      return Response.json({ status: 500 }, { status: 500 });
    }
    if (state.reload === "gone") return Response.json({ status: 404 }, { status: 404 });
    const response = await fetch(request);
    if (state.reload !== "erased") return response;
    const application: Schema["PipelineApplication"] = await response.json();
    return Response.json({
      ...application,
      candidate: { id: ids.candidate, full_name: null, email: null, anonymized: true },
    });
  }
  await installPipelineFixture(page, async (request) => {
    if (!new URL(request.url).pathname.endsWith(`/applications/${ids.application}`)) return fetch(request);
    state.reads += 1;
    state.unanswered += 1;
    try {
      return await readApplication(request);
    } finally {
      state.unanswered -= 1;
    }
  });
  await page.route(`**/applications/${ids.application}/offers`, (route) => {
    server.offerReads.push(route.request().headers()["x-veytor-background"] === "1");
    // After an erasure the offers cannot be read again, so anything still shown comes from before it.
    return state.reload === "erased"
      ? route.fulfill({ status: 500, json: { status: 500 } })
      : route.fulfill({
          json: {
            items: server.replacement
              ? [
                  {
                    ...offer(server.replacementStatus),
                    id: replacementId,
                    approvers: [{ user_id: user, display_name: "Example Recruiter", decision: "pending" }],
                  },
                  offer("withdrawn"),
                ]
              : [
                  {
                    ...offer(server.status),
                    revision: server.revision,
                    approvers: [{ user_id: user, display_name: "Example Recruiter", decision: "pending" }],
                  },
                ],
          },
        });
  });
  await page.route(`**/applications/${ids.application}/assessments`, (route) => {
    const erased = state.reload === "erased";
    const result = submission("result", {
      status: "submitted",
      template: { id: "disc", title: "Synthetic DISC", kind: "disc" },
      disc: erased ? null : { d: 2500, i: 2500, s: 2500, c: 2500 },
      results_erased: erased,
    });
    return route.fulfill({ json: { items: [submission("open", {}), result] } });
  });
  await page.route("**/assessment-templates?*", (route) => {
    assessments.templateReads += 1;
    return assessments.failTemplates
      ? route.fulfill({ status: 500, json: { status: 500 } })
      : route.fulfill({ json: { items: [], next_cursor: null } });
  });
  await page.route("**/assessment-submissions/open/share", (route) => route.fulfill({ json: { url: assessmentLink } }));
  await page.route("**/assessment-submissions/open/cancel", (route) => {
    assessments.cancelled += 1;
    return route.fulfill({ json: submission("open", { status: "cancelled" }) });
  });
  await page.route(`**/offers/${offerId}/share`, (route) => route.fulfill({ json: { url: link } }));
  const locale: AppLocale = test.info().project.name.startsWith("pt-BR") ? "pt-BR" : "en-US";
  await page.addInitScript((value) => localStorage.setItem("veytor.locale", value), locale);
  await page.clock.install();
  await page.goto(`/jobs/${ids.job}/pipeline?application=${ids.application}`);
  await expect(page.getByTestId("offer-summary")).toBeVisible();
  // The fixture ends the stream, so only the 15-second poll reads the board again.
  await expect(page.getByTestId("pipeline-live-status")).toHaveAttribute("data-live", "false");

  /** Comes to the next poll, whose reload of the application answers as `reload` says. */
  async function poll(reload: Reload) {
    state.reload = reload;
    const before = state.reads;
    await expect
      .poll(async () => {
        await page.clock.fastForward(16_000);
        return state.reads;
      })
      .toBeGreaterThan(before);
  }

  function release(reload: Reload) {
    state.reload = reload;
    for (const resolve of state.held.splice(0)) resolve();
  }

  /** Lets the reload that `start` sets off fail with its retries, until the drawer says so. */
  async function failReload(start: () => unknown) {
    const before = state.failures;
    await start();
    // The clock is moved on for the retry delays only, and not while a read is being answered here,
    // because the next poll starts the read again and hides the error. The installed clock also
    // follows real time, so this makes that unlikely and does not rule it out.
    await expect
      .poll(
        async () => {
          if (state.failures - before < failedReadAttempts && state.unanswered === 0) {
            await page.clock.fastForward(1_000);
          }
          return state.failures - before;
        },
        { intervals: [100] },
      )
      .toBeGreaterThanOrEqual(failedReadAttempts);
    await expect(page.getByTestId("pipeline-application-error")).toBeVisible();
  }

  /** The reload stays unanswered, then fails with its retries, then succeeds; `check` holds throughout. */
  async function surviveReload(check: () => Promise<void>) {
    await poll("held");
    await expect(page.getByTestId("pipeline-application-loading")).toBeAttached();
    await check();
    await failReload(() => release("failing"));
    await check();
    await poll("current");
    await expect(page.getByTestId("pipeline-application-stage")).toBeAttached();
    await check();
  }

  return { poll, failReload, surviveReload, server, assessments, locale };
}

test("a reload of the application keeps the confirm dialog", async ({ page }) => {
  const drawer = await openDrawer(page, "approved");
  await page.getByTestId("offer-send").click();
  await drawer.surviveReload(() => expect(page.getByTestId("offer-confirm")).toBeVisible());
});

test("a reload of the application keeps what was typed in the offer editor", async ({ page }) => {
  const drawer = await openDrawer(page, "draft");
  await page.getByTestId("offer-edit").click();
  await page.getByTestId("field-offer-additional_terms").fill("Unsaved terms");
  await drawer.surviveReload(() =>
    expect(page.getByTestId("field-offer-additional_terms")).toHaveValue("Unsaved terms"),
  );
});

test("a reload of the application keeps the share link", async ({ page }) => {
  const drawer = await openDrawer(page, "sent_to_candidate");
  await page.getByTestId("offer-share").click();
  await page.getByTestId("offer-confirm-submit").click();
  await drawer.surviveReload(() => expect(page.getByTestId("offer-share-url")).toHaveValue(link));
});

test("a live refresh reads the offer again and keeps the confirm dialog", async ({ page }) => {
  const drawer = await openDrawer(page, "sent_to_candidate");
  await page.getByTestId("offer-withdraw").click();
  drawer.server.status = "accepted";
  drawer.server.offerReads = [];
  await drawer.poll("current");
  await expect(page.getByTestId("offer-status")).toHaveAttribute("data-status", "accepted");
  await expect(page.getByTestId("offer-confirm")).toBeVisible();
  expect(drawer.server.offerReads).not.toContain(false);
});

const openOnOldOffer = [
  {
    name: "editor",
    status: "draft",
    open: async (page: Page) => {
      await page.getByTestId("offer-edit").click();
      await page.getByTestId("field-offer-additional_terms").fill("Unsaved terms");
    },
    kept: (page: Page) => expect(page.getByTestId("field-offer-additional_terms")).toHaveValue("Unsaved terms"),
    blocked: "offer-editor-save",
    close: "offer-editor-cancel",
  },
  {
    name: "send dialog",
    status: "approved",
    open: (page: Page) => page.getByTestId("offer-send").click(),
    kept: (page: Page) => expect(page.getByTestId("offer-confirm")).toBeVisible(),
    blocked: "offer-confirm-submit",
    close: "offer-confirm-cancel",
  },
  {
    name: "share link",
    status: "sent_to_candidate",
    open: async (page: Page) => {
      await page.getByTestId("offer-share").click();
      await page.getByTestId("offer-confirm-submit").click();
    },
    kept: (page: Page) => expect(page.getByTestId("offer-share-url")).toHaveValue(link),
    blocked: "offer-share-copy",
    close: "offer-share-close",
  },
] as const;

for (const old of openOnOldOffer) {
  test(`a replaced offer keeps its open ${old.name} until it is closed`, async ({ page }) => {
    const drawer = await openDrawer(page, old.status);
    await old.open(page);
    drawer.server.replacement = true;
    await drawer.poll("current");
    await expect(page.getByTestId("offer-replaced")).toBeVisible();
    await old.kept(page);
    await expect(page.getByTestId(old.blocked)).toBeDisabled();
    await page.getByTestId(old.close).click();
    await expect(page.getByTestId("offer-summary")).toHaveAttribute("data-offer", replacementId);
    // The closed dialog leaves the page usable.
    await page.getByTestId("offer-edit").click();
    await expect(page.getByTestId("offer-replaced")).toHaveCount(0);
  });
}

const openOnOldRevision = [
  { action: "reject", status: "pending_approver" },
  { action: "send", status: "approved" },
  { action: "resend", status: "sent_to_candidate" },
] as const;

for (const { action, status } of openOnOldRevision) {
  test(`a new revision blocks the open ${action} dialog`, async ({ page }) => {
    const drawer = await openDrawer(page, status);
    const sent: unknown[] = [];
    await page.route(`**/offers/${offerId}/${action}`, (route) => {
      sent.push(route.request().postDataJSON());
      return route.fulfill({ json: offer(status) });
    });
    const comment = page.getByTestId("offer-reject-comment");
    const submit = page.getByTestId("offer-confirm-submit");
    await page.getByTestId(`offer-${action}`).click();
    if (action === "reject") await comment.fill("The salary is too low");
    await expect(submit).toBeEnabled();

    // A colleague recalls, edits and submits the same offer again.
    drawer.server.revision = 2;
    await drawer.poll("current");
    await expect(page.getByTestId("offer-revised")).toBeVisible();
    await expect(submit).toBeDisabled();
    if (action === "reject") await expect(comment).toHaveValue("The salary is too low");

    // Opened again, the dialog is about the revision that is on screen now.
    await page.getByTestId("offer-confirm-cancel").click();
    await page.getByTestId(`offer-${action}`).click();
    await expect(page.getByTestId("offer-revised")).toHaveCount(0);
    if (action === "reject") await comment.fill("Still too low");
    await submit.click();
    await expect(page.getByTestId("offer-confirm")).toHaveCount(0);
    expect(sent).toEqual([action === "reject" ? { revision: 2, comment: "Still too low" } : {}]);
  });
}

test("Approve takes one click while the revision is the one on screen", async ({ page }) => {
  const drawer = await openDrawer(page, "pending_approver");
  const sent: unknown[] = [];
  await page.route(`**/offers/${offerId}/approve`, (route) => {
    sent.push(route.request().postDataJSON());
    return route.fulfill({ json: offer("pending_approver") });
  });
  drawer.server.offerReads = [];
  await drawer.poll("current");
  await expect.poll(() => drawer.server.offerReads.length).toBeGreaterThan(0);
  await expect(page.getByTestId("offer-approve-revised")).toHaveCount(0);
  await page.getByTestId("offer-approve").click();
  await expect.poll(() => sent).toEqual([{ revision: 1, recipient_tag: "synthetic-tag" }]);
});

test("Approve waits for each new revision to be acknowledged", async ({ page }, testInfo) => {
  const drawer = await openDrawer(page, "pending_approver");
  const sent: unknown[] = [];
  await page.route(`**/offers/${offerId}/approve`, (route) => {
    sent.push(route.request().postDataJSON());
    return route.fulfill({ json: offer("pending_approver") });
  });
  const approve = page.getByTestId("offer-approve");
  for (const revision of [2, 3]) {
    // A colleague recalls, edits and submits the same offer again.
    drawer.server.revision = revision;
    await drawer.poll("current");
    await expect(page.getByTestId("offer-approve-revised")).toHaveText(
      translate(drawer.locale, "offers.approveRevised.message", { revision: String(revision) }),
    );
    await expect(approve).toBeDisabled();
    await page.getByTestId("offer-approve-acknowledge").scrollIntoViewIfNeeded();
    await page.screenshot({ path: testInfo.outputPath(`approve-revised-${revision}.png`) });
    await page.getByTestId("offer-approve-acknowledge").click();
    await expect(page.getByTestId("offer-approve-revised")).toHaveCount(0);
    await expect(approve).toBeEnabled();
  }
  expect(sent).toEqual([]);
  await approve.click();
  await expect.poll(() => sent).toEqual([{ revision: 3, recipient_tag: "synthetic-tag" }]);
});

test("Approve waits when another offer has taken the place of the one read", async ({ page }) => {
  const drawer = await openDrawer(page, "pending_approver");
  const sent: unknown[] = [];
  await page.route(`**/offers/${replacementId}/approve`, (route) => {
    sent.push(route.request().postDataJSON());
    return route.fulfill({ json: offer("pending_approver") });
  });
  // A colleague withdraws the offer, then creates and submits another, all between two reads.
  drawer.server.replacementStatus = "pending_approver";
  drawer.server.replacement = true;
  await drawer.poll("current");

  await expect(page.getByTestId("offer-summary")).toHaveAttribute("data-offer", replacementId);
  await expect(page.getByTestId("offer-approve-revised")).toHaveText(
    translate(drawer.locale, "offers.approveRevised.otherOfferMessage"),
  );
  const approve = page.getByTestId("offer-approve");
  await expect(approve).toBeDisabled();
  await page.getByTestId("offer-approve-acknowledge").click();
  await expect(approve).toBeEnabled();
  expect(sent).toEqual([]);
  await approve.click();
  await expect.poll(() => sent).toEqual([{ revision: 1, recipient_tag: "synthetic-tag" }]);
});

test("an offer the user withdraws, creates again and submits asks for no acknowledgement", async ({
  page,
}, testInfo) => {
  const drawer = await openDrawer(page, "draft");
  await page.route(`**/offers/${offerId}/withdraw`, (route) => {
    drawer.server.status = "withdrawn";
    return route.fulfill({ json: offer("withdrawn") });
  });
  await page.route(`**/applications/${ids.application}/offers`, (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    drawer.server.replacement = true;
    return route.fulfill({ status: 201, json: { ...offer("draft"), id: replacementId } });
  });
  await page.route(`**/offers/${replacementId}/submit`, (route) => {
    drawer.server.replacementStatus = "pending_approver";
    return route.fulfill({ json: { ...offer("pending_approver"), id: replacementId } });
  });
  await page.route(`**/jobs/${ids.job}`, (route) =>
    route.fulfill({
      json: { id: ids.job, location: {}, openings: [{ id: offer("draft").job_opening_id, status: "open" }] },
    }),
  );

  await page.getByTestId("offer-withdraw").click();
  await page.getByTestId("offer-confirm-submit").click();
  await page.getByTestId("offer-create").click();
  await expect(page.getByTestId("offer-summary")).toHaveAttribute("data-offer", replacementId);
  await page.getByTestId("offer-submit").click();

  await expect(page.getByTestId("offer-approve")).toBeEnabled();
  await expect(page.getByTestId("offer-approve-revised")).toHaveCount(0);
  await page.getByTestId("offer-section").screenshot({ path: testInfo.outputPath("own-new-offer.png") });
});

test("an offer withdrawn and then replaced keeps a typed rejection and cannot send it", async ({ page }) => {
  const drawer = await openDrawer(page, "pending_approver");
  const comment = page.getByTestId("offer-reject-comment");
  await page.getByTestId("offer-reject").click();
  await comment.fill("The salary is too low");

  drawer.server.status = "withdrawn";
  await drawer.poll("current");
  await expect(page.getByTestId("offer-status")).toHaveAttribute("data-status", "withdrawn");
  // The new offer arrives in a later read.
  drawer.server.replacement = true;
  await drawer.poll("current");

  await expect(page.getByTestId("offer-replaced")).toBeVisible();
  await expect(comment).toHaveValue("The salary is too low");
  await expect(page.getByTestId("offer-confirm-submit")).toBeDisabled();
  await page.getByTestId("offer-confirm-cancel").click();
  await expect(page.getByTestId("offer-summary")).toHaveAttribute("data-offer", replacementId);
});

test("a replaced offer with nothing open gives way at once", async ({ page }) => {
  const drawer = await openDrawer(page, "sent_to_candidate");
  drawer.server.replacement = true;
  await drawer.poll("current");
  await expect(page.getByTestId("offer-summary")).toHaveAttribute("data-offer", replacementId);
});

test("the offer is not shown while the application cannot be read again", async ({ page }) => {
  const drawer = await openDrawer(page, "sent_to_candidate");
  // The candidate may have been erased since the last read, so the letter must not stay up.
  await drawer.failReload(() => drawer.poll("failing"));
  await expect(page.getByTestId("offer-summary")).toBeHidden();
  await drawer.poll("current");
  await expect(page.getByTestId("offer-summary")).toBeVisible();
});

for (const reload of ["erased", "gone"] as const) {
  test(`a reload that finds the candidate ${reload} closes the share link and drops the offer`, async ({ page }) => {
    const drawer = await openDrawer(page, "sent_to_candidate");
    await page.getByTestId("offer-share").click();
    await page.getByTestId("offer-confirm-submit").click();
    await expect(page.getByTestId("offer-share-url")).toHaveValue(link);
    drawer.server.offerReads = [];
    await drawer.poll(reload);
    await expect(page.getByTestId("offer-share-dialog")).toHaveCount(0);
    await expect(page.getByTestId("offer-summary")).toHaveCount(0);
    if (reload === "erased") {
      // The section mounts again and reads the offers; its error says that this read has ended.
      await expect
        .poll(async () => {
          await page.clock.fastForward(1_000);
          return page.getByTestId("offer-load-error").isVisible();
        })
        .toBe(true);
    }
    expect(drawer.server.offerReads).not.toContain(false);
  });

  test(`a reload that finds the candidate ${reload} closes the editor and drops the offer`, async ({ page }) => {
    const drawer = await openDrawer(page, "draft");
    await page.getByTestId("offer-edit").click();
    await page.getByTestId("field-offer-additional_terms").fill("Unsaved terms");
    await drawer.poll(reload);
    await expect(page.getByTestId("offer-editor")).toHaveCount(0);
    await expect(page.getByTestId("offer-summary")).toHaveCount(0);
  });
}

async function shareAssessment(page: Page) {
  await page.getByTestId("share-open").click();
  await page.getByTestId("assessment-confirm").click();
  await expect(page.getByTestId("assessment-url")).toHaveText(assessmentLink);
}

test("a reload of the application keeps the assessment share link", async ({ page }) => {
  const drawer = await openDrawer(page, "sent_to_candidate");
  await shareAssessment(page);
  await drawer.surviveReload(() => expect(page.getByTestId("assessment-url")).toHaveText(assessmentLink));
});

test("a reload that finds the candidate erased drops the assessment link and results", async ({ page }) => {
  const drawer = await openDrawer(page, "sent_to_candidate");
  await expect(page.getByTestId("result-result")).toHaveCount(1);
  await shareAssessment(page);
  await drawer.poll("erased");
  await expect(page.getByTestId("assessment-url")).toHaveCount(0);
  await expect(page.getByTestId("result-result")).toHaveCount(0);
});

/** Moves the clock over the retries of a failing template read. */
async function failedTemplateReads(page: Page, reads: () => number, from: number) {
  await expect
    .poll(async () => {
      await page.clock.fastForward(1_000);
      return reads() - from;
    })
    .toBeGreaterThanOrEqual(failedReadAttempts);
}

test("a failed template refresh keeps the assessment share link", async ({ page }) => {
  const drawer = await openDrawer(page, "sent_to_candidate");
  await shareAssessment(page);
  await expect.poll(() => drawer.assessments.templateReads).toBeGreaterThan(0);
  const before = drawer.assessments.templateReads;
  drawer.assessments.failTemplates = true;
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await failedTemplateReads(page, () => drawer.assessments.templateReads, before);
  await expect(page.getByTestId("assessment-url")).toHaveText(assessmentLink);
});

test("without the templates, staff still share and cancel but cannot send", async ({ page }) => {
  const drawer = await openDrawer(page, "sent_to_candidate", true);
  await failedTemplateReads(page, () => drawer.assessments.templateReads, 0);
  await expect(page.getByTestId("assessment-templates-error")).toBeVisible();
  await expect(page.getByTestId("assessment-send")).toBeDisabled();
  await shareAssessment(page);
  await page.getByTestId("assessment-close").click();
  await page.getByTestId("cancel-open").click();
  await page.getByTestId("assessment-confirm").click();
  await expect.poll(() => drawer.assessments.cancelled).toBe(1);
  drawer.assessments.failTemplates = false;
  await page.getByTestId("assessment-templates-error-retry").click();
  await expect(page.getByTestId("assessment-send")).toBeEnabled();
});
