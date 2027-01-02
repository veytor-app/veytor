/**
 * A job's screening questions (async messaging screening spec §7.4), through the generated client.
 * The write replaces the whole set. Question and criterion IDs go back with it, so a saved question
 * keeps its identity.
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { hasUnitPermission } from "./access";
import { type ApiClient, apiClient, isApiError, isWriteOutcomeUnknown } from "./api-client";
import type { components } from "./api-types.gen";
import { JOB_STATE_CONFLICT_TYPE, type Job } from "./jobs/api";
import { isNotSent } from "./not-sent";

export type ScreeningQuestionSet = components["schemas"]["ScreeningQuestionSetBody"];
export type PutScreeningQuestions = components["schemas"]["PutScreeningQuestions"];
export type ScreeningFinding = ScreeningQuestionSet["compliance"]["findings"][number];

export const MAX_QUESTIONS = 10;
export const MAX_CRITERIA = 5;
export const MAX_QUESTION_CHARS = 500;
export const MAX_CRITERION_CHARS = 200;
export const MAX_FOLLOW_UP_CHARS = 300;

export type CriterionFormValues = { id?: string | undefined; text: string };
export type QuestionFormValues = {
  id?: string | undefined;
  text: string;
  /** `null` while the question has no follow-up of its own: the pack's default probe is sent. */
  follow_up: string | null;
  criteria: CriterionFormValues[];
};
export type ScreeningFormValues = { questions: QuestionFormValues[] };

export function emptyQuestion(): QuestionFormValues {
  return { text: "", follow_up: null, criteria: [{ text: "" }] };
}

export function screeningFormValues(set: ScreeningQuestionSet | null): ScreeningFormValues {
  return {
    questions: (set?.questions ?? []).map((question) => ({
      id: question.id,
      text: question.text,
      follow_up: question.follow_up ?? null,
      criteria: question.criteria.map(({ id, text }) => ({ id, text })),
    })),
  };
}

export function screeningBody(values: ScreeningFormValues): PutScreeningQuestions {
  return {
    questions: values.questions.map((question) => ({
      ...(question.id ? { id: question.id } : {}),
      text: question.text.trim(),
      follow_up: question.follow_up?.trim() || null,
      criteria: question.criteria.map((criterion) => ({
        ...(criterion.id ? { id: criterion.id } : {}),
        text: criterion.text.trim(),
      })),
    })),
  };
}

/** Whether the server holds the texts that were sent, whatever IDs it gave them. */
export function holdsTexts(set: ScreeningQuestionSet | null, sent: PutScreeningQuestions): boolean {
  const texts = (body: PutScreeningQuestions) =>
    JSON.stringify(
      body.questions.map((q) => [q.text, q.follow_up ?? null, q.criteria.map((criterion) => criterion.text)]),
    );
  return set !== null && texts(screeningBody(screeningFormValues(set))) === texts(sent);
}

/** The form path a pointer such as `/questions/0/criteria/1/text` names. */
export type ScreeningPath =
  | "questions"
  | `questions.${number}.text`
  | `questions.${number}.follow_up`
  | `questions.${number}.criteria`
  | `questions.${number}.criteria.${number}.text`;

export function screeningPath(pointer: string): ScreeningPath | undefined {
  const match = /^\/(questions(?:\/\d+\/(?:text|follow_up|criteria(?:\/\d+\/text)?))?)$/.exec(pointer);
  return match?.[1]?.replaceAll("/", ".") as ScreeningPath | undefined;
}

/** The key a finding stays with when questions move: the ID of the text it was raised on. */
export function findingKey(kind: "question" | "follow_up" | "criterion", id: string): string {
  return `${kind}:${id}`;
}

export type StoredFinding = { finding: ScreeningFinding; savedText: string };

/** The stored set's findings, by the text each points at. */
export function findingsByText(set: ScreeningQuestionSet | null): Map<string, StoredFinding[]> {
  const out = new Map<string, StoredFinding[]>();
  for (const finding of set?.compliance.findings ?? []) {
    const match = /^\/questions\/(\d+)\/(text|follow_up|criteria\/(\d+)\/text)$/.exec(finding.pointer);
    const question = set?.questions[Number(match?.[1])];
    if (!match || !question) continue;
    const criterion = match[3] === undefined ? undefined : question.criteria[Number(match[3])];
    const [key, savedText] =
      match[2] === "text"
        ? [findingKey("question", question.id), question.text]
        : match[2] === "follow_up"
          ? [findingKey("follow_up", question.id), question.follow_up ?? ""]
          : [findingKey("criterion", criterion?.id ?? ""), criterion?.text ?? ""];
    out.set(key, [...(out.get(key) ?? []), { finding, savedText }]);
  }
  return out;
}

export function screeningQueryKey(unitId: string, jobId: string) {
  return ["screening-questions", unitId, jobId] as const;
}

/** The job's questions, or `null` when it has none (the API answers `404`). */
export function screeningQuestionsQueryOptions(unitId: string, jobId: string, client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: screeningQueryKey(unitId, jobId),
    queryFn: async ({ signal }): Promise<ScreeningQuestionSet | null> => {
      try {
        return await client.GET("/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions", {
          params: { path: { business_unit_id: unitId, job_id: jobId } },
          signal,
        });
      } catch (error) {
        if (isApiError(error) && error.status === 404) return null;
        throw error;
      }
    },
  });
}

export async function saveScreeningQuestions(
  queryClient: QueryClient,
  unitId: string,
  jobId: string,
  body: PutScreeningQuestions,
  client: ApiClient = apiClient,
): Promise<ScreeningQuestionSet> {
  const saved = await client.PUT("/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions", {
    params: { path: { business_unit_id: unitId, job_id: jobId } },
    body,
  });
  await queryClient.cancelQueries({ queryKey: screeningQueryKey(unitId, jobId) });
  queryClient.setQueryData(screeningQueryKey(unitId, jobId), saved);
  return saved;
}

/** Who sees the editor: `jobs.manage` in the unit, while the job can still change (spec §7.4). */
export function canEditScreening(
  me: Parameters<typeof hasUnitPermission>[0],
  unitId: string,
  status: Job["status"],
): boolean {
  return status !== "closed" && status !== "filled" && hasUnitPermission(me, unitId, "jobs.manage");
}

/** The message for a refused or failed save, as a translation key. */
export function screeningFailureKey(error: unknown) {
  if (isNotSent(error)) return "errors.notSent" as const;
  if (isApiError(error)) {
    if (error.type === JOB_STATE_CONFLICT_TYPE) return "jobs.screening.errors.jobClosed" as const;
    if (error.status === 403) return "jobs.screening.errors.forbidden" as const;
    if (error.status === 404) return "jobs.screening.errors.notFound" as const;
    if (error.status === 422) return "jobs.screening.errors.invalid" as const;
  }
  if (isWriteOutcomeUnknown(error)) return "jobs.screening.errors.unconfirmed" as const;
  return "jobs.screening.errors.failed" as const;
}
