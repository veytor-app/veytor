/**
 * The job editor's form (job requisitions spec §5.1, §5.3, §9 S5 AC 2): its values, the checks the
 * browser can make without the Country Pack, and the conversion to and from the API. The API checks
 * everything again and answers with error codes the editor shows on their fields (AC 3). Messages
 * are translation keys.
 */
import type { ParseKeys } from "i18next";
import { z } from "zod";

import { changedMembers, type MemberGroup } from "@/lib/changed-members";
import {
  type DisqualifyingAnswer,
  type Job,
  type JobLanguage,
  type OpeningRequest,
  SALARY_PERIODS,
  type SalaryPeriod,
  type UpdateJob,
  type WorkplaceType,
} from "@/lib/jobs/api";
import { minorToInput, parseAmount, toApiMinorUnits } from "@/lib/jobs/money";
import { currencyExponent } from "@/lib/jobs/reference-data";
import { MAX_CRITERIA, parseWeight, WEIGHT_TOTAL, weightTotal } from "@/lib/jobs/weights";

export const MAX_OPENINGS = 100;
export const MAX_KNOCKOUT_QUESTIONS = 10;
export const MAX_ATTRIBUTES = 20;

export type OpeningValues = { id: string | null; target_start_date: string };
/** `key` is the criterion's ID: its saved one, or one the browser gave a new criterion. */
export type CriterionValues = { key: string; name: string; description: string; weight: string; must_have: boolean };
export type KnockoutValues = { id: string | null; question: string; disqualifying_answer: DisqualifyingAnswer };
/** `criterion_key` is the `key` of the criterion it rates, or `""` for none. */
export type AttributeValues = { id: string | null; name: string; description: string; criterion_key: string };

export type JobFormValues = {
  title: string;
  department: string;
  language: JobLanguage;
  contract_type: string;
  workplace_type: WorkplaceType;
  location_country_code: string;
  location_subdivision_code: string;
  location_city: string;
  location_postal_code: string;
  salary_min: string;
  salary_max: string;
  currency: string;
  salary_period: SalaryPeriod | "";
  description: string;
  /** The local day, `yyyy-mm-dd`, or `""`. */
  valid_through: string;
  openings: OpeningValues[];
  criteria: CriterionValues[];
  knockout_questions: KnockoutValues[];
  attributes: AttributeValues[];
};

const key = (name: string) => name as ParseKeys;
const V = "jobs.editor.validation";

/** Characters as the API counts them: Unicode code points, not UTF-16 units. */
export function characterCount(value: string): number {
  return [...value].length;
}

/** The text of a line field: trimmed, from `min` to `max` characters. */
function line(min: number, max: number, requiredKey: string, tooLongKey: string) {
  return z
    .string()
    .refine((value) => characterCount(value.trim()) >= min, { error: key(requiredKey) })
    .refine((value) => characterCount(value.trim()) <= max, { error: key(tooLongKey) });
}

/** Free text, counted as written. */
function text(max: number, tooLongKey: string) {
  return z.string().refine((value) => characterCount(value) <= max, { error: key(tooLongKey) });
}

