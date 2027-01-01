/**
 * Job drafts through the generated client (job requisitions spec §7.1, §9 S5). Jobs belong to one
 * business unit and live under its path; React Query keeps them per unit, and every write refreshes
 * the unit's list and the job.
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { type ApiClient, type ApiError, apiClient, isWriteOutcomeUnknown } from "../api-client";
import type { components } from "../api-types.gen";
import { backgroundHeaders, liveReads } from "../background-reads";
import { VALIDATION_FAILED_TYPE } from "../business-units";
import { bindToIdentity } from "../session";

export type Job = components["schemas"]["JobBody"];
export type JobStatus = components["schemas"]["JobStatusName"];
export type JobLanguage = components["schemas"]["JobLanguageName"];
export type WorkplaceType = components["schemas"]["WorkplaceTypeName"];
export type SalaryPeriod = components["schemas"]["SalaryPeriodName"];
export type DisqualifyingAnswer = components["schemas"]["DisqualifyingAnswerName"];
export type JobProfile = components["schemas"]["CountryJobProfile"];
export type UpdateJob = components["schemas"]["UpdateJob"];
export type OpeningRequest = components["schemas"]["OpeningRequest"];

export const JOB_STATUSES: readonly JobStatus[] = ["draft", "pending_approval", "open", "closed", "filled"];
export const JOB_LANGUAGES: readonly JobLanguage[] = ["en-US", "pt-BR"];
export const WORKPLACE_TYPES: readonly WorkplaceType[] = ["onsite", "hybrid", "remote"];
export const SALARY_PERIODS: readonly SalaryPeriod[] = ["year", "month", "week", "day", "hour"];
export const DISQUALIFYING_ANSWERS: readonly DisqualifyingAnswer[] = ["yes", "no"];

/** The problem type of an edit to a job that is no longer a `draft` (spec §4). */
export const JOB_STATE_CONFLICT_TYPE = "urn:talvoro:problem:job-state-conflict";

export const JOBS_QUERY_KEY = ["jobs"] as const;

/** One page of the list: the API's maximum, newest first (spec §7.1). */
export const JOBS_PAGE_SIZE = 100;

/**
 * `GET /v1/business-units/{bu}/jobs`, optionally only one status: every page, following
 * `next_cursor` until the last, so a unit with more jobs than one page lists them all, newest first.
 */
export function jobsQueryOptions(businessUnitId: string, status: JobStatus | undefined, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...JOBS_QUERY_KEY, businessUnitId, "list", status ?? "all"],
    ...liveReads,
    queryFn: async (context) => {
      const items: Job[] = [];
      let cursor: string | undefined;
      do {
        const page = await client.GET("/v1/business-units/{business_unit_id}/jobs", {
          params: {
            path: { business_unit_id: businessUnitId },
            query: { ...(status ? { status } : {}), limit: JOBS_PAGE_SIZE, ...(cursor ? { cursor } : {}) },
          },
          signal: context.signal,
          ...backgroundHeaders(context),
        });
        items.push(...page.items);
        cursor = page.next_cursor ?? undefined;
      } while (cursor);
      return { items };
    },
  });
}

/** `GET /v1/business-units/{bu}/jobs/{job_id}`. */
export function jobQueryOptions(businessUnitId: string, jobId: string, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: [...JOBS_QUERY_KEY, businessUnitId, "job", jobId],
    queryFn: ({ signal }) =>
      client.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}", {
        params: { path: { business_unit_id: businessUnitId, job_id: jobId } },
        signal,
      }),
  });
}

/** `GET /v1/countries/{country_code}/job-profile`: public reference data of a release. */
export function jobProfileQueryOptions(countryCode: string, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: ["job-profile", countryCode],
    queryFn: ({ signal }) =>
      client.GET("/v1/countries/{country_code}/job-profile", {
        params: { path: { country_code: countryCode } },
        signal,
      }),
    staleTime: Number.POSITIVE_INFINITY,
  });
}

/** After a write: the unit's lists, and the job's cached answer replaced by the new one. */
export async function refreshJob(
  queryClient: QueryClient,
  businessUnitId: string,
  job: Job,
  sameIdentity: ReturnType<typeof bindToIdentity>,
): Promise<void> {
  const { queryKey } = jobQueryOptions(businessUnitId, job.id);
  // A read still running, as after a lost answer, is older than this job and must not replace it.
  await sameIdentity(() => queryClient.cancelQueries({ queryKey }));
  sameIdentity(() => queryClient.setQueryData(queryKey, job));
  await sameIdentity(() => queryClient.invalidateQueries({ queryKey: [...JOBS_QUERY_KEY, businessUnitId, "list"] }));
}

