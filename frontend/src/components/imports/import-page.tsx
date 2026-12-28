import { useEffect, useRef, useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useRouterState } from "@tanstack/react-router";

import { FileX2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT } from "@/components/privacy/portal-format";
import { EmptyState } from "@/components/shell/empty-state";
import {
  LeaveDialog,
  type UnitSwitch,
  useLeaveGuard,
  useReportUnsaved,
  type useUnitHold,
} from "@/components/shell/leave-guard";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { draftChanged, initialDraft, type MappingDraft } from "@/lib/import-mapping";
import { type ImportBatch, type ImportHistoryState, importQueryOptions, isWorking, pollImports } from "@/lib/imports";

import { BatchActionDialog } from "./batch-actions";
import { isFileCode } from "./codes";
import { ImportConfirm } from "./confirm";
import { MappingEditor, type MappingFailure, type MappingStep } from "./mapping-editor";
import { ImportPreview } from "./preview";
import { ImportProgress } from "./progress";
import { ImportResult } from "./result";
import { type ImportStep, ImportStepper } from "./stepper";

type Held = ReturnType<typeof useUnitHold>;

/** `/candidates/import/$importId` (migration importer spec §9 S3, criterion 2). */
export function ImportPage({
  importId,
  unit,
  unitSwitch,
  onUnsavedChange,
}: { importId: string } & Pick<Held, "unit" | "unitSwitch" | "onUnsavedChange">) {
  return unit ? (
    <ImportBatchPage
      key={`${unit.id}-${importId}`}
      businessUnitId={unit.id}
      importId={importId}
      unitSwitch={unitSwitch}
      onUnsavedChange={onUnsavedChange}
    />
  ) : null;
}

/** The statuses in which mapping choices can still be saved. */
const MAPPABLE: readonly ImportBatch["status"][] = ["inspecting", "needs_mapping", "validating", "previewed"];

/** What makes two reads of a file the same one for the mapping: its columns. */
function columnsOf(batch: ImportBatch | undefined) {
  return JSON.stringify(batch?.columns?.map((column) => column.label) ?? null);
}