export const jobFormSchema = z
  .object({
    department: z
      .string()
      .refine((value) => characterCount(value.trim()) <= 80, { error: key(`${V}.departmentTooLong`) }),
    title: line(1, 200, `${V}.titleRequired`, `${V}.titleTooLong`),
    language: z.enum(["en-US", "pt-BR"]),
    contract_type: z.string(),
    workplace_type: z.enum(["onsite", "hybrid", "remote"]),
    location_country_code: z.string().min(1, { error: key(`${V}.countryRequired`) }),
    location_subdivision_code: z.string(),
    location_city: z
      .string()
      .refine((value) => characterCount(value.trim()) <= 120, { error: key(`${V}.cityTooLong`) }),
    location_postal_code: z.string(),
    salary_min: z.string(),
    salary_max: z.string(),
    currency: z.string().min(1, { error: key(`${V}.currencyRequired`) }),
    salary_period: z.enum([...SALARY_PERIODS, ""]),
    description: text(20_000, `${V}.descriptionTooLong`),
    valid_through: z.string(),
    openings: z
      .array(z.object({ id: z.string().nullable(), target_start_date: z.string() }))
      .min(1, { error: key(`${V}.openingsRequired`) })
      .max(MAX_OPENINGS, { error: key(`${V}.openingsTooMany`) }),
    criteria: z
      .array(
        z.object({
          key: z.string(),
          name: line(1, 120, `${V}.criterionNameRequired`, `${V}.criterionNameTooLong`),
          description: text(500, `${V}.itemDescriptionTooLong`),
          weight: z.string().refine(
            (value) => {
              const weight = parseWeight(value);
              return weight !== null && weight >= 1 && weight <= WEIGHT_TOTAL;
            },
            key(`${V}.weightRange`),
          ),
          must_have: z.boolean(),
        }),
      )
      .max(MAX_CRITERIA, { error: key(`${V}.criteriaTooMany`) }),
    knockout_questions: z
      .array(
        z.object({
          id: z.string().nullable(),
          question: line(1, 300, `${V}.questionRequired`, `${V}.questionTooLong`),
          disqualifying_answer: z.enum(["yes", "no"]),
        }),
      )
      .max(MAX_KNOCKOUT_QUESTIONS, { error: key(`${V}.questionsTooMany`) }),
    attributes: z
      .array(
        z.object({
          id: z.string().nullable(),
          name: line(1, 120, `${V}.attributeNameRequired`, `${V}.attributeNameTooLong`),
          description: text(500, `${V}.itemDescriptionTooLong`),
          criterion_key: z.string(),
        }),
      )
      .max(MAX_ATTRIBUTES, { error: key(`${V}.attributesTooMany`) }),
  })
  .superRefine((values, context) => {
    // Spec §5.3: when a draft has criteria, their weights sum to exactly 100.
    const weights = values.criteria.map(({ weight }) => parseWeight(weight));
    if (values.criteria.length > 0 && weightTotal(weights) !== WEIGHT_TOTAL) {
      context.addIssue({ code: "custom", path: ["criteria", "root"], message: key(`${V}.weightsSum`) });
    }
    // Spec §5.1: both salary bounds or neither, each a valid amount of the currency, with a period.
    const exponent = currencyExponent(values.currency);
    const hasMin = values.salary_min.trim() !== "";
    const hasMax = values.salary_max.trim() !== "";
    if (hasMin !== hasMax) {
      context.addIssue({
        code: "custom",
        path: [hasMin ? "salary_max" : "salary_min"],
        message: key(`${V}.salaryBothBounds`),
      });
    }
    const bounds: [string, "salary_min" | "salary_max"][] = [
      [values.salary_min, "salary_min"],
      [values.salary_max, "salary_max"],
    ];
    const parsed = bounds.map(([value, path]) => {
      if (value.trim() === "" || exponent === undefined) {
        return null;
      }
      const amount = parseAmount(value, exponent);
      if (!amount.ok) {
        context.addIssue({
          code: "custom",
          path: [path],
          message: key(amount.error === "format" ? `${V}.amountFormat` : `${V}.amountDecimals`),
        });
        return null;
      }
      return amount.minorUnits;
    });
    const [min, max] = parsed;
    if (min != null && max != null && min > max) {
      context.addIssue({ code: "custom", path: ["salary_max"], message: key(`${V}.salaryMinAboveMax`) });
    }
    if ((hasMin || hasMax) && values.salary_period === "") {
      context.addIssue({ code: "custom", path: ["salary_period"], message: key(`${V}.salaryPeriodRequired`) });
    }
    if (!hasMin && !hasMax && values.salary_period !== "") {
      context.addIssue({ code: "custom", path: ["salary_min"], message: key(`${V}.salaryWithoutAmounts`) });
    }
  });

/**
 * The editor's starting values for a job. The job body states its currency only with a salary; a
 * job without one proposes `unitCurrency`, the currency the API gave it (the unit's).
 */
export function jobFormValues(job: Job, unitCurrency: string): JobFormValues {
  const exponent = job.salary ? currencyExponent(job.salary.currency) : undefined;
  const amount = (minor: number) => (exponent === undefined ? String(minor) : minorToInput(minor, exponent));
  return {
    title: job.title,
    department: job.department ?? "",
    language: job.language,
    contract_type: job.contract_type ?? "",
    workplace_type: job.workplace_type,
    location_country_code: job.location.country_code,
    location_subdivision_code: job.location.subdivision_code ?? "",
    location_city: job.location.city ?? "",
    location_postal_code: job.location.postal_code ?? "",
    salary_min: job.salary ? amount(job.salary.min_cents) : "",
    salary_max: job.salary ? amount(job.salary.max_cents) : "",
    currency: job.salary?.currency ?? unitCurrency,
    salary_period: job.salary?.period ?? "",
    description: job.description,
    valid_through: validThroughDay(job.valid_through),
    openings: job.openings
      .filter((opening) => opening.status !== "cancelled")
      .map((opening) => ({ id: opening.id, target_start_date: opening.target_start_date ?? "" })),
    criteria: job.requirements_json.criteria.map((criterion) => ({
      key: criterion.id,
      name: criterion.name,
      description: criterion.description,
      weight: String(criterion.weight),
      must_have: criterion.must_have,
    })),
    knockout_questions: job.knockout_questions.map((question) => ({
      id: question.id,
      question: question.question,
      disqualifying_answer: question.disqualifying_answer,
    })),
    attributes: job.scorecard_template.attributes.map((attribute) => ({
      id: attribute.id,
      name: attribute.name,
      description: attribute.description,
      criterion_key: attribute.criterion_id ?? "",
    })),
  };
}