/** `POST /v1/business-units/{bu}/jobs`: a draft with a title; everything else takes its defaults. */
export async function createJob(
  queryClient: QueryClient,
  businessUnitId: string,
  title: string,
  client: ApiClient = apiClient,
): Promise<Job> {
  const sameIdentity = bindToIdentity();
  const job = await client.POST("/v1/business-units/{business_unit_id}/jobs", {
    params: { path: { business_unit_id: businessUnitId } },
    body: { title },
  });
  await refreshJob(queryClient, businessUnitId, job, sameIdentity);
  return job;
}

/**
 * Saves a draft: its changed content with `PATCH`, then its openings with `PUT …/openings` when
 * they changed. A save with neither must not be asked for. A failure of either rejects with the API's error, tagged with the step that failed, so
 * the editor maps the field errors of each to the right fields.
 */
export async function saveJob(
  queryClient: QueryClient,
  businessUnitId: string,
  jobId: string,
  content: UpdateJob,
  openings: OpeningRequest[] | null,
  client: ApiClient = apiClient,
): Promise<Job> {
  const sameIdentity = bindToIdentity();
  const path = { business_unit_id: businessUnitId, job_id: jobId };
  let job: Job | undefined;
  if (Object.keys(content).length > 0) {
    try {
      job = await client.PATCH("/v1/business-units/{business_unit_id}/jobs/{job_id}", {
        params: { path },
        body: content,
      });
    } catch (error) {
      // An unanswered save may still have been stored: a reopened editor must not start from the cache.
      if (isWriteOutcomeUnknown(error)) {
        sameIdentity(() => invalidateJob(queryClient, businessUnitId, jobId));
      }
      throw new JobSaveError("content", error);
    }
  }
  if (openings) {
    try {
      job = await client.PUT("/v1/business-units/{business_unit_id}/jobs/{job_id}/openings", {
        params: { path },
        body: openings,
      });
    } catch (error) {
      // The content was saved: the editor shows it, with the openings' errors.
      sameIdentity(() => invalidateJob(queryClient, businessUnitId, jobId));
      throw new JobSaveError("openings", error);
    }
  }
  if (!job) throw new Error("A save needs changed content or openings");
  await refreshJob(queryClient, businessUnitId, job, sameIdentity);
  return job;
}

/**
 * `PUT …/jobs/{job_id}/valid-through`: the one content member an `open` job still changes; `null`
 * clears it. An unanswered change marks the job to be read again.
 */
export async function setJobValidThrough(
  queryClient: QueryClient,
  businessUnitId: string,
  jobId: string,
  validThrough: string | null,
  client: ApiClient = apiClient,
): Promise<Job> {
  const sameIdentity = bindToIdentity();
  let job: Job;
  try {
    job = await client.PUT("/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through", {
      params: { path: { business_unit_id: businessUnitId, job_id: jobId } },
      body: { valid_through: validThrough },
    });
  } catch (error) {
    if (isWriteOutcomeUnknown(error) || (error as ApiError).type === JOB_STATE_CONFLICT_TYPE) {
      sameIdentity(() => invalidateJob(queryClient, businessUnitId, jobId));
    }
    throw error;
  }
  await refreshJob(queryClient, businessUnitId, job, sameIdentity);
  return job;
}

/**
 * Marks the job and the unit's lists to be read again. Not awaited: the save's error shows at once,
 * and the job page shows a marked job only after a new read of it.
 */
export function invalidateJob(queryClient: QueryClient, businessUnitId: string, jobId: string): void {
  void Promise.all([
    queryClient.invalidateQueries({ queryKey: jobQueryOptions(businessUnitId, jobId).queryKey }),
    queryClient.invalidateQueries({ queryKey: [...JOBS_QUERY_KEY, businessUnitId, "list"] }),
  ]).catch(() => undefined);
}

/** Which request of a save failed, and its error. */
export class JobSaveError extends Error {
  override readonly name = "JobSaveError";

  constructor(
    readonly step: "content" | "openings",
    override readonly cause: unknown,
  ) {
    super(`Saving the job's ${step} failed`, { cause });
  }
}

