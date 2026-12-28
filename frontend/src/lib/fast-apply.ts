/**
 * The public Fast Apply calls (career site spec §7.6) and the rules the form checks before it
 * sends, mirroring the API's. The API stays the authority.
 */
import { mutationOptions, queryOptions } from "@tanstack/react-query";

import { assertOnline, isNotSent } from "@/lib/not-sent";

import {
  type ApiClient,
  type ApiError,
  apiClient,
  createApiClient,
  INVALID_RESPONSE_TYPE,
  isApiError,
  NETWORK_ERROR_TYPE,
} from "./api-client";
import type { components } from "./api-types.gen";
import { backgroundHeaders, liveReads } from "./background-reads";
import { pipelineKey } from "./pipeline/api";
import { PORTAL_SUBMISSIONS_QUERY_KEY, portalClient } from "./portal";

export type ApplicationForm = components["schemas"]["ApplicationForm"];
export type ApplicationInput = components["schemas"]["ApplicationInput"];
export type ApplicationReceipt = components["schemas"]["ApplicationReceipt"];
export type ApplicationConfirmation = components["schemas"]["ApplicationConfirmation"];
export type UnconfirmedSubmission = components["schemas"]["UnconfirmedSubmission"];
export type FormLocale = components["schemas"]["JobLanguageName"];
export type TalentPoolForm = components["schemas"]["TalentPoolForm"];
export type TalentPoolInput = components["schemas"]["TalentPoolInput"];

const PROBLEM = "urn:talvoro:problem:";

/** No cookie is read or set: applying and asking for a code are anonymous. */
const publicClient = createApiClient({
  baseUrl: import.meta.env.VITE_API_BASE_URL,
  fetch: (request) => fetch(request, { credentials: "omit", cache: "no-store" }),
});

export function applicationFormQueryOptions(
  organizationSlug: string,
  jobId: string,
  locale: FormLocale,
  client: ApiClient = publicClient,
) {
  return queryOptions({
    queryKey: ["fast-apply", "form", organizationSlug, jobId, locale],
    queryFn: ({ signal }) =>
      client.GET("/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form", {
        params: { path: { organization_slug: organizationSlug, job_id: jobId }, query: { locale } },
        signal,
      }),
    gcTime: 0,
    // A refetch behind the person's back would swap the questions they are answering.
    staleTime: Number.POSITIVE_INFINITY,
  });
}

export async function submitApplication(
  organizationSlug: string,
  jobId: string,
  application: ApplicationInput,
  resume: File,
  client: ApiClient = publicClient,
) {
  assertOnline();
  return client.POST("/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications", {
    params: { path: { organization_slug: organizationSlug, job_id: jobId } },
    // The generated type of a binary part is `string`; the serializer sends the file itself.
    body: { application, resume: "" },
    bodySerializer: () => applicationBody(application, resume),
  });
}

export function talentPoolFormQueryOptions(
  organizationSlug: string,
  careerSiteSlug: string,
  locale: FormLocale,
  client: ApiClient = publicClient,
) {
  return queryOptions({
    queryKey: ["fast-apply", "talent-pool-form", organizationSlug, careerSiteSlug, locale],
    queryFn: ({ signal }) =>
      client.GET("/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-form", {
        params: {
          path: { organization_slug: organizationSlug, career_site_slug: careerSiteSlug },
          query: { locale },
        },
        signal,
      }),
    gcTime: 0,
    // A refetch behind the person's back would swap the notices they are choosing on.
    staleTime: Number.POSITIVE_INFINITY,
  });
}

export async function submitToTalentPool(
  organizationSlug: string,
  careerSiteSlug: string,
  application: TalentPoolInput,
  resume: File,
  client: ApiClient = publicClient,
) {
  assertOnline();
  return client.POST(
    "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions",
    {
      params: { path: { organization_slug: organizationSlug, career_site_slug: careerSiteSlug } },
      // The generated type of a binary part is `string`; the serializer sends the file itself.
      body: { application, resume: "" },
      bodySerializer: () => applicationBody(application, resume),
    },
  );
}