/** The day of `valid_through` in the browser's time zone, as a date input holds it. */
export function validThroughDay(instant: string | null): string {
  if (!instant) return "";
  const at = new Date(instant);
  const pad = (value: number, length = 2) => String(value).padStart(length, "0");
  return `${pad(at.getFullYear(), 4)}-${pad(at.getMonth() + 1)}-${pad(at.getDate())}`;
}

/** The last second of that day in the browser's time zone: the posting counts for the whole day. */
export function validThroughInstant(day: string): string | null {
  const [year, month, date] = day.split("-").map(Number);
  if (!year || !month || !date) return null;
  const at = new Date();
  at.setFullYear(year, month - 1, date);
  at.setHours(23, 59, 59, 0);
  return at.toISOString();
}

const orNull = (value: string) => (value.trim() === "" ? null : value.trim());

/** Members the API validates together (job requisitions spec §5.1, §5.3). */
const JOB_GROUPS: readonly MemberGroup<UpdateJob>[] = [
  {
    when: ["currency", "salary_min_cents", "salary_max_cents", "salary_period"],
    send: ["currency", "salary_min_cents", "salary_max_cents", "salary_period"],
  },
  {
    when: ["location_country_code"],
    send: ["location_country_code", "location_subdivision_code", "contract_type"],
  },
  { when: ["requirements_json"], send: ["requirements_json", "scorecard_template"] },
];

/**
 * The `PATCH` body: what differs from `baseline`, the values the edit started from, plus the members
 * in `resend`. Never compared with a later read of the job, so a colleague's change stays.
 */
export function updateJobBody(
  values: JobFormValues,
  baseline: JobFormValues,
  resend?: ReadonlySet<keyof UpdateJob>,
): UpdateJob {
  const body = changedMembers(jobBody(baseline), jobBody(values), JOB_GROUPS, resend);
  // Without a salary `jobBody` names no currency, but the server may hold the one of a lost save:
  // the form's currency goes again, so the answer says which one the job has.
  if (resend?.has("currency")) body.currency = values.currency;
  return body;
}

/** Every content member the editor can send, for `values`. */
export function jobBody(values: JobFormValues): UpdateJob {
  const exponent = currencyExponent(values.currency) ?? 0;
  const amount = (value: string) => {
    const parsed = parseAmount(value, exponent);
    return parsed.ok ? toApiMinorUnits(parsed.minorUnits) : null;
  };
  const hasSalary = values.salary_min.trim() !== "" || values.salary_max.trim() !== "";
  return {
    title: values.title.trim(),
    department: orNull(values.department),
    language: values.language,
    contract_type: orNull(values.contract_type),
    workplace_type: values.workplace_type,
    location_country_code: values.location_country_code,
    location_subdivision_code: orNull(values.location_subdivision_code),
    location_city: orNull(values.location_city),
    location_postal_code: orNull(values.location_postal_code),
    // The currency belongs to the salary: without one the job keeps the currency it has.
    ...(hasSalary ? { currency: values.currency } : {}),
    salary_min_cents: hasSalary ? amount(values.salary_min) : null,
    salary_max_cents: hasSalary ? amount(values.salary_max) : null,
    salary_period: values.salary_period === "" ? null : values.salary_period,
    description: values.description,
    valid_through: validThroughInstant(values.valid_through),
    requirements_json: {
      criteria: values.criteria.map((criterion) => ({
        id: criterion.key,
        name: criterion.name.trim(),
        description: criterion.description,
        weight: parseWeight(criterion.weight) ?? 0,
        must_have: criterion.must_have,
      })),
    },
    knockout_questions: values.knockout_questions.map((question) => ({
      ...(question.id ? { id: question.id } : {}),
      question: question.question.trim(),
      disqualifying_answer: question.disqualifying_answer,
    })),
    scorecard_template: {
      attributes: values.attributes.map((attribute) => ({
        ...(attribute.id ? { id: attribute.id } : {}),
        name: attribute.name.trim(),
        description: attribute.description,
        // An attribute whose criterion was removed rates none.
        criterion_id: values.criteria.some((criterion) => criterion.key === attribute.criterion_key)
          ? attribute.criterion_key
          : null,
      })),
    },
  };
}

/**
 * The `PUT …/openings` body when the person changed the openings, else `null`. Filled openings are
 * not in the editor (only a draft is edited, and a draft has none), so the list is the whole set.
 * `resend` sends the list even when unchanged: an earlier save may have stored another one.
 */
export function openingsBody(values: JobFormValues, baseline: JobFormValues, resend = false): OpeningRequest[] | null {
  const same =
    baseline.openings.length === values.openings.length &&
    baseline.openings.every(
      (opening, index) =>
        opening.id === values.openings[index]?.id &&
        opening.target_start_date === values.openings[index]?.target_start_date,
    );
  if (same && !resend) {
    return null;
  }
  return values.openings.map((opening) => ({
    ...(opening.id ? { id: opening.id } : {}),
    target_start_date: orNull(opening.target_start_date),
  }));
}
