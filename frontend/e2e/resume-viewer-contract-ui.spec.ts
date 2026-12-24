// ATS-006 S5: what the live journey cannot make, on fixtures: a document without a name with and
// without `can_download`, a photo resume, and a warning that states its limits.

import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { fastApplyIntake, fastApplyFixtureIds as ids } from "./support/fast-apply";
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
const parseId = "31000000-0000-4000-8000-000000000007";
const text = "Platform Engineer";
const image = "data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA=";

const summary: Schema["ResumeParseSummary"] = {
  id: parseId,
  document_id: ids.document,
  status: "succeeded",
  extractor: "vision_ocr",
  failure_code: null,
  warning_codes: ["hidden_text_unchecked"],
  created_at: at,
  completed_at: at,
};

const parse: Schema["ResumeParse"] = {
  ...summary,
  source_text: text,
  pages: [{ page: 1, start: 0, end: text.length }],
  authenticity: {
    warnings: [{ code: "hidden_text_unchecked", page: 1, start: null, end: null, excerpt: null, limits: ["photo"] }],
    hidden_text_removed: 0,
  },
  profile: null,
  received_on: "2026-01-01",
  masked_fields: [],
};

const photo = (canDownload: boolean): Schema["CandidateDocumentItem"] => ({
  id: ids.document,
  kind: "resume",
  content_kind: "jpeg",
  size_bytes: 1024,
  file_name: null,
  application_id: null,
  submission_id: ids.submission,
  can_download: canDownload,
  channel: "fast_apply",
  review_status: "accepted",
  sender_authentication: null,
  posted_by: null,
  created_at: at,
});

async function staff(page: Page, unit: string, canDownload: boolean) {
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
      business_units: { [unit]: ["applications.read", "candidates.read", "jobs.read"] },
    },
    user: { id: ids.candidate, org_role: "member", display_name: "Example Recruiter", email: "r@example.test" },
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await page.route("**/candidates/*/documents", (route) =>
    route.fulfill({ json: { items: [photo(canDownload)] } satisfies Schema["CandidateDocumentList"] }),
  );
  await page.route("**/candidates/*/documents/*/download", (route) =>
    route.fulfill({ json: { url: image, expires_at: at } satisfies Schema["CandidateDocumentDownload"] }),
  );
}

async function candidatePage(page: Page, canDownload: boolean) {
  await staff(page, ids.businessUnit, canDownload);
  const none: Schema["ConsentStateBody"] = { status: "none" };
  const candidate: Schema["CandidateBody"] = {
    id: ids.candidate,
    business_unit_id: ids.businessUnit,
    full_name: "Example Candidate",
    email: "candidate@example.test",
    locale: "en-US",
    consents: { ai_scoring: none, interview_recording: none, talent_pool: none },
    masked_fields: [],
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
    (route) => route.fulfill({ json: { latest_parse_id: parseId, items: [summary] } }),
  );
  await page.route(
    ({ pathname }) => pathname === `${base}/resume-parses/${parseId}`,
    (route) => route.fulfill({ json: parse }),
  );
}

async function localize(page: Page, locale: AppOptions["appLocale"]) {
  if (locale === "en-US") return;
  await chooseLocale(page, locale);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
}

for (const canDownload of [true, false]) {
  const outcome = canDownload ? "offers its download" : "offers no download";

  scenario(`a document without a name ${outcome} on the candidate page`, async ({ page, appLocale }, testInfo) => {
    await candidatePage(page, canDownload);
    await page.goto(`/candidates/${ids.candidate}`);
    const row = page.getByTestId(`candidate-document-${ids.document}`);
    await expect(row).toBeVisible();
    await localize(page, appLocale);
    await expect(row).toContainText(translate(appLocale, "jobs.fastApply.documents.resume"));
    await expect(row.getByTestId(`document-download-${ids.document}`)).toHaveCount(canDownload ? 1 : 0);

    await page.getByTestId("resume-view").click();
    const viewer = page.getByTestId("resume-viewer");
    await expect(viewer.getByTestId("resume-viewer-page-1")).toContainText(text);
    await expect(viewer.getByTestId("resume-viewer-limits-0")).toHaveText(
      translate(appLocale, "candidates.resume.warnings.limits.photo"),
    );
    await expect(viewer.getByTestId("resume-viewer-image")).toHaveCount(canDownload ? 1 : 0);
    await expect(viewer.getByTestId(`document-download-${ids.document}`)).toHaveCount(canDownload ? 1 : 0);
    if (canDownload) {
      const above = await viewer.getByTestId("resume-viewer-image").boundingBox();
      const source = await viewer.getByTestId("resume-viewer-page-1").boundingBox();
      expect(above?.y).toBeLessThan(source?.y ?? 0);
    }
    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await page.screenshot({ path: testInfo.outputPath(`resume-viewer-${width}.png`) });
    }
  });

  scenario(`a document without a name ${outcome} in the application drawer`, async ({ page, appLocale }, testInfo) => {
    await staff(page, pipeline.businessUnit, canDownload);
    const fetchPipeline = pipelineFixture(1);
    await installPipelineFixture(page, async (request) => {
      const response = await fetchPipeline(request);
      if (!new URL(request.url).pathname.endsWith(`/applications/${pipeline.application}`)) return response;
      const intake: Schema["ApplicationIntake"] = fastApplyIntake;
      return Response.json({ ...(await response.json()), intake });
    });
    await page.goto(`/jobs/${pipeline.job}/pipeline?application=${pipeline.application}`);
    const drawer = page.getByTestId("application-intake");
    await expect(drawer).toBeVisible();
    // The drawer covers the language menu, so the choice comes first and the page reloads.
    if (appLocale !== "en-US") {
      await page.goto(`/jobs/${pipeline.job}/pipeline`);
      await localize(page, appLocale);
      await page.goto(`/jobs/${pipeline.job}/pipeline?application=${pipeline.application}`);
      await expect(drawer).toBeVisible();
    }
    await expect(drawer).toContainText(translate(appLocale, "jobs.fastApply.documents.resume"));
    await expect(drawer.getByTestId(`document-download-${ids.document}`)).toHaveCount(canDownload ? 1 : 0);
    await page.screenshot({ path: testInfo.outputPath("intake-drawer.png") });
  });
}