function ImportBatchPage({
  businessUnitId,
  importId,
  unitSwitch,
  onUnsavedChange,
}: {
  businessUnitId: string;
  importId: string;
  unitSwitch: UnitSwitch | null;
  onUnsavedChange: Held["onUnsavedChange"];
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const batch = useQuery(importQueryOptions(businessUnitId, importId));
  /** The mapping step on screen, or nothing when the preview is. */
  const [editing, setEditing] = useState<MappingStep>();
  /** The preview revision whose confirmation is on screen: a new preview goes back to its rows. */
  const [confirming, setConfirming] = useState<number>();
  /** The user's mapping choices, for the columns they were made on. */
  const [edits, setEdits] = useState<{ columns: string; draft: MappingDraft }>();
  const [failure, setFailure] = useState<MappingFailure>();

  const working = batch.data ? isWorking(batch.data.status) : false;
  useEffect(() => {
    if (working) return pollImports(client, importQueryOptions(businessUnitId, importId).queryKey);
  }, [client, businessUnitId, importId, working]);

  const columns = columnsOf(batch.data);
  const held = edits?.columns === columns ? edits.draft : undefined;
  const unsaved = !!batch.data && !!held && MAPPABLE.includes(batch.data.status) && draftChanged(batch.data, held);
  const { blocker: leaving, openedBy } = useLeaveGuard(unsaved);
  useReportUnsaved(unsaved, businessUnitId, openedBy, onUnsavedChange);

  const draft = batch.data ? (held ?? initialDraft(batch.data)) : undefined;
  // Without a job column there are no values to map.
  const mapping = editing === "values" && draft?.fields.job === undefined ? "columns" : editing;
  const confirm =
    batch.data?.status === "previewed" &&
    !mapping &&
    confirming === batch.data.preview_revision &&
    batch.data.available_actions.includes("commit");
  // A save that failed keeps the editor on screen while another one's mapping is checked.
  const kept = batch.data?.status === "validating" && failure ? (mapping ?? "columns") : undefined;
  const step = batch.data ? (confirm ? "import" : (kept ?? stepOf(batch.data, mapping))) : undefined;

  // What led to this step went away with the last one: focus moves to the new step, also after an upload.
  const heading = useRef<HTMLHeadingElement>(null);
  const uploaded = useRouterState({ select: (state) => (state.location.state as ImportHistoryState).uploaded });
  const moved = useRef(uploaded === true);
  const status = batch.data?.status;
  useEffect(() => {
    // A file still being read has no step of its own yet.
    if (!step || status === "inspecting" || !moved.current) return;
    moved.current = false;
    heading.current?.focus();
  }, [step, status]);
  // A commit watched to its end gives way to its result.
  const watched = useRef(false);
  useEffect(() => {
    if (status === "committing") watched.current = true;
  }, [status]);
  const goTo = (next: MappingStep | undefined) => {
    moved.current = true;
    setEditing(next);
  };
  const confirmStep = (revision: number | undefined) => {
    moved.current = true;
    setConfirming(revision);
  };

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
  const stay = () => {
    leaving.reset?.();
    unitSwitch?.stay();
  };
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
      <ImportStepper current={step ?? "upload"} />
      <h2 ref={heading} tabIndex={-1} className="sr-only" data-testid="import-step-heading">
        {t(`imports.stepper.${step ?? "upload"}`)}
      </h2>
      {data.status === "inspecting" ? (
        <QueryLoading testId="import-inspecting" label={t("imports.inspecting")} />
      ) : data.status === "validating" && !failure ? (
        <QueryLoading testId="import-validating" label={t("imports.validating")} />
      ) : data.status === "needs_mapping" ||
        (data.status === "previewed" && mapping) ||
        data.status === "validating" ? (
        <MappingEditor
          key={data.mapping_revision}
          businessUnitId={businessUnitId}
          batch={data}
          step={mapping ?? "columns"}
          onStep={goTo}
          draft={draft ?? initialDraft(data)}
          onDraft={(update) =>
            setEdits((current) => ({
              columns,
              draft: update(current?.columns === columns ? current.draft : initialDraft(data)),
            }))
          }
          onSaved={() => setEdits(undefined)}
          failure={failure}
          onFailure={(next) => {
            setFailure(next);
            // A new status must not take the editor, and the choices in it, off the screen.
            if (next) setEditing(mapping ?? "columns");
          }}
        />
      ) : data.status === "previewed" ? (
        confirm ? (
          <ImportConfirm businessUnitId={businessUnitId} batch={data} onBack={() => confirmStep(undefined)} />
        ) : (
          <ImportPreview
            businessUnitId={businessUnitId}
            batch={data}
            onEdit={() => goTo("columns")}
            onContinue={() => confirmStep(data.preview_revision ?? undefined)}
          />
        )
      ) : data.status === "committing" ? (
        <ImportProgress businessUnitId={businessUnitId} batch={data} stale={batch.isError} />
      ) : committed ? (
        <ImportResult businessUnitId={businessUnitId} batch={data} focusTitle={watched.current} />
      ) : data.status === "failed" || data.status === "cancelled" || data.status === "expired" ? (
        <Ended batch={data} />
      ) : null}
      <LeaveDialog
        open={leaving.status === "blocked" || !!unitSwitch}
        onStay={stay}
        onLeave={() => (leaving.status === "blocked" ? leaving.proceed?.() : unitSwitch?.leave())}
        title={t("imports.mapping.leave.title")}
        description={t("imports.mapping.leave.description")}
        stayLabel={t("imports.mapping.leave.stay")}
        leaveLabel={t("imports.mapping.leave.leave")}
        testId="import-leave"
      />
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
