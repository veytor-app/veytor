import { useTranslation } from "react-i18next";

import type { ImportBatch } from "@/lib/imports";

import { BatchActionDialog } from "./batch-actions";

/** A commit in the server's hands (spec §9 S4, criterion 2). The batch is polled by the page. */
export function ImportProgress({
  businessUnitId,
  batch,
  stale,
}: {
  businessUnitId: string;
  batch: ImportBatch;
  /** The last read failed: the numbers are the ones before it. */
  stale: boolean;
}) {
  const { t, i18n } = useTranslation();
  const count = new Intl.NumberFormat(i18n.language);
  const total = batch.row_count ?? 0;
  // A commit offers "stop" until one is accepted, so its absence says the import is stopping.
  const canStop = batch.available_actions.includes("stop");
  return (
    <div
      className="bg-card shadow-card flex max-w-2xl flex-col gap-4 rounded-xl border p-4"
      data-testid="import-progress"
    >
      <div role="status" className="flex flex-col gap-2">
        <p className="font-medium" data-testid="import-progress-count">
          {t("imports.progress.rows", { done: count.format(batch.processed_rows), total: count.format(total) })}
        </p>
        <progress
          className="accent-primary h-2 w-full"
          aria-label={t("imports.progress.label")}
          max={Math.max(total, 1)}
          value={batch.processed_rows}
        />
      </div>
      <p className="text-muted-foreground text-sm">{t("imports.progress.note")}</p>
      {stale ? (
        <p role="status" className="text-sm" data-testid="import-progress-stale">
          {t("imports.progress.stale")}
        </p>
      ) : null}
      {canStop ? (
        <div className="flex justify-end">
          <BatchActionDialog businessUnitId={businessUnitId} importId={batch.id} kind="stop" />
        </div>
      ) : (
        <p role="status" className="text-sm" data-testid="import-progress-stopping">
          {t("imports.progress.stopping")}
        </p>
      )}
    </div>
  );
}
