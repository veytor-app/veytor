// Synthetic Fast Apply HTTP responses for the public apply, confirmation, and staff page tests.

import type { Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];

/** The one code the fixture accepts. */
export const fastApplyFixtureCode = "123456";

function id(number: number): string {
  return `30000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
}

export const fastApplyFixtureIds = {
  businessUnit: id(1),
  job: id(2),
  candidate: id(3),
  application: id(4),
  submission: id(5),
  document: id(6),
  question: id(7),
  organizationSlug: "northstar",
};

const ids = fastApplyFixtureIds;
const jobPath = `/v1/public/organizations/${ids.organizationSlug}/jobs/${ids.job}`;
const codesPath = `/v1/public/organizations/${ids.organizationSlug}/application-codes`;
const parsesPath = `/v1/business-units/${ids.businessUnit}/candidates/${ids.candidate}/resume-parses`;
const documentsPath = `/v1/business-units/${ids.businessUnit}/candidates/${ids.candidate}/documents`;
const dropsPath = `/v1/business-units/${ids.businessUnit}/jobs/${ids.job}/intake-drops`;
const emailsPath = "/v1/privacy/confirmation-emails";
const submissionsPath = "/v1/portal/application-submissions";
const at = "2026-01-01T09:00:00Z";
const sha256 = "a".repeat(64);
const title = "Product Designer";

export const fastApplyForm: Schema["ApplicationForm"] = {
  job: { id: ids.job, title, language: "en-US" },
  form_revision: "fixture-revision",
  knockout_questions: [{ id: ids.question, question: "Can you work in this country?" }],
  tax_id: null,
  privacy: {
    controller: { display_name: "Northstar", privacy_contact_email: "privacy@example.test" },
    privacy_notice: { pack: "generic", version: 1, sha256, text: "Fixture privacy notice." },
    purposes: [
      { purpose: "ai_scoring", notice: { version: 1, sha256, text: "Fixture AI notice." } },
      { purpose: "talent_pool", notice: { version: 1, sha256, text: "Fixture talent pool notice." } },
    ],
  },
  files: { accepted: ["pdf", "docx", "jpeg", "png"], max_bytes: 10_485_760 },
};

/** The staff view of the fixture application's intake. */
export const fastApplyIntake: Schema["ApplicationIntake"] = {
  source: "career_site",
  source_detail: null,
  referral: null,
  knockout_flagged: false,
  submissions: [
    {
      id: ids.submission,
      kind: "initial",
      created_at: at,
      confirmed_at: at,
      confirmed_via: "email_link",
      document_id: ids.document,
      knockout: {
        flagged: false,
        answers: [
          {
            question_id: ids.question,
            question: "Can you work in this country?",
            answer: "yes",
            disqualifying: false,
          },
        ],
      },
      privacy_notice: { pack: "generic", version: 1, locale: "en-US", sha256 },
      submitted_contact: {
        full_name: "Example Candidate",
        email: "candidate@example.test",
        phone: null,
        linkedin_url: null,
        country_code: null,
      },
      identity_mismatch: [],
      duplicate_hints: [],
      form_revision: "fixture-revision",
    },
  ],
};

export type FastApplyFixtureOptions = {
  /** Which contact key the applicant used. A phone gets a confirmation token and a code. */
  contact?: "email" | "phone";
  /** Whether the organization has a code channel. Defaults to true for a phone applicant. */
  phoneForm?: boolean;
  /** Confirming a submission answers that its job closed, which deletes it. */
  jobClosed?: boolean;
  /** Confirming a submission answers that it is gone, as after 48 hours. */
  expired?: boolean;
  /** The waiting submission is a talent pool request: it has no job. */
  talentPoolEntry?: boolean;
  /** The `consent` outcome the phone code answers with. */
  codeConsent?: Schema["ApplicationConsentOutcome"];
  /** The first submission answers with this problem; later ones are accepted. */
  submitProblem?: { status: number; type: "form-changed" | "notice-changed" | "rate-limited" | "service-unavailable" };
};

function problem(status: number, type: string): Response {
  return Response.json(
    { type: `urn:talvoro:problem:${type}`, title: type, status },
    { status, headers: { "content-type": "application/problem+json" } },
  );
}

export function fastApplyFixture({
  contact = "email",
  phoneForm = contact === "phone",
  submitProblem,
  jobClosed = false,
  expired = false,
  codeConsent = "none_ticked",
  talentPoolEntry = false,
}: FastApplyFixtureOptions = {}) {
  let refusal = submitProblem;
  let confirmed: Schema["ApplicationConfirmation"] | undefined;
  let session = false;
  let ceiling = 1000;

  const usage = (): Schema["ConfirmationEmailUsage"] => ({
    day: "2026-01-01",
    daily_ceiling: ceiling,
    sent: 3,
    reached_at: null,
  });

  const unconfirmed = (): Schema["UnconfirmedSubmissions"] => ({
    items: confirmed
      ? []
      : [
          {
            id: ids.submission,
            reference: "0123ABCD",
            job: talentPoolEntry ? null : { id: ids.job, title },
            created_at: at,
            document: { file_name: "resume.pdf", content_kind: "pdf" },
            knockout_answers: [{ question: "Can you work in this country?", answer: "yes" }],
            pending_purposes: ["ai_scoring"],
          },
        ],
    linked_submission_id: confirmed ? null : ids.submission,
  });

  return async (request: Request): Promise<Response> => {
    const { pathname } = new URL(request.url);
    const route = `${request.method} ${pathname}`;
    switch (route) {
      // The form pages read the job for its language before they ask for the form.
      case `GET ${jobPath}`:
        return Response.json({ language: fastApplyForm.job.language });
      case `GET ${jobPath}/application-form`:
        return Response.json(fastApplyForm);
      case `POST ${jobPath}/applications`: {
        if (refusal) {
          const { status, type } = refusal;
          refusal = undefined;
          return problem(status, type);
        }
        return Response.json(
          {
            reference: "0123-ABCD",
            confirmation_token: contact === "phone" ? "fixture-confirmation-token" : null,
            challenge_token: contact === "phone" ? "fixture-challenge-token" : null,
          } satisfies Schema["ApplicationReceipt"],
          { status: 202 },
        );
      }
      case "GET /v1/portal/capabilities":
        return Response.json({
          phone_form: phoneForm,
          phone_sign_in: phoneForm,
        } satisfies Schema["PortalCapabilities"]);
      // The code of a submission answers with its confirmation and opens no portal session.
      case "POST /v1/portal/codes/verify": {
        const { code }: Schema["PortalCodeVerifyRequest"] = await request.json();
        if (code !== fastApplyFixtureCode) return problem(422, "code.invalid");
        confirmed ??= { confirmed_at: at, consent: codeConsent, granted: [] };
        return Response.json(confirmed);
      }
      case `POST ${codesPath}`:
        return Response.json(
          { challenge_token: "fixture-challenge-token" } satisfies Schema["ApplicationCodeChallenge"],
          { status: 202 },
        );
      case "POST /v1/portal/application-confirmations":
        session = true;
        return new Response(null, { status: 200 });
      case `GET ${submissionsPath}`:
        return session ? Response.json(unconfirmed()) : problem(401, "unauthenticated");
      case `POST ${submissionsPath}/${ids.submission}/confirmation`:
        if (!session) return problem(401, "unauthenticated");
        if (expired) {
          confirmed = { confirmed_at: at, consent: "none_ticked", granted: [] };
          return problem(404, "not-found");
        }
        if (jobClosed) {
          confirmed = { confirmed_at: at, consent: "none_ticked", granted: [] };
          return problem(409, "job-state-conflict");
        }
        confirmed ??= { confirmed_at: at, consent: "granted", granted: ["ai_scoring"] };
        return Response.json(confirmed);
      case "DELETE /v1/portal/sessions/current":
        session = false;
        return new Response(null, { status: 204 });
      case `GET ${documentsPath}`:
        return Response.json({
          items: [
            {
              id: ids.document,
              kind: "resume",
              content_kind: "pdf",
              size_bytes: 1024,
              file_name: "resume.pdf",
              application_id: ids.application,
              submission_id: ids.submission,
              can_download: true,
              channel: "fast_apply",
              review_status: "accepted",
              sender_authentication: null,
              posted_by: null,
              requested_job: null,
              created_at: at,
            },
          ],
        } satisfies Schema["CandidateDocumentList"]);
      case `POST ${documentsPath}/${ids.document}/download`:
        return Response.json({
          url: "https://example.test/fixture-resume.pdf",
          expires_at: "2026-01-01T09:05:00Z",
        } satisfies Schema["CandidateDocumentDownload"]);
      case `GET ${parsesPath}`:
        return Response.json({ latest_parse_id: null, items: [] } satisfies Schema["ResumeParseList"]);
      case `GET ${dropsPath}`:
        return Response.json({
          items: [{ reason: "expired", dropped_count: 2, last_dropped_at: at }],
          confirmation_email_ceiling_reached_at: null,
        } satisfies Schema["JobIntakeDrops"]);
      case `GET ${emailsPath}`:
        return Response.json(usage());
      case `PUT ${emailsPath}`: {
        const { daily_ceiling }: Schema["UpdateConfirmationEmails"] = await request.json();
        if (!Number.isInteger(daily_ceiling) || daily_ceiling < 100 || daily_ceiling > 100_000) {
          return problem(422, "validation-failed");
        }
        ceiling = daily_ceiling;
        return Response.json(usage());
      }
      default:
        return problem(404, "not-found");
    }
  };
}

/** The fixture's staff reads, for a page whose unit, job, and candidate come from another fixture. */
export const fastApplyStaffPaths = { documents: documentsPath, drops: dropsPath };

/** Intercept the fixture's Fast Apply requests. */
export async function installFastApplyFixture(page: Page, options?: FastApplyFixtureOptions) {
  const fetchFastApply = fastApplyFixture(options);
  const paths = [
    jobPath,
    `${jobPath}/application-form`,
    `${jobPath}/applications`,
    codesPath,
    "/v1/portal/application-confirmations",
    "/v1/portal/capabilities",
    "/v1/portal/codes/verify",
    submissionsPath,
    `${submissionsPath}/${ids.submission}/confirmation`,
    "/v1/portal/sessions/current",
    documentsPath,
    parsesPath,
    `${documentsPath}/${ids.document}/download`,
    dropsPath,
    emailsPath,
  ];
  await page.route(
    ({ pathname }) => paths.includes(pathname),
    async (route) => {
      const request = route.request();
      const response = await fetchFastApply(
        new Request(request.url(), {
          method: request.method(),
          // The submit route ignores the multipart body, so no file bytes pass through here.
          body: request.method() === "GET" ? undefined : request.postData(),
        }),
      );
      await route.fulfill({
        status: response.status,
        headers: Object.fromEntries(response.headers),
        body: response.status === 204 ? "" : await response.text(),
      });
    },
  );
}
