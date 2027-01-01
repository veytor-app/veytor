import { useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Users } from "lucide-react";
import { useTranslation } from "react-i18next";

import { RecordNoticeDialog } from "@/components/candidates/candidate-notice";
import { EmptyState } from "@/components/shell/empty-state";
import { NotFoundContent } from "@/components/shell/not-found-page";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { hasUnitPermission, useMe } from "@/lib/access";
import type { MeBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import { jobQueryOptions } from "@/lib/jobs/api";

import { type Prospect, type Sequence, type Status, sequences, sequencesKey, sourcingKey, useProspects } from "./api";
import { Choice } from "./fields";
import { ImportDialog } from "./import-dialog";
import { ProspectTable } from "./prospect-table";
import { SequenceEditor } from "./sequence-editor";

export function SourcingPage({
  unit,
  jobId,
  status,
  onStatus,
}: {
  unit: MeBusinessUnit;
  jobId: string;
  status: Status | undefined;
  onStatus: (status: Status | undefined) => void;
}) {
  const { t } = useTranslation();
  const me = useMe();
  const client = useQueryClient();
  const manage = hasUnitPermission(me, unit.id, "outreach.manage");
  const canPreview = hasUnitPermission(me, unit.id, "candidates.pii.read");
  const canRecord = canPreview && hasUnitPermission(me, unit.id, "candidates.manage");
  const scope = { business_unit_id: unit.id, job_id: jobId };
  const job = useQuery(jobQueryOptions(unit.id, jobId));
  const list = useProspects(scope, status);
  const library = useQuery({ queryKey: sequencesKey(scope), queryFn: ({ signal }) => sequences(scope, signal) });
  const [importing, setImporting] = useState(false);
  const [editing, setEditing] = useState<Sequence | null>();
  // The route keys the page by unit and job. A list refresh must not discard the write outcome.
  const [recording, setRecording] = useState<Prospect["candidate"]>();
  const listDenied = isApiError(list.error) && [403, 404].includes(list.error.status);
  const error = job.error ?? (listDenied ? list.error : null) ?? (library.data ? null : library.error);
  if (isApiError(error) && error.status === 404) return <NotFoundContent />;
  if (error)
    return (
      <QueryError
        testId="sourcing-error"
        error={error}
        message={t("sourcing.loadFailed")}
        retryLabel={t("jobs.retry")}
        onRetry={() => {
          if (job.error) void job.refetch();
          if (list.error) void list.refetch();
          if (library.error) void library.refetch();
        }}
      />
    );
  if (!job.data || !library.data) return <QueryLoading testId="sourcing-loading" label={t("sourcing.loading")} />;
  const items = list.data?.pages.flatMap((page) => page.items);
  const listError = (testId: string) =>
    list.error && (
      <QueryError
        testId={testId}
        error={list.error}
        message={t("sourcing.loadFailed")}
        retryLabel={t("jobs.retry")}
        onRetry={() => void list.refetch()}
      />
    );
  const open = job.data.status === "open";
  const canImport = manage && open;
  return (
    <div data-testid="sourcing-page" className="grid min-w-0 gap-4">
      <PageHeader
        title={t("sourcing.title")}
        meta={
          <Link
            data-testid={`sourcing-job-${jobId}`}
            to="/jobs/$jobId"
            params={{ jobId }}
            className="text-primary wrap-anywhere underline"
          >
            {job.data.title}
          </Link>
        }
        actions={
          canImport && (
            <Button data-testid="sourcing-import" onClick={() => setImporting(true)}>
              {t("sourcing.import")}
            </Button>
          )
        }
      />
      <div className="flex flex-wrap items-end justify-between gap-3">
        <Choice
          id="filter"
          label={t("sourcing.status")}
          options={["all", "sourced", "added", "dismissed"] as const}
          value={status ?? "all"}
          change={(item) => onStatus(item === "all" ? undefined : item)}
          display={(item) => t(`sourcing.${item}`)}
        />
        {manage && (
          <Button
            variant="outline"
            disabled={library.isError}
            data-testid="sourcing-new"
            onClick={() => setEditing(null)}
          >
            {t("sourcing.new")}
          </Button>
        )}
      </div>
      {manage && !open && <p>{t("sourcing.closed")}</p>}
      {list.error ? (
        listError("sourcing-error")
      ) : !items ? (
        <QueryLoading testId="sourcing-list-loading" label={t("sourcing.loading")} />
      ) : items.length ? (
        <ProspectTable
          items={items}
          scope={scope}
          onRecord={canRecord ? setRecording : undefined}
          more={list.hasNextPage && !list.isFetching}
          load={() => void list.fetchNextPage({ cancelRefetch: false })}
        />
      ) : (
        <EmptyState
          icon={Users}
          title={t("sourcing.empty")}
          description={t(status ? "sourcing.filtered" : "sourcing.hint")}
          action={
            status ? (
              <Button variant="outline" onClick={() => onStatus(undefined)} data-testid="sourcing-clear">
                {t("sourcing.clear")}
              </Button>
            ) : undefined
          }
        />
      )}
      {recording && canRecord && (
        <RecordNoticeDialog
          candidate={{ ...recording, business_unit_id: unit.id }}
          onRefresh={() => client.invalidateQueries({ queryKey: [...sourcingKey(scope), "prospects"] })}
          onClose={() => setRecording(undefined)}
          refreshError={listError("sourcing-refresh-error")}
        />
      )}
      <section className="bg-card shadow-card grid gap-3 rounded-xl border p-5">
        <h2 className="font-display font-semibold">{t("sourcing.sequences")}</h2>
        {library.isError && (
          <QueryError
            testId="sourcing-library-error"
            error={library.error}
            message={t("sourcing.loadFailed")}
            retryLabel={t("jobs.retry")}
            onRetry={() => void library.refetch()}
          />
        )}
        {!library.isError && library.data.items.length === 0 && (
          <p className="text-muted-foreground">{t("sourcing.noSequences")}</p>
        )}
        {!library.isError &&
          library.data.items.map((sequence) => (
            <div
              key={sequence.id}
              className="flex flex-wrap items-center gap-3 border-t pt-3"
              data-testid={`sourcing-sequence-${sequence.id}`}
            >
              <span className="wrap-anywhere">{sequence.name}</span>
              <Badge variant="outline">{t(`sourcing.${sequence.status}`)}</Badge>
              {manage && sequence.status !== "archived" && (
                <Button size="xs" variant="outline" data-testid="sourcing-edit" onClick={() => setEditing(sequence)}>
                  {t("sourcing.edit")}
                </Button>
              )}
            </div>
          ))}
      </section>
      {importing && canImport && (
        <ImportDialog
          scope={scope}
          country={unit.country_code}
          close={() => setImporting(false)}
          onImported={() => {
            setImporting(false);
            onStatus(undefined);
          }}
        />
      )}
      {editing !== undefined && manage && (
        <SequenceEditor
          scope={scope}
          initial={editing}
          close={() => setEditing(undefined)}
          open={open}
          canPreview={canPreview}
        />
      )}
    </div>
  );
}
