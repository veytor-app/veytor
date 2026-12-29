import { type DragEvent, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";

import { CircleAlert, Upload } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PageHeader } from "@/components/shell/page-header";
import { Button } from "@/components/ui/button";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { ApiError, isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { type ImportHistoryState, importKey, MAX_UPLOAD_BYTES, uploadImport } from "@/lib/imports";

import { isFileCode } from "./codes";
import { ProgressBar } from "./progress-bar";
import { ImportStepper } from "./stepper";

/** `/candidates/import/new` (migration importer spec §9 S3, criterion 1). */
export function NewImportPage() {
  const { t } = useTranslation();
  const { unit } = useActiveBusinessUnit();
  return (
    <div data-testid="page-import-new" className="flex flex-col">
      <PageHeader
        title={t("imports.title")}
        description={t("imports.upload.description")}
        actions={
          <Button variant="outline" asChild>
            <Link to="/candidates/import" data-testid="import-history-link">
              {t("imports.history.link")}
            </Link>
          </Button>
        }
      />
      <ImportStepper current="upload" />
      {unit ? <UploadForm key={unit.id} businessUnitId={unit.id} /> : null}
    </div>
  );
}

function UploadForm({ businessUnitId }: { businessUnitId: string }) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const input = useRef<HTMLInputElement>(null);
  const [problem, setProblem] = useState<string>();
  const [progress, setProgress] = useState(0);
  const [over, setOver] = useState(false);

  const upload = useMutation({
    mutationFn: (file: File) => uploadImport(businessUnitId, file, setProgress),
    onSuccess: (batch) => queryClient.setQueryData([...importKey(businessUnitId, batch.id), "batch"], batch),
    onError: (error) => setProblem(uploadProblem(error)),
  });

  function uploadProblem(error: unknown): string {
    if (!isApiError(error)) return t("imports.upload.failed");
    if (error.status === 413) return t("imports.upload.tooLarge");
    if (error.status === 422) return t(`imports.codes.${isFileCode(error.code) ? error.code : "file.unreadable"}`);
    if (error.type === "urn:talvoro:problem:import-limit") return t("imports.upload.limit");
    if (error.status === 429) return t("imports.upload.tooMany");
    if (error.status === 503) return t("imports.upload.storageUnavailable");
    if (isWriteOutcomeUnknown(error)) return t("imports.upload.outcomeUnknown");
    return t("imports.upload.failed");
  }

  function choose(files: FileList | null) {
    const file = files?.[0];
    if (!file || upload.isPending) return;
    setProblem(undefined);
    setProgress(0);
    if (!/\.(csv|json)$/i.test(file.name)) {
      setProblem(t("imports.upload.wrongType"));
    } else if (file.size > MAX_UPLOAD_BYTES) {
      setProblem(uploadProblem(new ApiError({ type: "about:blank", title: "Payload Too Large", status: 413 })));
    } else {
      upload.mutate(file, {
        // Not run once the form is gone: a late answer must not pull the user back.
        onSuccess: (batch) =>
          void navigate({
            to: "/candidates/import/$importId",
            params: { importId: batch.id },
            state: (previous) => ({ ...previous, ...({ uploaded: true } satisfies ImportHistoryState) }),
          }),
      });
    }
  }

  function drop(event: DragEvent) {
    event.preventDefault();
    setOver(false);
    choose(event.dataTransfer.files);
  }

  const percent = Math.round(progress * 100);
  return (
    <div className="flex max-w-2xl flex-col gap-4">
      {/* biome-ignore lint/a11y/noStaticElementInteractions: dropping is an extra way; the button does the same. */}
      <div
        onDragOver={(event) => {
          event.preventDefault();
          setOver(true);
        }}
        onDragLeave={() => setOver(false)}
        onDrop={drop}
        data-testid="import-dropzone"
        className={`flex flex-col items-center gap-3 rounded-xl border border-dashed px-6 py-12 text-center ${over ? "bg-muted border-primary" : "bg-card"}`}
      >
        <Upload size={18} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground" />
        <p className="text-card-foreground font-semibold">{t("imports.upload.drop")}</p>
        <p className="text-muted-foreground text-sm">{t("imports.upload.limits")}</p>
        <Button type="button" onClick={() => input.current?.click()} disabled={upload.isPending}>
          {t("imports.upload.choose")}
        </Button>
        <input
          ref={input}
          type="file"
          accept=".csv,.json,text/csv,application/json"
          className="sr-only"
          tabIndex={-1}
          aria-label={t("imports.upload.choose")}
          data-testid="import-file"
          onChange={(event) => {
            choose(event.target.files);
            // The same file can be chosen again after a problem.
            event.target.value = "";
          }}
        />
      </div>
      {upload.isPending ? (
        <div role="status" className="flex flex-col gap-2" data-testid="import-upload-progress">
          <p className="text-sm font-medium">{t("imports.upload.progress", { percent })}</p>
          <ProgressBar max={100} value={percent} />
        </div>
      ) : null}
      {problem ? (
        <p role="alert" data-testid="import-upload-error" className="text-destructive flex items-start gap-2 text-sm">
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
          {problem}
        </p>
      ) : null}
    </div>
  );
}
