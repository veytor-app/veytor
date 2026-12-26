// ATS-006 S6 part 2: what the live journey cannot make, on fixtures: viewers without a permission
// or without contact details, a refused accept, and a refused resume choice.

import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { fastApplyFixtureIds as ids } from "./support/fast-apply";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { installPipelineFixture, pipelineFixtureIds as pipeline, pipelineFixture } from "./support/pipeline";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});
scenario.use({ viewport: { width: 1440, height: 900 } });

const at = "2026-01-01T09:00:00Z";

const pending: Schema["CandidateDocumentItem"] = {
  id: ids.document,
  kind: "resume",
  content_kind: "pdf",
  size_bytes: 1024,
  file_name: null,
  application_id: null,
  submission_id: null,
  can_download: false,
  channel: "inbound_email",
  review_status: "pending_review",
  sender_authentication: { dmarc: "pass", authserv_id: "mx.example.test", header_from_domain: "example.com" },
  posted_by: { kind: "api_key", id: "31000000-0000-4000-8000-000000000099" },
  requested_job: { id: pipeline.job, title: "Platform Engineer" },
  created_at: at,
};

async function viewer(page: Page, unit: string, permissions: string[]) {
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
        [unit]: ["applications.read", "candidates.read", "jobs.read", ...permissions] as NonNullable<
          Schema["Me"]["permissions"]["business_units"][string]
        >,
      },
    },
    user: { id: ids.candidate, org_role: "member", display_name: "Example Recruiter", email: "r@example.test" },
  };
  // Registered first, so every fixture below wins. An unstubbed read must not end the fixture session.
  await page.route("**/v1/**", (route) => route.fulfill({ status: 404, json: {} }));
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
}

async function documents(page: Page, items: Schema["CandidateDocumentItem"][]) {
  await page.route("**/candidates/*/documents", (route) =>
    route.fulfill({ json: { items } satisfies Schema["CandidateDocumentList"] }),
  );
}

async function candidatePage(page: Page, permissions: string[], masked: string[] = []) {
  await viewer(page, ids.businessUnit, permissions);
  await documents(page, [pending]);
  const none: Schema["ConsentStateBody"] = { status: "none" };
  const candidate: Schema["CandidateBody"] = {
    id: ids.candidate,
    business_unit_id: ids.businessUnit,
    full_name: "Example Candidate",
    email: "candidate@example.test",
    locale: "en-US",
    consents: { ai_scoring: none, interview_recording: none, talent_pool: none },
    job_preferences: null,
    masked_fields: masked,
    phone_revision: 0,
    created_at: at,
    last_activity_at: at,
    retention_until: "2028-01-01T09:00:00Z",
    resume: null,
  };
  const base = `/v1/business-units/${ids.businessUnit}/candidates/${ids.candidate}`;
  await page.route(
    ({ pathname }) => pathname === base,
    (route) => route.fulfill({ json: candidate }),
  );
  await page.route(
    ({ pathname }) => pathname === `${base}/applications`,
    (route) => route.fulfill({ json: { items: [] } satisfies Schema["CandidateApplications"] }),
  );
  await page.route(
    ({ pathname }) => pathname === `${base}/resume-parses`,
    (route) => route.fulfill({ json: { latest_parse_id: null, items: [] } }),
  );
}

async function localize(page: Page, locale: AppOptions["appLocale"]) {
  if (locale === "en-US") return;
  await chooseLocale(page, locale);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
}

const review = `document-review-${ids.document}`;