/**
 * The unconfirmed submissions a confirmation session, or an email-link portal session, may confirm.
 * It uses the portal's client: a portal `401` never ends a staff session in the same browser.
 */
export function unconfirmedSubmissionsQueryOptions(sessionKey: string, client: ApiClient = portalClient) {
  return queryOptions({
    queryKey: [...PORTAL_SUBMISSIONS_QUERY_KEY, sessionKey],
    queryFn: ({ signal }) => client.GET("/v1/portal/application-submissions", { signal }),
    gcTime: 0,
    staleTime: 0,
    retry: (count, error) => !(isApiError(error) && error.status === 401) && count < 2,
  });
}

/** Opens the confirmation session of an emailed link. It confirms nothing. */
export async function redeemConfirmationLink(token: string, client: ApiClient = portalClient): Promise<void> {
  await client.POST("/v1/portal/application-confirmations", { body: { token } });
}

export function confirmSubmission(submissionId: string, client: ApiClient = portalClient) {
  return client.POST("/v1/portal/application-submissions/{submission_id}/confirmation", {
    params: { path: { submission_id: submissionId } },
  });
}

export function applicationBody(application: ApplicationInput | TalentPoolInput, resume: File): FormData {
  const body = new FormData();
  body.append("application", new Blob([JSON.stringify(application)], { type: "application/json" }));
  body.append("resume", resume, resume.name);
  return body;
}

export function requestApplicationCode(
  organizationSlug: string,
  confirmationToken: string,
  client: ApiClient = publicClient,
) {
  return client.POST("/v1/public/organizations/{organization_slug}/application-codes", {
    params: { path: { organization_slug: organizationSlug } },
    body: { confirmation_token: confirmationToken },
  });
}

export type ApplyFields = {
  fullName: string;
  email: string;
  usePhone: boolean;
  phone: string;
  phoneCountry: string;
  linkedinUrl: string;
  taxId: string;
  website: string;
  answers: Record<string, "yes" | "no">;
  consents: string[];
};

export const EMPTY_FIELDS: ApplyFields = {
  fullName: "",
  email: "",
  usePhone: false,
  phone: "",
  phoneCountry: "",
  linkedinUrl: "",
  taxId: "",
  website: "",
  answers: {},
  consents: [],
};

/** A translation key under `fastApply.errors`. */
export type ApplyErrorKey =
  | "invalid"
  | "nameRequired"
  | "nameTooLong"
  | "nameInvalid"
  | "emailRequired"
  | "email"
  | "contactRequired"
  | "phoneRequired"
  | "phone"
  | "linkedin"
  | "taxId"
  | "resumeRequired"
  | "resumeType"
  | "resumeSize"
  | "answer"
  | "consentRequired"
  | "formChanged"
  | "noticeChanged"
  | "rateLimited"
  | "closed"
  | "csrf"
  | "offline"
  | "unknownOutcome"
  | "unavailable";

/** One message per field. Knockout questions use their own ID. */
export type ApplyErrors = Record<string, ApplyErrorKey>;

const RESUME_EXTENSION = /\.(pdf|docx|jpe?g|png)$/i;
const RESUME_TYPES = new Set([
  "application/pdf",
  "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  "image/jpeg",
  "image/png",
]);

export function resumeError(file: File | null, maxBytes: number): ApplyErrorKey | undefined {
  if (!file || file.size === 0) return "resumeRequired";
  // A phone camera can hand over a file without a useful name, so the media type counts too.
  if (!RESUME_EXTENSION.test(file.name) && !RESUME_TYPES.has(file.type)) return "resumeType";
  if (file.size > maxBytes) return "resumeSize";
}

