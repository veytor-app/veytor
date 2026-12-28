import { useEffect, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { commitImport, type ImportBatch, importKey, importQueryOptions, pollImports } from "@/lib/imports";

import { PreviewTiles } from "./tiles";

/** Counts, notice totals and the fixed text the user confirms (spec §9 S4, criterion 1). */
export function ImportConfirm({
  businessUnitId,
  batch,
  onBack,
}: {
  businessUnitId: string;
  batch: ImportBatch;
  onBack: () => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [confirmed, setConfirmed] = useState(false);
  /** When the answer of the commit was lost: only a later read of the batch can say what happened. */
  const [lostAt, setLostAt] = useState<number>();
  const key = importKey(businessUnitId, batch.id);
  // A committing batch leaves this view. Until then, keep asking after a lost answer.
  const watch = useQuery(importQueryOptions(businessUnitId, batch.id));
  useEffect(() => {
    if (lostAt === undefined) return;
    return pollImports(queryClient, importQueryOptions(businessUnitId, batch.id).queryKey);
  }, [queryClient, businessUnitId, batch.id, lostAt]);
  const commit = useMutation({
    mutationFn: () => commitImport(businessUnitId, batch.id, batch.preview_revision ?? 0),
    onMutate: () => setLostAt(undefined),
    onSuccess: (next) => queryClient.setQueryData([...key, "batch"], next),
    onError: async (error) => {
      if (isWriteOutcomeUnknown(error)) setLostAt(Date.now());
      await queryClient.invalidateQueries({ queryKey: key });
    },
  });
  const lost = lostAt !== undefined;
  const stillPreviewed = lost && watch.dataUpdatedAt > lostAt;
  const checking = lost && !stillPreviewed;
  return (
    <div className="flex flex-col gap-4" data-testid="import-confirm">
      {batch.summary.preview ? <PreviewTiles summary={batch.summary.preview} /> : null}
      <div className="bg-card shadow-card flex flex-col gap-4 rounded-xl border p-5">
        <div className="flex items-start gap-3">
          <Checkbox
            id="import-confirmation"
            className="mt-0.5"
            checked={confirmed}
            onCheckedChange={(checked) => setConfirmed(checked === true)}
            data-testid="import-confirmation"
          />
          <Label htmlFor="import-confirmation" className="leading-normal">
            {t("imports.commit.confirmation")}
          </Label>
        </div>
        {lost ? (
          <p role="status" className="text-sm" data-testid={checking ? "import-commit-checking" : "import-commit-lost"}>
            {t(checking ? "imports.commit.checking" : "imports.commit.notStarted")}
          </p>
        ) : commit.isError ? (
          <CommitProblem error={commit.error} />
        ) : null}
        <div className="flex flex-wrap justify-end gap-2">
          <Button variant="outline" onClick={onBack} disabled={commit.isPending} data-testid="import-back-to-preview">
            {t("imports.commit.back")}
          </Button>
          <Button
            disabled={!confirmed || commit.isPending || checking}
            onClick={() => commit.mutate()}
            data-testid="import-commit"
          >
            {t(commit.isPending ? "imports.commit.starting" : "imports.commit.action")}
          </Button>
        </div>
      </div>
    </div>
  );
}

function CommitProblem({ error }: { error: unknown }) {
  const { t } = useTranslation();
  return (
    <p role="alert" className="text-destructive text-sm" data-testid="import-commit-error">
      {t(commitProblem(error))}
      {isApiError(error) && error.importId ? (
        <>
          {" "}
          <Link
            to="/candidates/import/$importId"
            params={{ importId: error.importId }}
            className="underline underline-offset-4"
            data-testid="import-running-batch"
          >
            <span className="font-mono text-xs tabular-nums">{error.importId}</span>
          </Link>
        </>
      ) : null}
    </p>
  );
}

function commitProblem(error: unknown) {
  if (!isApiError(error)) return "imports.commit.failed";
  if (error.type === "urn:talvoro:problem:import-in-progress") return "imports.commit.inProgress";
  if (error.type === "urn:talvoro:problem:import-state-conflict") return "imports.commit.conflict";
  if (error.status === 403) return "imports.commit.forbidden";
  const codes = error.errors?.map((field) => field.code);
  if (codes?.includes("import.nothing_to_commit")) return "imports.commit.nothing";
  if (codes?.includes("import.confirmation_required")) return "imports.commit.textChanged";
  return "imports.commit.failed";
}
