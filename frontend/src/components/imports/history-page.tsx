import { useEffect } from "react";

import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Download, FileClock, Upload } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT } from "@/components/privacy/portal-format";
import { useFormatDateTime } from "@/components/settings/settings-fields";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { hasOrgPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import {
  downloadImportErrors,
  hasNothingToImport,
  type ImportBatch,
  importHistoryQueryOptions,
  isWorking,
  pollImports,
} from "@/lib/imports";
import { usersQueryOptions } from "@/lib/team";

import { BatchActionDialog } from "./batch-actions";

const COLUMNS = ["id", "status", "counts", "creator", "created", "finished", "actions"] as const;

/** `/candidates/import` (migration importer spec §9 S4, criterion 4). */
export function ImportHistoryPage() {
  const { t } = useTranslation();
  const { unit } = useActiveBusinessUnit();
  return (
    <div data-testid="page-import-history" className="flex flex-col">
      <PageHeader
        title={t("imports.history.title")}
        description={t("imports.history.description")}
        actions={
          <Button asChild>
            <Link to="/candidates/import/new" data-testid="import-new">
              <Upload size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("imports.title")}
            </Link>
          </Button>
        }
      />
      {unit ? <History key={unit.id} businessUnitId={unit.id} /> : null}
    </div>
  );
}