export function validateApplication(
  fields: ApplyFields,
  resume: File | null,
  form: Pick<ApplicationForm, "files" | "knockout_questions">,
): ApplyErrors {
  const errors: ApplyErrors = {};
  const name = fields.fullName.trim();
  if (!name) errors.full_name = "nameRequired";
  else if ([...name].length > 200) errors.full_name = "nameTooLong";
  if (fields.usePhone) {
    if (!fields.phone.trim()) errors.phone = "phoneRequired";
  } else {
    const email = fields.email.trim();
    if (!email) errors.email = "emailRequired";
    else if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) errors.email = "email";
  }
  if (fields.linkedinUrl.trim() && !/linkedin\.com\//i.test(fields.linkedinUrl)) errors.linkedin_url = "linkedin";
  const file = resumeError(resume, form.files.max_bytes);
  if (file) errors.resume = file;
  for (const question of form.knockout_questions) {
    if (!fields.answers[question.id]) errors[question.id] = "answer";
  }
  return errors;
}

export function applicationInput(
  fields: ApplyFields,
  form: ApplicationForm,
  locale: FormLocale,
  attribution: { ref?: string; utm_source?: string },
): ApplicationInput {
  const phone = fields.phone.trim();
  return {
    full_name: fields.fullName.trim(),
    email: fields.usePhone ? undefined : fields.email.trim(),
    phone: phone || undefined,
    phone_country_code: phone && fields.phoneCountry ? fields.phoneCountry : undefined,
    linkedin_url: fields.linkedinUrl.trim() || undefined,
    tax_id: (form.tax_id && fields.taxId.trim()) || undefined,
    locale,
    form_revision: form.form_revision,
    knockout_answers: form.knockout_questions.flatMap(({ id }) => {
      const answer = fields.answers[id];
      return answer ? [{ question_id: id, answer }] : [];
    }),
    consents: form.privacy.purposes
      .filter(({ purpose }) => fields.consents.includes(purpose))
      .map(({ purpose, notice }) => ({ purpose, notice_version: notice.version, notice_sha256: notice.sha256 })),
    privacy_notice: {
      version: form.privacy.privacy_notice.version,
      sha256: form.privacy.privacy_notice.sha256,
    },
    referral_code: attribution.ref,
    utm_source: attribution.utm_source,
    website: fields.website,
  };
}

/** The text a choice or an answer was given on: the last one the applicant was shown. */
export type ShownText = {
  formRevision: string;
  /** Per notice, the version, which is the same in every language. */
  versions: Record<string, string>;
  /** Per notice and language, the hash, which differs between languages. */
  hashes: Record<string, Partial<Record<FormLocale, string>>>;
};

/** Adds a freshly loaded form to what was shown, and says what changed since. */
export function readShownText(
  shown: ShownText | null,
  form: Pick<ApplicationForm, "privacy" | "form_revision">,
  locale: FormLocale,
) {
  const { privacy_notice: privacy, purposes } = form.privacy;
  const notices = [
    { key: "privacy", version: `${privacy.pack}:${privacy.version}`, sha256: privacy.sha256 },
    ...purposes.map(({ purpose, notice }) => ({ key: purpose, version: `${notice.version}`, sha256: notice.sha256 })),
  ];
  const next: ShownText = {
    formRevision: form.form_revision,
    versions: { ...shown?.versions },
    hashes: { ...shown?.hashes },
  };
  let noticeChanged = false;
  let unseen = false;
  for (const { key, version, sha256 } of notices) {
    const seenVersion = shown?.versions[key];
    const seenHash = shown?.hashes[key]?.[locale];
    const changed = (seenVersion ?? version) !== version || (seenHash ?? sha256) !== sha256;
    noticeChanged ||= changed;
    unseen ||= changed || seenHash === undefined;
    next.versions[key] = version;
    // Hashes of the replaced text say nothing about the new one in another language.
    next.hashes[key] = { ...(changed ? {} : next.hashes[key]), [locale]: sha256 };
  }
  const questionsChanged = shown !== null && shown.formRevision !== form.form_revision;
  return { shown: next, noticeChanged, questionsChanged, isNew: unseen || questionsChanged };
}

export type SubmitFailure = {
  message: ApplyErrorKey;
  fields: ApplyErrors;
  /** The form on screen is out of date and is read again. */
  reload?: "form-changed" | "notice-changed";
};