/** One server validation error, at the path of an editor field (`criteria.2.weight`). */
export type JobFieldError = { path: string; code: string | undefined };

/** Request members whose pointer is the editor field of the same name. */
const DIRECT_FIELDS = new Set([
  "title",
  "department",
  "language",
  "contract_type",
  "workplace_type",
  "location_country_code",
  "location_subdivision_code",
  "location_city",
  "location_postal_code",
  "currency",
  "salary_period",
  "description",
  "valid_through",
]);

/** JSON Pointer prefixes of lists, with the editor's list name and its item fields. */
const LISTS: readonly { pointer: string; list: string; fields: Readonly<Record<string, string>> }[] = [
  {
    pointer: "/requirements_json/criteria",
    list: "criteria",
    fields: { name: "name", description: "description", weight: "weight" },
  },
  { pointer: "/knockout_questions", list: "knockout_questions", fields: { question: "question" } },
  {
    pointer: "/scorecard_template/attributes",
    list: "attributes",
    fields: { name: "name", description: "description", criterion_id: "criterion_key" },
  },
  { pointer: "/openings", list: "openings", fields: { target_start_date: "target_start_date" } },
];

/**
 * The editor field a request's JSON Pointer names, or `null` for one no field shows (the whole
 * body, `autopilot_mode`, an item's `id`). A list's own pointer is its `root` (the weights' sum).
 */
export function jobFieldPath(pointer: string): string | null {
  const member = pointer.slice(1);
  if (pointer.startsWith("/") && DIRECT_FIELDS.has(member)) {
    return member;
  }
  if (pointer === "/salary_min_cents") {
    return "salary_min";
  }
  if (pointer === "/salary_max_cents") {
    return "salary_max";
  }
  if (pointer === "/salary") {
    return "salary_min";
  }
  for (const { pointer: prefix, list, fields } of LISTS) {
    if (pointer === prefix) {
      return `${list}.root`;
    }
    const match = new RegExp(`^${prefix}/(\\d+)/([a-z_]+)$`).exec(pointer);
    const field = match?.[2] ? fields[match[2]] : undefined;
    if (match && field) {
      return `${list}.${match[1]}.${field}`;
    }
  }
  return null;
}

/**
 * The field errors of a `422 validation-failed` answer to a save. The openings' answer points into
 * the request body, which is the list itself (`/0/target_start_date`), so its pointers get the
 * list's prefix first.
 */
export function jobFieldErrors(error: ApiError, step: JobSaveError["step"] = "content"): JobFieldError[] {
  if (error.type !== VALIDATION_FAILED_TYPE) {
    return [];
  }
  return (error.errors ?? []).flatMap(({ pointer, code }) => {
    const path = jobFieldPath(step === "openings" ? `/openings${pointer}` : pointer);
    return path ? [{ path, code }] : [];
  });
}

export type JobProposal = components["schemas"]["ProposalBody"];
export type ArchitectAnswer = components["schemas"]["ArchitectBody"];
export type ComplianceFinding = components["schemas"]["FindingBody"];

/** The most characters a brief may have (spec §7.7). */
export const MAX_BRIEF_CHARS = 4000;

/** `409`: the organization has no usable LLM configuration (spec §7.7). */
export const AI_NOT_CONFIGURED_TYPE = "urn:talvoro:problem:ai-not-configured";
/** `429`: the gateway's rate limit; `Retry-After` says when to try again. */
export const RATE_LIMITED_TYPE = "urn:talvoro:problem:rate-limited";
/** `429`: the period's usage budget is spent; `Retry-After` says when it renews. */
export const BUDGET_EXHAUSTED_TYPE = "urn:talvoro:problem:budget-exhausted";

/**
 * `POST …/jobs/{job_id}/architect`: a proposal for the draft from the person's brief. Nothing is
 * stored on the job; the editor applies what the person picks and saves it with `PATCH`.
 */
export function draftWithAi(
  businessUnitId: string,
  jobId: string,
  brief: string,
  signal?: AbortSignal,
  client: ApiClient = apiClient,
): Promise<ArchitectAnswer> {
  return client.POST("/v1/business-units/{business_unit_id}/jobs/{job_id}/architect", {
    params: { path: { business_unit_id: businessUnitId, job_id: jobId } },
    body: { brief },
    ...(signal ? { signal } : {}),
  });
}