function History({ businessUnitId }: { businessUnitId: string }) {
  const { t } = useTranslation();
  const history = useInfiniteQuery(importHistoryQueryOptions(businessUnitId));
  const me = useMe();
  const client = useQueryClient();
  const working = history.data?.pages.some((page) => page.items.some((batch) => isWorking(batch.status))) ?? false;
  useEffect(() => {
    if (working) return pollImports(client, importHistoryQueryOptions(businessUnitId).queryKey);
  }, [client, businessUnitId, working]);
  // Names need `users.read`; without it a colleague shows as their user ID.
  const users = useQuery({ ...usersQueryOptions(), enabled: hasOrgPermission(me, "users.read") });

  if (history.isPending) {
    return <QueryLoading testId="import-history-loading" label={t("imports.history.loading")} />;
  }
  if (history.isError && !history.data) {
    return (
      <QueryError
        error={history.error}
        testId="import-history-error"
        message={t("imports.history.loadFailed")}
        retryLabel={t("imports.retry")}
        onRetry={() => void history.refetch()}
      />
    );
  }
  const batches = history.data.pages.flatMap((page) => page.items);
  if (batches.length === 0) {
    return (
      <div data-testid="import-history-empty">
        <EmptyState
          icon={FileClock}
          title={t("imports.history.emptyTitle")}
          description={t("imports.history.emptyDescription")}
        />
      </div>
    );
  }
  function creator(id: string) {
    if (id === me?.user?.id) return <span>{t("imports.history.you")}</span>;
    const user = users.data?.find((candidate) => candidate.id === id);
    return user ? <span {...USER_CONTENT}>{user.display_name}</span> : <span className={MONO_CLASSES}>{id}</span>;
  }
  return (
    <div className="flex flex-col gap-3">
      <div className="bg-card shadow-card rounded-xl border p-2">
        <Table aria-label={t("imports.history.title")}>
          <TableHeader>
            <TableRow>
              {COLUMNS.map((column) => (
                <TableHead key={column}>{t(`imports.history.columns.${column}`)}</TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody>
            {batches.map((batch) => (
              <BatchRow
                key={batch.id}
                businessUnitId={businessUnitId}
                batch={batch}
                creator={creator(batch.created_by)}
              />
            ))}
          </TableBody>
        </Table>
      </div>
      {history.isFetchNextPageError ? (
        <p role="alert" className="text-destructive text-sm" data-testid="import-history-more-failed">
          {t("imports.history.loadFailed")}
        </p>
      ) : null}
      {history.hasNextPage ? (
        <Button
          variant="outline"
          className="self-center"
          disabled={history.isFetchingNextPage}
          onClick={() => void history.fetchNextPage()}
          data-testid="import-history-more"
        >
          {t("imports.history.more")}
        </Button>
      ) : null}
    </div>
  );
}

function BatchRow({
  businessUnitId,
  batch,
  creator,
}: {
  businessUnitId: string;
  batch: ImportBatch;
  creator: React.ReactNode;
}) {
  const { t, i18n } = useTranslation();
  const date = useFormatDateTime();
  const download = useMutation({
    mutationFn: () => downloadImportErrors(businessUnitId, batch.id, i18n.language),
  });
  const actions = batch.available_actions;
  const done = batch.summary.commit;
  const preview = batch.summary.preview;
  const nothing = hasNothingToImport(batch);
  // A commit that was stopped is not a cancelled upload: rows stayed written.
  const status = batch.status === "cancelled" && batch.committed_at !== null ? "stopped" : batch.status;
  return (
    <TableRow data-testid={`import-history-row-${batch.id}`}>
      <TableCell>
        <Link
          to="/candidates/import/$importId"
          params={{ importId: batch.id }}
          className="text-primary underline underline-offset-4"
          aria-label={batch.id}
          data-testid="import-history-open"
        >
          {/* The end of the ID: its start is the upload time, which files of one minute share. */}
          <span className={MONO_CLASSES}>{batch.id.slice(-8)}</span>
        </Link>
      </TableCell>
      <TableCell>
        <Badge variant={batch.status === "failed" ? "destructive" : "secondary"} data-testid="import-history-status">
          {t(`imports.history.statuses.${status}`)}
        </Badge>
      </TableCell>
      <TableCell className="whitespace-normal" data-testid="import-history-counts">
        {done
          ? t("imports.history.committedCounts", { created: done.created, merged: done.merged, refused: done.error })
          : preview
            ? t("imports.history.previewCounts", {
                created: preview.create,
                merged: preview.merge,
                refused: preview.error,
              })
            : batch.row_count === null
              ? null
              : t("imports.history.rowCount", { rows: batch.row_count })}
        {nothing ? (
          <p className="text-muted-foreground" data-testid="import-history-nothing">
            {t("imports.history.nothingToImport")}
          </p>
        ) : null}
      </TableCell>
      <TableCell className="whitespace-normal">{creator}</TableCell>
      <TableCell className={`${MONO_CLASSES} whitespace-normal`}>{date(batch.created_at)}</TableCell>
      <TableCell className={`${MONO_CLASSES} whitespace-normal`}>
        {batch.finished_at ? date(batch.finished_at) : null}
      </TableCell>
      <TableCell>
        <div className="flex flex-wrap items-center justify-end gap-2">
          {actions.includes("edit_mapping") || actions.includes("commit") ? (
            <Button size="xs" variant="outline" asChild>
              <Link to="/candidates/import/$importId" params={{ importId: batch.id }} data-testid="import-continue">
                {t(actions.includes("commit") && !nothing ? "imports.history.review" : "imports.history.continue")}
              </Link>
            </Button>
          ) : null}
          {actions.includes("download_errors") ? (
            <Button
              size="xs"
              variant="outline"
              disabled={download.isPending}
              onClick={() => download.mutate()}
              data-testid="import-download-errors"
            >
              <Download size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("imports.preview.download")}
            </Button>
          ) : null}
          {actions.includes("cancel") ? (
            <BatchActionDialog businessUnitId={businessUnitId} importId={batch.id} kind="cancel" size="xs" />
          ) : null}
          {actions.includes("stop") ? (
            <BatchActionDialog businessUnitId={businessUnitId} importId={batch.id} kind="stop" size="xs" />
          ) : null}
        </div>
        {download.isError ? (
          <p role="alert" className="text-destructive text-sm">
            {t("imports.preview.downloadFailed")}
          </p>
        ) : null}
      </TableCell>
    </TableRow>
  );
}
