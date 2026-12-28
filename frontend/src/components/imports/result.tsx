import { useEffect, useRef, useState } from "react";

import { useInfiniteQuery, useMutation } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { Download } from "lucide-react";
import { useTranslation } from "react-i18next";

import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { downloadImportErrors, type ImportBatch, type ImportRow, importRowsQueryOptions } from "@/lib/imports";

import { isFileCode } from "./codes";
import { CandidateLink, Cell, ImportRowsTable, Reasons } from "./preview-table";
import { CommitTiles } from "./tiles";

const COLUMNS = ["line", "outcome", "candidate", "reasons"] as const;
const GRID = "grid grid-cols-[4rem_8rem_10rem_minmax(14rem,1fr)] gap-3 px-4";

/** What the commit did, also when it was stopped or failed part way (spec §9 S4, criterion 3). */
export function ImportResult({
  businessUnitId,
  batch,
  focusTitle,
}: {
  businessUnitId: string;
  batch: ImportBatch;
  /** The import finished on screen: focus moves to what it ended as. */
  focusTitle: boolean;
}) {
  const { t, i18n } = useTranslation();
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    if (focusTitle) title.current?.focus();
  }, [focusTitle]);
  const [changedOnly, setChangedOnly] = useState(false);
  const rows = useInfiniteQuery(
    importRowsQueryOptions(businessUnitId, batch.id, batch.preview_revision ?? 0, {
      action: undefined,
      warningsOnly: false,
      changedOnly,
      finishedAt: batch.finished_at,
    }),
  );
  const download = useMutation({
    mutationFn: () => downloadImportErrors(businessUnitId, batch.id, i18n.language),
  });
  const failure = batch.failure_code ?? undefined;
  return (
    <div className="flex flex-col gap-4" data-testid="import-result" data-status={batch.status}>
      <div className="flex flex-col gap-1">
        <h2 ref={title} tabIndex={-1} className="font-display text-lg font-semibold" data-testid="import-result-title">
          {t(
            `imports.result.title.${batch.status === "completed" ? "completed" : batch.status === "cancelled" ? "cancelled" : "failed"}`,
          )}
        </h2>
        {isFileCode(failure) ? <p className="text-sm">{t(`imports.codes.${failure}`)}</p> : null}
        {batch.purged_at ? (
          <p className="text-muted-foreground text-sm" data-testid="import-file-deleted">
            {t("imports.result.fileDeleted")}
          </p>
        ) : null}
      </div>
      {batch.summary.commit ? <CommitTiles summary={batch.summary.commit} /> : null}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <fieldset className="flex flex-wrap gap-2">
          <legend className="sr-only">{t("imports.preview.filter")}</legend>
          {[false, true].map((changed) => (
            <Button
              key={String(changed)}
              size="sm"
              variant={changed === changedOnly ? "default" : "outline"}
              aria-pressed={changed === changedOnly}
              onClick={() => setChangedOnly(changed)}
              data-testid={changed ? "import-tab-changed" : "import-tab-all"}
            >
              {t(changed ? "imports.result.changed" : "imports.preview.tabs.all")}
            </Button>
          ))}
        </fieldset>
        <div className="flex flex-wrap gap-2">
          {batch.available_actions.includes("download_errors") ? (
            <Button
              size="sm"
              variant="outline"
              disabled={download.isPending}
              onClick={() => download.mutate()}
              data-testid="import-download-errors"
            >
              <Download size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("imports.preview.download")}
            </Button>
          ) : null}
        </div>
      </div>
      {download.isError ? (
        <p role="alert" className="text-destructive text-sm" data-testid="import-download-failed">
          {t("imports.preview.downloadFailed")}
        </p>
      ) : null}
      {rows.isPending ? (
        <QueryLoading testId="import-rows-loading" label={t("imports.preview.loading")} />
      ) : rows.isError && !rows.data ? (
        <QueryError
          error={rows.error}
          testId="import-rows-error"
          message={t("imports.preview.loadFailed")}
          retryLabel={t("imports.retry")}
          onRetry={() => void rows.refetch()}
        />
      ) : (
        <ImportRowsTable
          key={String(changedOnly)}
          rows={rows.data.pages.flatMap((page) => page.items)}
          hasMore={rows.hasNextPage}
          loadingMore={rows.isFetchingNextPage}
          failedMore={rows.isFetchNextPageError}
          onMore={() => void rows.fetchNextPage()}
          label={t("imports.result.table")}
          headers={COLUMNS.map((column) => t(`imports.result.columns.${column}`))}
          grid={GRID}
          minWidth="min-w-[40rem]"
          renderRow={(row) => <ResultRow row={row} />}
        />
      )}
    </div>
  );
}

function ResultRow({ row }: { row: ImportRow }) {
  const { t } = useTranslation();
  const outcome = row.committed_action;
  return (
    // biome-ignore lint/a11y/useSemanticElements: virtualized rows are positioned, which a table cannot be.
    // biome-ignore lint/a11y/useFocusableInteractive: a row is not a control.
    <div role="row" className={`${GRID} border-b py-3 text-sm`} data-testid={`import-row-${row.line}`}>
      <Cell>
        <span className="font-mono text-xs tabular-nums">{row.line}</span>
      </Cell>
      <Cell>
        <Badge variant={outcome === "error" ? "destructive" : "secondary"} data-testid="import-row-outcome">
          {t(`imports.result.outcomes.${outcome ?? "not_processed"}`)}
        </Badge>
      </Cell>
      <Cell>
        <div className="flex flex-col items-start gap-1">
          {row.candidate_id ? <CandidateLink id={row.candidate_id} /> : null}
          {row.job_id ? (
            <Link
              to="/jobs/$jobId/pipeline"
              params={{ jobId: row.job_id }}
              className="text-primary underline underline-offset-4"
              aria-label={t("imports.result.openBoardLine", { line: row.line })}
              data-testid="import-row-board"
            >
              {t("imports.result.openBoard")}
            </Link>
          ) : null}
        </div>
      </Cell>
      <Cell>
        {/* The candidate has its own column, so the merge link is not repeated. */}
        <Reasons row={{ ...row, candidate_id: null }} />
      </Cell>
    </div>
  );
}
