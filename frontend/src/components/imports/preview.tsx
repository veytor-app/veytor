import { useState } from "react";

import { useInfiniteQuery, useMutation } from "@tanstack/react-query";

import { Download } from "lucide-react";
import { useTranslation } from "react-i18next";

import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { downloadImportErrors, type ImportBatch, type ImportRowAction, importRowsQueryOptions } from "@/lib/imports";

import { PreviewTable } from "./preview-table";

const TABS = [undefined, "create", "merge", "skip", "error"] as const satisfies readonly (
  | ImportRowAction
  | undefined
)[];

/** The dry run's answer (migration importer spec §9 S3, criterion 5). */
export function ImportPreview({
  businessUnitId,
  batch,
  onEdit,
}: {
  businessUnitId: string;
  batch: ImportBatch;
  onEdit: () => void;
}) {
  const { t, i18n } = useTranslation();
  const [action, setAction] = useState<ImportRowAction>();
  const [warningsOnly, setWarningsOnly] = useState(false);
  const rows = useInfiniteQuery(
    importRowsQueryOptions(businessUnitId, batch.id, batch.preview_revision ?? 0, { action, warningsOnly }),
  );
  const download = useMutation({
    mutationFn: () => downloadImportErrors(businessUnitId, batch.id, i18n.language),
  });
  const summary = batch.summary.preview;
  const count = new Intl.NumberFormat(i18n.language);
  const tiles = summary
    ? ([
        ["create", summary.create],
        ["merge", summary.merge],
        ["applications", summary.applications_to_create],
        ["keys", summary.keys_to_add],
        ["skip", summary.skip],
        ["error", summary.error],
        ["noticeEmail", summary.notices.email],
        ["noticePhone", summary.notices.phone],
        ["noticeNone", summary.notices.undelivered],
        ["keyChange", summary.key_change_notices],
      ] as const)
    : [];
  return (
    <div className="flex flex-col gap-4" data-testid="import-preview">
      <dl className="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-5">
        {tiles.map(([key, value]) => (
          <div key={key} className="bg-card shadow-card flex flex-col gap-1 rounded-xl border p-5">
            <dt className="text-muted-foreground text-sm">{t(`imports.tiles.${key}`)}</dt>
            <dd
              className="font-display text-4xl font-bold tracking-tight tabular-nums"
              data-testid={`import-tile-${key}`}
            >
              {count.format(value)}
            </dd>
            <dd className="text-muted-foreground text-xs">{t(`imports.tileHints.${key}`)}</dd>
          </div>
        ))}
      </dl>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <fieldset className="flex flex-wrap gap-2">
          <legend className="sr-only">{t("imports.preview.filter")}</legend>
          {TABS.map((tab) => (
            <Button
              key={tab ?? "all"}
              size="sm"
              variant={tab === action ? "default" : "outline"}
              aria-pressed={tab === action}
              onClick={() => setAction(tab)}
              data-testid={`import-tab-${tab ?? "all"}`}
            >
              {t(`imports.preview.tabs.${tab ?? "all"}`)}
            </Button>
          ))}
        </fieldset>
        <div className="flex items-center gap-2">
          <Checkbox
            id="import-warnings"
            checked={warningsOnly}
            onCheckedChange={(checked) => setWarningsOnly(checked === true)}
            data-testid="import-warnings-filter"
          />
          <Label htmlFor="import-warnings">{t("imports.preview.warningsOnly")}</Label>
        </div>
        <div className="flex flex-wrap gap-2">
          {batch.available_actions.includes("edit_mapping") ? (
            <Button size="sm" variant="outline" onClick={onEdit} data-testid="import-edit-mapping">
              {t("imports.preview.editMapping")}
            </Button>
          ) : null}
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
        <PreviewTable
          key={`${action ?? "all"}-${warningsOnly}`}
          rows={rows.data.pages.flatMap((page) => page.items)}
          hasMore={rows.hasNextPage}
          loadingMore={rows.isFetchingNextPage}
          failedMore={rows.isFetchNextPageError}
          onMore={() => void rows.fetchNextPage()}
        />
      )}
    </div>
  );
}
