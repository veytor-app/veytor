import { useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { FileX2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { type ImportBatch, importQueryOptions } from "@/lib/imports";

import { BatchActionDialog } from "./batch-actions";
import { isFileCode } from "./codes";
import { ImportConfirm } from "./confirm";
import { MappingEditor, type MappingStep } from "./mapping-editor";
import { ImportPreview } from "./preview";
import { ImportProgress } from "./progress";
import { ImportResult } from "./result";
import { type ImportStep, ImportStepper } from "./stepper";

/** `/candidates/import/$importId` (migration importer spec §9 S3, criterion 2). */
export function ImportPage({ importId }: { importId: string }) {
  const { unit } = useActiveBusinessUnit();
  return unit ? <ImportBatchPage key={`${unit.id}-${importId}`} businessUnitId={unit.id} importId={importId} /> : null;
}

function ImportBatchPage({ businessUnitId, importId }: { businessUnitId: string; importId: string }) {
  const { t } = useTranslation();
  const batch = useQuery(importQueryOptions(businessUnitId, importId));
  /** The mapping step on screen, or nothing when the preview is. */
  const [editing, setEditing] = useState<MappingStep>();
  /** The preview revision whose confirmation is on screen: a new preview goes back to its rows. */
  const [confirming, setConfirming] = useState<number>();

  if (batch.isPending) {
    return <QueryLoading testId="import-loading" label={t("imports.loading")} />;
  }
  if (batch.isError && !batch.data) {
    return (
      <QueryError
        error={batch.error}
        testId="import-error"
        message={t("imports.loadFailed")}
        retryLabel={t("imports.retry")}
        onRetry={() => void batch.refetch()}
      />
    );
  }
  const data = batch.data;
  const confirm =
    data.status === "previewed" &&
    !editing &&
    confirming === data.preview_revision &&
    data.available_actions.includes("commit");
  const step = confirm ? "import" : stepOf(data, editing);
  const committed = data.committed_at !== null;
  return (
    <div data-testid="page-import" className="flex flex-col">
      <PageHeader
        title={t("imports.title")}
        description={t(committed ? "imports.committedDescription" : "imports.description")}
        actions={
          <>
            <Button variant="ghost" asChild>
              <Link to="/candidates/import" data-testid="import-history-link">
                {t("imports.history.link")}
              </Link>
            </Button>
            {data.available_actions.includes("cancel") ? (
              <BatchActionDialog businessUnitId={businessUnitId} importId={importId} kind="cancel" />
            ) : null}
          </>
        }
      />
      <p className="text-muted-foreground -mt-4 mb-4 text-sm">
        {t("imports.fileId")}{" "}
        <span className={MONO_CLASSES} data-testid="import-id" {...USER_CONTENT}>
          {data.id}
        </span>
      </p>
      <ImportStepper current={step} />
      {data.status === "inspecting" ? (
        <QueryLoading testId="import-inspecting" label={t("imports.inspecting")} />
      ) : data.status === "validating" ? (
        <QueryLoading testId="import-validating" label={t("imports.validating")} />
      ) : data.status === "needs_mapping" || (data.status === "previewed" && editing) ? (
        <MappingEditor
          key={data.mapping_revision}
          businessUnitId={businessUnitId}
          batch={data}
          step={editing ?? "columns"}
          onStep={setEditing}
        />
      ) : data.status === "previewed" ? (
        confirm ? (
          <ImportConfirm businessUnitId={businessUnitId} batch={data} onBack={() => setConfirming(undefined)} />
        ) : (
          <ImportPreview
            businessUnitId={businessUnitId}
            batch={data}
            onEdit={() => setEditing("columns")}
            onContinue={() => setConfirming(data.preview_revision ?? undefined)}
          />
        )
      ) : data.status === "committing" ? (
        <ImportProgress businessUnitId={businessUnitId} batch={data} stale={batch.isError} />
      ) : committed ? (
        <ImportResult businessUnitId={businessUnitId} batch={data} />
      ) : data.status === "failed" || data.status === "cancelled" || data.status === "expired" ? (
        <Ended batch={data} />
      ) : null}
    </div>
  );
}

function stepOf(batch: ImportBatch, editing: MappingStep | undefined): ImportStep {
  if (batch.committed_at !== null) return "import";
  switch (batch.status) {
    case "inspecting":
    case "failed":
    case "cancelled":
    case "expired":
      return "upload";
    case "needs_mapping":
      return editing ?? "columns";
    case "validating":
      return "preview";
    case "previewed":
      return editing ?? "preview";
    case "committing":
    case "completed":
      return "import";
  }
}

function Ended({ batch }: { batch: ImportBatch }) {
  const { t } = useTranslation();
  const failure = batch.failure_code ?? undefined;
  return (
    <div data-testid={`import-${batch.status}`}>
      <EmptyState
        icon={FileX2}
        title={t(
          `imports.ended.${batch.status === "failed" ? "failed" : batch.status === "expired" ? "expired" : "cancelled"}`,
        )}
        description={isFileCode(failure) ? t(`imports.codes.${failure}`) : t("imports.ended.description")}
        action={
          <Button asChild>
            <Link to="/candidates/import/new" data-testid="import-again">
              {t("imports.ended.again")}
            </Link>
          </Button>
        }
      />
    </div>
  );
}
