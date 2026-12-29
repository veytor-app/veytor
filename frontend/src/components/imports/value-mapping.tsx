import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { stageName } from "@/components/pipeline/labels";
import { USER_CONTENT } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { type MappingDraft, stageValuesByJob } from "@/lib/import-mapping";
import { columnValuesQueryOptions, type ImportBatch } from "@/lib/imports";
import { jobsQueryOptions } from "@/lib/jobs/api";
import { stagesQuery } from "@/lib/pipeline/api";

const UNSET = "unset";
const WITHOUT = "without";

type Props = {
  businessUnitId: string;
  batch: ImportBatch;
  draft: MappingDraft;
  onChange: (update: (current: MappingDraft) => MappingDraft) => void;
};

/** Each value of the job column to a job of the unit, and each stage value to a stage of that job. */
export function ValueMapping({ businessUnitId, batch, draft, onChange }: Props) {
  const { t } = useTranslation();
  const jobColumn = draft.fields.job ?? 0;
  const stageColumn = draft.fields.stage;
  const values = useQuery(columnValuesQueryOptions(businessUnitId, batch.id, batch.mapping_revision, jobColumn));
  const jobs = useQuery(jobsQueryOptions(businessUnitId, undefined));
  const stageValues = useQuery({
    ...columnValuesQueryOptions(businessUnitId, batch.id, batch.mapping_revision, stageColumn ?? 0, jobColumn),
    enabled: stageColumn !== undefined,
  });

  const failed = [values, jobs, stageValues].find((query) => query.isError);
  if (failed) {
    return (
      <QueryError
        error={failed.error}
        testId="import-values-error"
        message={t("imports.values.loadFailed")}
        retryLabel={t("imports.retry")}
        onRetry={() => void failed.refetch()}
      />
    );
  }
  if (!values.data || !jobs.data || (stageColumn !== undefined && !stageValues.data)) {
    return <QueryLoading testId="import-values-loading" label={t("imports.values.loading")} />;
  }

  // Open jobs first; a job that is not open may be chosen, and its rows are refused.
  const options = [...jobs.data.items].sort((a, b) => Number(b.status === "open") - Number(a.status === "open"));
  const byJob = stageValuesByJob(stageValues.data?.items ?? [], draft.jobs);
  const jobValues = values.data.items.filter(({ value }) => value !== "");
  if (jobValues.length === 0) {
    return (
      <p className="bg-card rounded-xl border p-4 text-sm" data-testid="import-values-empty">
        {t("imports.values.empty")}
      </p>
    );
  }
  return (
    <div className="flex flex-col gap-4">
      {values.data.truncated || stageValues.data?.truncated ? (
        <p className="text-muted-foreground text-sm" data-testid="import-values-truncated">
          {t("imports.values.truncated")}
        </p>
      ) : null}
      <div className="bg-card overflow-x-auto rounded-xl border">
        <Table data-testid="import-job-values">
          <TableHeader>
            <TableRow>
              <TableHead scope="col">{t("imports.values.jobValue")}</TableHead>
              <TableHead scope="col">{t("imports.values.rows")}</TableHead>
              <TableHead scope="col">{t("imports.values.job")}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {jobValues.map(({ value, rows }, index) => {
              const chosen = draft.jobs[value];
              return (
                <TableRow key={value} data-testid={`import-job-value-${index}`}>
                  <TableCell className="max-w-80 font-medium break-words whitespace-normal" {...USER_CONTENT}>
                    {value}
                  </TableCell>
                  <TableCell className="tabular-nums">{rows}</TableCell>
                  <TableCell>
                    <Select
                      value={chosen === null ? WITHOUT : (chosen ?? UNSET)}
                      onValueChange={(next) =>
                        onChange((current) => {
                          const { [value]: _, ...rest } = current.jobs;
                          return {
                            ...current,
                            jobs: next === UNSET ? rest : { ...rest, [value]: next === WITHOUT ? null : next },
                          };
                        })
                      }
                    >
                      <SelectTrigger
                        className="min-w-64"
                        aria-label={t("imports.values.jobOf", { value })}
                        data-testid={`import-job-select-${index}`}
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value={UNSET}>{t("imports.values.unset")}</SelectItem>
                        <SelectItem value={WITHOUT}>{t("imports.values.without")}</SelectItem>
                        {options.map((job) => (
                          <SelectItem key={job.id} value={job.id}>
                            <span {...USER_CONTENT}>{job.title}</span>
                            {job.status === "open" ? null : ` (${t("imports.values.notOpen")})`}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </div>
      {[...byJob].map(([jobId, stageRows]) => (
        <StageValues
          key={jobId}
          businessUnitId={businessUnitId}
          jobId={jobId}
          title={jobs.data.items.find((job) => job.id === jobId)?.title ?? ""}
          values={stageRows}
          chosen={draft.stages[jobId] ?? {}}
          onChoose={(value, stage) =>
            onChange((current) => {
              const { [value]: _, ...rest } = current.stages[jobId] ?? {};
              return {
                ...current,
                stages: { ...current.stages, [jobId]: stage ? { ...rest, [value]: stage } : rest },
              };
            })
          }
        />
      ))}
    </div>
  );
}

function StageValues({
  businessUnitId,
  jobId,
  title,
  values,
  chosen,
  onChoose,
}: {
  businessUnitId: string;
  jobId: string;
  title: string;
  values: readonly { value: string; rows: number }[];
  chosen: Record<string, string>;
  onChoose: (value: string, stage: string | undefined) => void;
}) {
  const { t } = useTranslation();
  const stages = useQuery(stagesQuery(businessUnitId, jobId));
  if (stages.isError) {
    return (
      <QueryError
        error={stages.error}
        testId="import-stages-error"
        message={t("imports.values.loadFailed")}
        retryLabel={t("imports.retry")}
        onRetry={() => void stages.refetch()}
      />
    );
  }
  if (!stages.data) return <QueryLoading testId="import-stages-loading" label={t("imports.values.loading")} />;
  // Hired and rejected are never offered: an import cannot put anyone there.
  const active = stages.data.items.filter((stage) => stage.category === "active" && !stage.archived_at);
  return (
    <section className="bg-card overflow-x-auto rounded-xl border" data-testid={`import-stages-${jobId}`}>
      <h2 className="font-display border-b px-4 py-3 font-semibold">
        {t("imports.values.stagesOf")} <span {...USER_CONTENT}>{title}</span>
      </h2>
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead scope="col">{t("imports.values.stageValue")}</TableHead>
            <TableHead scope="col">{t("imports.values.rows")}</TableHead>
            <TableHead scope="col">{t("imports.values.stage")}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {values.map(({ value, rows }, index) => (
            <TableRow key={value}>
              <TableCell className="max-w-80 font-medium break-words whitespace-normal" {...USER_CONTENT}>
                {value}
              </TableCell>
              <TableCell className="tabular-nums">{rows}</TableCell>
              <TableCell>
                <Select
                  value={chosen[value] ?? UNSET}
                  onValueChange={(next) => onChoose(value, next === UNSET ? undefined : next)}
                >
                  <SelectTrigger
                    className="min-w-64"
                    aria-label={t("imports.values.stageOf", { value })}
                    data-testid={`import-stage-select-${jobId}-${index}`}
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={UNSET}>{t("imports.values.unset")}</SelectItem>
                    {active.map((stage) => (
                      <SelectItem key={stage.id} value={stage.id}>
                        <span {...USER_CONTENT}>{stageName(t, stage)}</span>
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </section>
  );
}