async function widths(page: Page, name: string, output: (file: string) => string) {
  for (const width of [1440, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await page.getByTestId(name === "review" ? `${review}-reject` : "resume-section").scrollIntoViewIfNeeded();
    await page.screenshot({ path: output(`${name}-${width}.png`) });
  }
}

scenario("a viewer without candidates.manage sees no decision", async ({ page, appLocale }) => {
  await candidatePage(page, ["applications.manage"], ["postal_code"]);
  await page.goto(`/candidates/${ids.candidate}`);
  await localize(page, appLocale);
  await expect(page.getByTestId(`${review}-sender`)).toContainText("example.com · mx.example.test");
  await expect(page.getByTestId(`${review}-accept`)).toHaveCount(0);
  await expect(page.getByTestId(`${review}-reject`)).toHaveCount(0);
  await expect(page.getByTestId("candidate-postal-code")).toHaveCount(0);
  await expect(page.getByTestId(`candidate-document-${ids.document}`)).toContainText(
    translate(appLocale, "jobs.fastApply.documents.resume"),
  );
});

scenario("accepting for a job also needs applications.manage", async ({ page, appLocale }, testInfo) => {
  await candidatePage(page, ["candidates.manage"]);
  await page.goto(`/candidates/${ids.candidate}`);
  await localize(page, appLocale);
  await expect(page.getByTestId(`${review}-effect`)).toHaveText(
    translate(appLocale, "candidates.documentReview.needsApplications"),
  );
  await expect(page.getByTestId(`${review}-accept`)).toHaveCount(0);
  await expect(page.getByTestId(`${review}-reject`)).toBeVisible();
  await widths(page, "review", (file) => testInfo.outputPath(file));
});

for (const [type, key] of [
  ["job-state-conflict", "candidates.documentReview.jobClosed"],
  ["pipeline-not-ready", "candidates.documentReview.pipelineNotReady"],
] as const) {
  scenario(`an accept refused with ${type} keeps the document and says why`, async ({ page, appLocale }) => {
    await candidatePage(page, ["candidates.manage", "applications.manage"]);
    await page.route("**/documents/*/review", (route) =>
      route.fulfill({
        status: 409,
        contentType: "application/problem+json",
        json: { type: `urn:talvoro:problem:${type}`, title: "Conflict", status: 409 },
      }),
    );
    await page.goto(`/candidates/${ids.candidate}`);
    await localize(page, appLocale);
    await page.getByTestId(`${review}-accept`).click();
    await expect(page.getByTestId(`${review}-error`)).toHaveText(translate(appLocale, key));
    await expect(page.getByTestId(review)).toBeVisible();
  });
}

scenario("the reject dialog gives focus back to the Reject button", async ({ page, appLocale }) => {
  await candidatePage(page, ["candidates.manage"]);
  await page.route("**/documents/*/review", (route) =>
    route.fulfill({
      status: 409,
      contentType: "application/problem+json",
      json: { type: "urn:talvoro:problem:conflict", title: "Conflict", status: 409 },
    }),
  );
  await page.goto(`/candidates/${ids.candidate}`);
  await localize(page, appLocale);
  const reject = page.getByTestId(`${review}-reject`);
  await reject.press("Enter");
  await expect(page.getByTestId(`${review}-confirm`)).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(reject).toBeFocused();

  await reject.press("Enter");
  await page.getByTestId(`${review}-confirm-reject`).press("Enter");
  await expect(page.getByTestId(`${review}-error`)).toBeVisible();
  await expect(page.getByTestId(`${review}-confirm`)).toHaveCount(0);
  await expect(reject).toBeFocused();
});

scenario(
  "a decision somebody else made first is still said once the card is gone",
  async ({ page, appLocale }, testInfo) => {
    await candidatePage(page, ["candidates.manage", "applications.manage"]);
    let items: readonly Schema["CandidateDocumentItem"][] = [pending];
    await page.route("**/candidates/*/documents", (route) => route.fulfill({ json: { items } }));
    await page.route("**/documents/*/review", (route) => {
      items = [{ ...pending, review_status: "accepted" }];
      return route.fulfill({
        status: 409,
        contentType: "application/problem+json",
        json: { type: "urn:talvoro:problem:conflict", title: "Conflict", status: 409 },
      });
    });
    await page.goto(`/candidates/${ids.candidate}`);
    await localize(page, appLocale);
    await page.getByTestId(`${review}-accept`).click();
    await expect(page.getByTestId(review)).toHaveCount(0);
    await expect(page.getByTestId("candidate-documents-already-reviewed")).toHaveText(
      translate(appLocale, "candidates.documentReview.alreadyReviewed"),
    );
    await page.screenshot({ path: testInfo.outputPath("already-reviewed.png"), animations: "disabled" });
  },
);

scenario("a masked sender domain leaves no separator behind", async ({ page, appLocale }) => {
  await candidatePage(page, []);
  await documents(page, [
    { ...pending, sender_authentication: { dmarc: "pass", authserv_id: "mx.example.test", header_from_domain: null } },
  ]);
  await page.goto(`/candidates/${ids.candidate}`);
  await localize(page, appLocale);
  await expect(page.getByTestId(`${review}-sender`).locator("dd")).toHaveText(
    `${translate(appLocale, "candidates.documentReview.authenticated")} mx.example.test`,
  );
});

// A rejected document leaves the list; an accepted one stays.
for (const [decision, after] of [
  ["accept", [{ ...pending, review_status: "accepted" as const }]],
  ["reject", []],
] as const) {
  scenario(`after ${decision}, focus moves to the documents heading`, async ({ page, appLocale }) => {
    await candidatePage(page, ["candidates.manage", "applications.manage"]);
    let items: readonly Schema["CandidateDocumentItem"][] = [pending];
    await page.route("**/candidates/*/documents", (route) => route.fulfill({ json: { items } }));
    await page.route("**/documents/*/review", (route) => {
      items = after;
      return route.fulfill({ status: 204 });
    });
    await page.goto(`/candidates/${ids.candidate}`);
    await localize(page, appLocale);
    await page.getByTestId(`${review}-${decision}`).press("Enter");
    if (decision === "reject") await page.getByTestId(`${review}-confirm-reject`).press("Enter");
    await expect(page.getByTestId(review)).toHaveCount(0);
    await expect(page.getByTestId("candidate-documents-title")).toBeFocused();
  });
}

const other = "31000000-0000-4000-8000-000000000012";
const accepted: Schema["CandidateDocumentItem"] = { ...pending, review_status: "accepted", file_name: "first.pdf" };

async function drawer(page: Page, permissions: string[]) {
  await viewer(page, pipeline.businessUnit, permissions);
  await documents(page, [accepted, { ...accepted, id: other, file_name: "second.pdf" }, { ...pending, id: "p" }]);
  await installPipelineFixture(page, pipelineFixture(1));
}

async function openDrawer(page: Page, locale: AppOptions["appLocale"]) {
  // The drawer covers the language menu, so the choice comes first.
  await page.goto(`/jobs/${pipeline.job}/pipeline`);
  await localize(page, locale);
  await page.goto(`/jobs/${pipeline.job}/pipeline?application=${pipeline.application}`);
  await expect(page.getByTestId("resume-section")).toBeVisible();
}

scenario("a refused resume choice says why and reads the documents again", async ({ page, appLocale }, testInfo) => {
  await drawer(page, ["applications.manage"]);
  await page.route("**/resume-document", (route) =>
    route.fulfill({
      status: 422,
      contentType: "application/problem+json",
      json: { type: "urn:talvoro:problem:validation-failed", title: "Validation Failed", status: 422 },
    }),
  );
  await openDrawer(page, appLocale);
  await page.getByTestId("resume-choice").focus();
  await page.keyboard.press("Enter");
  // Only accepted resumes are offered.
  await expect(page.getByRole("option")).toHaveCount(2);
  const reread = page.waitForRequest((request) => request.url().endsWith("/documents"));
  await page.getByTestId(`resume-choice-${other}`).press("Enter");
  await reread;
  await expect(page.getByTestId("resume-choice-error")).toHaveText(
    translate(appLocale, "candidates.resume.selectIneligible"),
  );
  await widths(page, "drawer", (file) => testInfo.outputPath(file));
});

scenario("a resume choice is saved, and the drawer shows that resume", async ({ page, appLocale }) => {
  await drawer(page, ["applications.manage"]);
  const summary = (id: string, documentId: string): Schema["ResumeParseSummary"] => ({
    id,
    document_id: documentId,
    status: "succeeded",
    extractor: "pdf_text",
    failure_code: null,
    warning_codes: [],
    created_at: at,
    completed_at: at,
  });
  // The newest parse is of the first document, so the choice has to change what the drawer shows.
  const parses: Schema["ResumeParseSummary"][] = [
    { ...summary("parse-first", ids.document), status: "failed", failure_code: "provider_error" },
    summary("parse-second", other),
  ];
  await page.route("**/resume-parses", (route) => route.fulfill({ json: { latest_parse_id: null, items: parses } }));
  let chosen: string | null = null;
  await page.route(
    ({ pathname }) => pathname.endsWith(`/applications/${pipeline.application}`),
    async (route) => {
      const response = await pipelineFixture(1)(new Request(route.request().url()));
      await route.fulfill({ json: { ...(await response.json()), resume_document_id: chosen } });
    },
  );
  await page.route("**/resume-document", async (route) => {
    chosen = route.request().postDataJSON().document_id;
    await route.fulfill({ json: {} });
  });
  await openDrawer(page, appLocale);
  await expect(page.getByTestId("resume-others")).toHaveText(translate(appLocale, "candidates.resume.others"));
  await expect(page.getByTestId("resume-status")).toHaveAttribute("data-status", "failed");

  await page.getByTestId("resume-choice").press("Enter");
  const saved = page.waitForRequest((request) => request.url().endsWith("/resume-document"));
  await page.getByTestId(`resume-choice-${other}`).press("Enter");
  const request = await saved;
  expect(request.method()).toBe("PUT");
  expect(request.url()).toContain(`/applications/${pipeline.application}/resume-document`);
  expect(request.postDataJSON()).toEqual({ document_id: other });

  await expect(page.getByTestId("resume-status")).toHaveAttribute("data-status", "succeeded");
  await expect(page.getByTestId("resume-choice")).toContainText("second.pdf");
  await expect(page.getByTestId("resume-others")).toHaveCount(0);
});

scenario("without applications.manage there is no resume choice", async ({ page, appLocale }) => {
  await drawer(page, []);
  await openDrawer(page, appLocale);
  await expect(page.getByTestId("resume-empty")).toBeVisible();
  await expect(page.getByTestId("resume-choice")).toHaveCount(0);
});

scenario("an upload says that the chosen resume is still the one in use", async ({ page, appLocale }, testInfo) => {
  await drawer(page, ["applications.manage", "candidates.manage"]);
  await page.route("**/candidates/*/documents", (route) =>
    route.request().method() === "POST"
      ? route.fulfill({ status: 201, json: { ...accepted, id: "31000000-0000-4000-8000-000000000013" } })
      : route.fallback(),
  );
  await page.route(
    ({ pathname }) => pathname.endsWith(`/applications/${pipeline.application}`),
    async (route) => {
      const response = await pipelineFixture(1)(new Request(route.request().url()));
      await route.fulfill({ json: { ...(await response.json()), resume_document_id: other } });
    },
  );
  await openDrawer(page, appLocale);
  await expect(page.getByTestId("resume-upload-kept-choice")).toHaveCount(0);
  await page
    .getByTestId("resume-file")
    .setInputFiles({ name: "later.pdf", mimeType: "application/pdf", buffer: Buffer.from("%PDF-1.7") });
  await expect(page.getByTestId("resume-upload-kept-choice")).toHaveText(
    translate(appLocale, "candidates.resume.upload.keptChoice"),
  );
  await page.screenshot({ path: testInfo.outputPath("kept-choice.png"), animations: "disabled" });
});
