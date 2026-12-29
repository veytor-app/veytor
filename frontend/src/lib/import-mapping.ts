/** The mapping a user builds before the dry run (migration importer spec §6.2). Pure. */
import type { ImportBatch, ImportColumnValue, ImportMapping, ImportTarget } from "./imports";

export const IMPORT_TARGETS = [
  "full_name",
  "first_name",
  "last_name",
  "email",
  "phone",
  "linkedin_url",
  "tax_id",
  "country_code",
  "locale",
  "last_activity_on",
  "job",
  "stage",
] as const satisfies readonly ImportTarget[];

export type ImportFields = ImportMapping["fields"];

/** `null` imports the candidate without an application; a value that is not listed stays unmapped. */
export type JobChoices = Record<string, string | null>;
/** Job ID to file value to stage ID. */
export type StageChoices = Record<string, Record<string, string>>;

export type MappingDraft = {
  fields: ImportFields;
  defaults: NonNullable<ImportMapping["defaults"]>;
  jobs: JobChoices;
  stages: StageChoices;
};

/** The stored mapping, or the suggestions while nothing is mapped yet. */
export function initialDraft(batch: ImportBatch): MappingDraft {
  const stored = batch.mapping;
  const fields = stored && Object.keys(stored.fields).length > 0 ? stored.fields : (batch.suggested_mapping ?? {});
  return {
    fields: { ...fields },
    defaults: { ...stored?.defaults },
    jobs: { ...stored?.values?.job },
    stages: { ...stored?.values?.stage },
  };
}

/** Whether the draft has choices that the batch's stored mapping, or its suggestions, do not. */
export function draftChanged(batch: ImportBatch, draft: MappingDraft) {
  const sorted = (_: string, value: unknown) =>
    value && typeof value === "object" && !Array.isArray(value)
      ? Object.fromEntries(Object.entries(value).sort(([a], [b]) => a.localeCompare(b)))
      : value;
  const sent = (mapped: MappingDraft) => JSON.stringify(toMapping(batch, mapped), sorted);
  return sent(draft) !== sent(initialDraft(batch));
}

export function targetOfColumn(fields: ImportFields, column: number): ImportTarget | undefined {
  return IMPORT_TARGETS.find((target) => fields[target] === column);
}

/** Each target once and each column once: a target chosen for another column moves here. */
export function assignTarget(fields: ImportFields, column: number, target: ImportTarget | undefined): ImportFields {
  const next: ImportFields = {};
  for (const known of IMPORT_TARGETS) {
    const at = fields[known];
    if (at !== undefined && at !== column && known !== target) next[known] = at;
  }
  if (target) next[target] = column;
  return next;
}

/** The mapping rules the page can check by itself; the server checks them all again. */
export function mappingProblems(fields: ImportFields) {
  const problems: (
    | "mapping.identity_key_required"
    | "mapping.name_required"
    | "mapping.name_conflict"
    | "mapping.stage_without_job"
  )[] = [];
  const mapped = (target: ImportTarget) => fields[target] !== undefined;
  if (!(["email", "phone", "tax_id", "linkedin_url"] as const).some(mapped)) {
    problems.push("mapping.identity_key_required");
  }
  const parts = mapped("first_name") || mapped("last_name");
  if (!mapped("full_name") && !parts) problems.push("mapping.name_required");
  if (mapped("full_name") && parts) problems.push("mapping.name_conflict");
  if (mapped("stage") && !mapped("job")) problems.push("mapping.stage_without_job");
  return problems;
}

/** The stored parser overrides are sent back: leaving one out would undo it and read the file again. */
function overrides(batch: ImportBatch): Pick<ImportMapping, "format" | "encoding" | "delimiter"> {
  const { format, encoding, delimiter } = batch.mapping ?? {};
  return {
    ...(format ? { format } : {}),
    ...(encoding ? { encoding } : {}),
    ...(delimiter ? { delimiter } : {}),
  };
}

/** Only choices of jobs that are still chosen and of columns that are still mapped are sent. */
export function toMapping(batch: ImportBatch, draft: MappingDraft): ImportMapping {
  const jobs = draft.fields.job === undefined ? {} : draft.jobs;
  const chosen = new Set(Object.values(jobs));
  const stages =
    draft.fields.stage === undefined
      ? {}
      : Object.fromEntries(Object.entries(draft.stages).filter(([job]) => chosen.has(job)));
  return {
    ...overrides(batch),
    fields: draft.fields,
    defaults: draft.defaults,
    values: { job: jobs, stage: stages },
  };
}

/** A parser override is sent alone: the columns it gives are mapped after the file is read again. */
export function parserMapping(
  batch: ImportBatch,
  change: Pick<ImportMapping, "format" | "encoding" | "delimiter">,
): ImportMapping {
  return { ...overrides(batch), ...change, fields: {} };
}

/**
 * The stage values to map for each chosen job, from the stage column's values grouped within the
 * job column's. File values mapped to the same job are counted together. An empty stage means the
 * job's first active stage, so it needs no choice.
 */
export function stageValuesByJob(values: readonly ImportColumnValue[], jobs: JobChoices) {
  const byJob = new Map<string, Map<string, number>>();
  for (const { value, within_value, rows } of values) {
    const job = within_value === undefined ? undefined : jobs[within_value];
    if (!job || value === "") continue;
    const counts = byJob.get(job) ?? new Map<string, number>();
    counts.set(value, (counts.get(value) ?? 0) + rows);
    byJob.set(job, counts);
  }
  return new Map(
    [...byJob].map(([job, counts]) => [
      job,
      [...counts].map(([value, rows]) => ({ value, rows })).sort((a, b) => b.rows - a.rows),
    ]),
  );
}
