import { useEffect, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { FileText, RotateCw, TriangleAlert, Upload } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { isApiError } from "@/lib/api-client";
import { refreshActive } from "@/lib/background-reads";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { onlineWrites } from "@/lib/not-sent";
import { pipelineKey } from "@/lib/pipeline/api";
import {
  parseAgainMutation,
  pollPending,
  RESUME_ACCEPT,
  rereadResume,
  resumeKey,
  resumeParsesQuery,
  uploadErrorKey,
  uploadResumeMutation,
} from "@/lib/resume-matching";

import { ResumeChoice } from "./resume-choice";
import { ResumeViewer } from "./resume-viewer";

/**
 * A candidate's resume on their page and in the application drawer (spec §9 S5 AC 1): upload, the
 * latest parse's status, "Parse again", and the viewer. The caller shows it only to readers.
 */
export function ResumeSection({
  unit,
  candidateId,
  applicationId,
  resumeDocumentId,
  resumeReadAt = 0,
  canSelect = false,
  canManage,
  reloading = false,
}: {
  unit: string;
  candidateId: string;
  applicationId?: string | undefined;
  /** The application's resume document in effect, the one its card's warning refers to. */
  resumeDocumentId?: string | null | undefined;
  /** When `resumeDocumentId` was last read. */
  resumeReadAt?: number;
  canSelect?: boolean;
  canManage: boolean;
  /** The record around the section is being loaded again; the resume is read again with it. */
  reloading?: boolean;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const client = useQueryClient();
  const input = useRef<HTMLInputElement>(null);
  // The parse the person opened. A newer one from a later read does not replace it.
  const [viewed, setViewed] = useState<{ parseId: string; open: boolean } | null>(null);
  const parses = useQuery(resumeParsesQuery(unit, candidateId));
  const pending = parses.data?.items.some(({ status }) => status === "pending");
  useEffect(() => {
    if (pending) return pollPending(client, resumeParsesQuery(unit, candidateId).queryKey);
  }, [client, unit, candidateId, pending]);
  const reloaded = useRef(false);
  useEffect(() => {
    if (reloading) reloaded.current = true;
    else if (reloaded.current) {
      reloaded.current = false;
      // A failed read shows in the section itself.
      void rereadResume(client, unit, candidateId).catch(() => undefined);
    }
  }, [client, unit, candidateId, reloading]);
  // The pipeline key covers the board's warning icon and the candidate's document list.
  const refresh = () =>
    Promise.all([
      client.invalidateQueries({ queryKey: resumeKey(unit, candidateId) }),
      client.invalidateQueries({ queryKey: pipelineKey(unit) }),
    ]);
  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  const [uploaded, setUploaded] = useState<{ documentId: string; at: number } | null>(null);
  const upload = useMutation({
    ...uploadResumeMutation(unit, candidateId, applicationId, write),
    onMutate: () => setUploaded(null),
    onSuccess: (document) => {
      if (document) setUploaded({ documentId: document.id, at: Date.now() });
      return refresh();
    },
    // The app reads again here, at once or on reconnect, so these reads are background reads.
    // Not awaited: offline, the reads wait for the reconnect, and the error must not wait with them.
    onError: (error) => {
      if (!isCandidateWriteOutcomeUnknown(error)) return;
      // A failed read shows in the section itself.
      void Promise.all([rereadResume(client, unit, candidateId), refreshActive(client, pipelineKey(unit))]).catch(
        () => undefined,
      );
    },
  });
  const reparse = useMutation({
    ...parseAgainMutation(unit, candidateId),
    onSuccess: refresh,
  });
  // An application shows its resume in effect; with none, the candidate's other resumes, and says so.
  const all = parses.data?.items ?? [];
  const items = resumeDocumentId ? all.filter((parse) => parse.document_id === resumeDocumentId) : all;
  // A later upload replaces the resume in effect unless a person chose one. Only a read made since
  // the upload can tell.
  const keptChoice =
    !!uploaded && !!resumeDocumentId && resumeDocumentId !== uploaded.documentId && resumeReadAt >= uploaded.at;
  const others = !!applicationId && !resumeDocumentId && all.length > 0;
  // Status, failure, and "Parse again" follow the newest parse (the list is newest first). The
  // viewer and the warnings follow the newest one that read the document: a failed parse counts
  // when it left warnings.
  const newest = items[0];
  const read =
    items.find(
      ({ status, warning_codes }) =>
        status === "succeeded" || status === "awaiting_consent" || warning_codes.length > 0,
    ) ?? newest;
  const failed = parses.isError ? parses : null;

  return (
    <section aria-labelledby="resume-title" data-testid="resume-section" className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 id="resume-title" className="font-display text-base font-semibold tracking-tight">
          {t("candidates.resume.title")}
        </h2>
        {canManage ? (
          <>
            <input
              ref={input}
              type="file"
              accept={RESUME_ACCEPT}
              className="sr-only"
              tabIndex={-1}
              aria-hidden="true"
              data-testid="resume-file"
              onChange={(event) => {
                const file = event.target.files?.[0];
                event.target.value = "";
                if (file) upload.mutate(file);
              }}
            />
            <Button
              size="sm"
              variant="outline"
              disabled={upload.isPending}
              onClick={() => input.current?.click()}
              data-testid="resume-upload"
            >
              <Upload size={16} strokeWidth={1.75} aria-hidden="true" />
              {t(upload.isPending ? "candidates.resume.upload.uploading" : "candidates.resume.upload.action")}
            </Button>
          </>
        ) : null}
      </div>
      {upload.isError ? (
        <p role="alert" className="text-destructive text-sm" data-testid="resume-upload-error">
          {t(uploadErrorKey(upload.error))}
        </p>
      ) : null}
      {keptChoice ? (
        <p role="status" className="text-muted-foreground text-sm" data-testid="resume-upload-kept-choice">
          {t("candidates.resume.upload.keptChoice")}
        </p>
      ) : null}
      {applicationId && canSelect ? (
        <ResumeChoice
          unit={unit}
          candidateId={candidateId}
          applicationId={applicationId}
          value={resumeDocumentId ?? null}
          onSelected={refresh}
        />
      ) : null}
      {others ? (
        <p className="text-muted-foreground text-sm" data-testid="resume-others">
          {t("candidates.resume.others")}
        </p>
      ) : null}
      {parses.isPending ? (
        <QueryLoading testId="resume-loading" label={t("candidates.resume.loading")} />
      ) : failed ? (
        <QueryError
          error={failed.error}
          testId="resume-error"
          message={t("candidates.resume.loadFailed")}
          retryLabel={t("candidates.resume.retry")}
          onRetry={() => void failed.refetch()}
        />
      ) : !newest || !read ? (
        <p className="bg-card text-muted-foreground rounded-md border p-4 text-sm" data-testid="resume-empty">
          {t(resumeDocumentId ? "candidates.resume.unread" : "candidates.resume.empty")}
        </p>
      ) : (
        <div className="bg-card flex flex-col gap-2 rounded-md border p-4" data-testid="resume-latest">
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <Badge variant="outline" data-testid="resume-status" data-status={newest.status} role="status">
              {t(`candidates.resume.status.${newest.status}`)}
            </Badge>
            {read.warning_codes.length > 0 ? (
              <span className="text-foreground inline-flex items-center gap-1" data-testid="resume-warning">
                <TriangleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-warning" />
                {t("candidates.resume.warnings.count", { count: read.warning_codes.length })}
              </span>
            ) : null}
            <time dateTime={newest.created_at} className="text-muted-foreground ms-auto font-mono text-xs tabular-nums">
              {formatDate(newest.created_at)}
            </time>
          </div>
          {newest.failure_code ? (
            <p className="text-sm" data-testid="resume-failure" data-code={newest.failure_code}>
              {t(`candidates.resume.failures.${newest.failure_code}`)}
            </p>
          ) : null}
          <div className="flex flex-wrap gap-2">
            <Button
              size="sm"
              variant="outline"
              onClick={() => setViewed({ parseId: read.id, open: true })}
              data-testid="resume-view"
            >
              <FileText size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("candidates.resume.view")}
            </Button>
            {canManage ? (
              <Button
                size="sm"
                variant="ghost"
                disabled={reparse.isPending || newest.status === "pending"}
                onClick={() => reparse.mutate(newest.document_id)}
                data-testid="resume-parse-again"
              >
                <RotateCw size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("candidates.resume.parseAgain")}
              </Button>
            ) : null}
          </div>
          {reparse.isError ? (
            <p role="alert" className="text-destructive text-sm" data-testid="resume-parse-again-error">
              {t(
                isApiError(reparse.error) && reparse.error.status === 422
                  ? "candidates.resume.parseAgainIneligible"
                  : "candidates.resume.parseAgainFailed",
              )}
            </p>
          ) : null}
        </div>
      )}
      {/* Not tied to the list: the viewer's own reads remove its content when access ends. */}
      {viewed ? (
        <ResumeViewer
          unit={unit}
          candidateId={candidateId}
          parseId={viewed.parseId}
          open={viewed.open}
          onOpenChange={(open) => setViewed({ ...viewed, open })}
        />
      ) : null}
    </section>
  );
}
