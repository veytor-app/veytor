import { z } from "zod";

import type { components, paths } from "../../../openapi/assessment-contract.gen";

type Schema = components["schemas"];
export type RunnerState = Schema["RunnerState"];
export type Item = Schema["RunnerItem"];
export type Answer = Schema["Answer"];
type WithoutRevision<T> = T extends Answer ? Omit<T, "revision"> : never;
export type AnswerValue = WithoutRevision<Answer>;
export type Status = Schema["SubmitStatus"];

const id = z.string().min(1);
const timestamp = z.iso.datetime({ offset: true });
const revision = z.int().positive();
const answer = z.union([
  z.strictObject({ revision, option_id: id }),
  z.strictObject({ revision, option_ids: z.array(id).min(1).max(10) }),
  z.strictObject({ revision, text: z.string().refine((text) => [...text].length <= 5000) }),
  z.strictObject({ revision, most: id, least: id }).refine((pair) => pair.most !== pair.least),
]);
const notice = z.object({ version: z.int(), sha256: id, text: z.string() });
const item = z.union([
  z.object({
    id,
    type: z.enum(["free_text", "single_choice", "multiple_choice"]),
    prompt: z.string(),
    options: z.array(z.object({ id, label: z.string() })),
  }),
  z.object({ id, statements: z.array(id).length(4) }),
]);
function matches(question: Item, response: Answer) {
  if ("statements" in question) {
    return (
      "most" in response && question.statements.includes(response.most) && question.statements.includes(response.least)
    );
  }
  if (question.type === "free_text") return "text" in response;
  const ids = question.options.map((option) => option.id);
  if (question.type === "single_choice") return "option_id" in response && ids.includes(response.option_id);
  return (
    "option_ids" in response &&
    new Set(response.option_ids).size === response.option_ids.length &&
    response.option_ids.every((id) => ids.includes(id))
  );
}
const clock = { deadline_at: timestamp.nullable(), server_now: timestamp };
const status = z
  .object({ ...clock, status: z.enum(["started", "submitted", "timed_out"]) })
  .refine((s) => s.deadline_at !== null);
const state = z
  .object({
    ...clock,
    status: z.enum(["invited", "started", "submitted", "timed_out"]),
    organization_name: id,
    business_unit_name: z.string(),
    job_title: id,
    locale: id,
    notice,
    expires_at: timestamp,
    started_at: timestamp.nullable(),
    assessment: z.object({
      title: id,
      instructions: z.string(),
      kind: z.enum(["technical", "questionnaire", "disc"]),
      time_limit_minutes: z.int().nullable(),
      item_count: z.int(),
      instrument: z.string().nullable(),
    }),
    items: z.array(item).nullish(),
    answers: z.record(id, answer).nullish(),
  })
  .refine((s) => {
    if (s.status === "invited") return !s.started_at && !s.deadline_at && !s.items && !s.answers;
    if (
      !s.started_at ||
      !s.deadline_at ||
      Date.parse(s.started_at) > Date.parse(s.server_now) ||
      Date.parse(s.started_at) > Date.parse(s.deadline_at)
    )
      return false;
    if (s.status !== "started") return !s.items && !s.answers;
    if (!s.items?.length || s.items.length !== s.assessment.item_count || !s.answers) return false;
    const questions = new Map(s.items.map((item) => [item.id, item]));
    if (questions.size !== s.items.length) return false;
    for (const item of s.items) {
      if ("statements" in item !== (s.assessment.kind === "disc")) return false;
      const ids = "statements" in item ? item.statements : item.options.map((option) => option.id);
      if (new Set(ids).size !== ids.length) return false;
    }
    return Object.entries(s.answers).every(([id, response]) => {
      const question = questions.get(id);
      return question !== undefined && matches(question, response);
    });
  });
const saved = z.object({ revision, deadline_at: timestamp, server_now: timestamp, saved_at: timestamp });
const problem = z.object({
  type: z.string(),
  status: z.int(),
  title: z.string(),
  detail: z.string(),
  notice: notice.optional(),
});

export class Refusal extends Error {
  constructor(
    readonly status: number,
    readonly delay: number,
    readonly notice?: Schema["RunnerNotice"],
  ) {
    super();
  }
}
const current = "/v1/assessments/current" satisfies keyof paths;
const start = "/v1/assessments/current/start" satisfies keyof paths;
const submit = "/v1/assessments/current/submit" satisfies keyof paths;
const recovery = "/v1/assessments/current/submit-status" satisfies keyof paths;
const save = "/v1/assessments/current/answers/{item_id}" satisfies keyof paths;

export function assessmentApi(token: string) {
  async function request<T>(
    path: string,
    method: "GET" | "PUT" | "POST",
    schema: z.ZodType<T>,
    signal: AbortSignal,
    body?: string,
  ): Promise<T> {
    const response = await fetch(path, {
      method,
      body,
      signal,
      credentials: "omit",
      redirect: "error",
      cache: "no-store",
      referrerPolicy: "no-referrer",
      headers: { Authorization: `Assessment ${token}`, ...(body ? { "Content-Type": "application/json" } : {}) },
    });
    if (response.status === 401) throw new Refusal(401, 0);
    const retry = response.headers.get("Retry-After");
    const delay = retry && /^\d+$/.test(retry) ? Number(retry) * 1000 : 0;
    if (response.status === 429 || response.status === 503) throw new Refusal(response.status, delay);
    const data: unknown = await response.json();
    if (response.status === 200) return schema.parse(data);
    const error = problem.parse(data);
    throw new Refusal(response.status, delay, error.type.endsWith(":notice-changed") ? error.notice : undefined);
  }
  return {
    read: (signal: AbortSignal): Promise<RunnerState> => request(current, "GET", state, signal),
    start: (seen: Schema["RunnerNotice"], signal: AbortSignal): Promise<RunnerState> => {
      const body: Schema["StartAssessment"] = { notice_version: seen.version, notice_sha256: seen.sha256 };
      return request(start, "POST", state, signal, JSON.stringify(body));
    },
    save: (id: string, value: Answer, signal: AbortSignal): Promise<Schema["SavedAnswer"]> =>
      request(save.replace("{item_id}", encodeURIComponent(id)), "PUT", saved, signal, JSON.stringify(value)),
    submit: (body: string, signal: AbortSignal): Promise<RunnerState> => request(submit, "POST", state, signal, body),
    status: (signal: AbortSignal): Promise<Status> => request(recovery, "GET", status, signal),
  };
}
export function submitBody(answers: Schema["Answers"]) {
  return JSON.stringify({ answers } satisfies Schema["SubmitAssessment"]);
}