const FIELD_ERRORS: Record<string, ApplyErrorKey> = {
  full_name: "nameInvalid",
  email: "email",
  phone: "phone",
  phone_country_code: "phone",
  linkedin_url: "linkedin",
  tax_id: "taxId",
  resume: "resumeType",
};

export function submitFailure(error: unknown): SubmitFailure {
  const failure = (message: ApplyErrorKey, extra?: Partial<SubmitFailure>) => ({ message, fields: {}, ...extra });
  if (isNotSent(error)) return failure("offline");
  if (!isApiError(error)) return failure("unavailable");
  // No answer from the API: the application may have been stored.
  const unanswered = error.type === NETWORK_ERROR_TYPE || error.type === INVALID_RESPONSE_TYPE;
  if (unanswered || error.status === 408 || error.status === 502 || error.status === 504)
    return failure("unknownOutcome");
  const type = error.type.replace(PROBLEM, "");
  if (type === "form-changed") return failure("formChanged", { reload: "form-changed" });
  if (type === "notice-changed") return failure("noticeChanged", { reload: "notice-changed" });
  if (type === "unsupported-file") return failure("invalid", { fields: { resume: "resumeType" } });
  if (error.status === 413) return failure("invalid", { fields: { resume: "resumeSize" } });
  if (error.status === 422) return failure("invalid", { fields: fieldFailures(error) });
  if (error.status === 429) return failure("rateLimited");
  if (error.status === 404) return failure("closed");
  if (type === "csrf-rejected") return failure("csrf");
  return failure("unavailable");
}

/** Whether a submission got no answer, so the application may have been stored. */
export function isSubmitOutcomeUnknown(error: unknown): boolean {
  return submitFailure(error).message === "unknownOutcome";
}

function fieldFailures(error: ApiError): ApplyErrors {
  const fields: ApplyErrors = {};
  for (const { pointer, code } of error.errors ?? []) {
    if (code === "contact.required") {
      fields.email = "contactRequired";
      continue;
    }
    // A pointer names the field last, whether or not it is under `/application`.
    const name = pointer.split("/").findLast((part) => part in FIELD_ERRORS);
    const message = name && FIELD_ERRORS[name];
    if (name && message) fields[name === "phone_country_code" ? "phone" : name] = message;
  }
  return fields;
}

export type ApplicationIntake = components["schemas"]["ApplicationIntake"];
export type CandidateDocument = components["schemas"]["CandidateDocumentItem"];

export function candidateDocumentsQueryOptions(unit: string, candidate: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...pipelineKey(unit), "documents", candidate],
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents", {
        params: { path: { business_unit_id: unit, candidate_id: candidate } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

/** A signed URL of the file, valid for five minutes, so it is asked for only on a click. */
export function documentDownload(unit: string, candidate: string, document: string) {
  return apiClient.POST(
    "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download",
    {
      params: { path: { business_unit_id: unit, candidate_id: candidate, document_id: document } },
    },
  );
}

// `always`: a click made offline fails at once. A paused one would be sent on reconnect, write the
// audit entry and open the file when nobody asks for it any more.
export function documentDownloadMutation(unit: string, candidate: string, document: string) {
  return mutationOptions({
    networkMode: "always",
    mutationFn: () => documentDownload(unit, candidate, document),
  });
}

/** The dropped and expired submissions of a job. It names no person (spec §7.6). */
export function intakeDropsQueryOptions(unit: string, job: string) {
  return queryOptions({
    ...liveReads,
    queryKey: [...pipelineKey(unit), "intake-drops", job],
    queryFn: (context) =>
      apiClient.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/intake-drops", {
        params: { path: { business_unit_id: unit, job_id: job } },
        signal: context.signal,
        ...backgroundHeaders(context),
      }),
  });
}

export function confirmationEmailsQueryOptions(organization: string) {
  return queryOptions({
    queryKey: ["confirmation-emails", organization],
    queryFn: ({ signal }) => apiClient.GET("/v1/privacy/confirmation-emails", { signal }),
  });
}

export function updateConfirmationEmails(daily_ceiling: number) {
  return apiClient.PUT("/v1/privacy/confirmation-emails", { body: { daily_ceiling } });
}
