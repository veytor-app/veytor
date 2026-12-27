import { useEffect, useRef, useState } from "react";

import { useMutation, useQuery } from "@tanstack/react-query";

import { Download } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { hasUnitPermission, useMe } from "@/lib/access";
import { candidateDocumentsQueryOptions, documentDownloadMutation } from "@/lib/fast-apply";

import { DocumentReview } from "./document-review";

export function DocumentDownload({
  unit,
  candidate,
  document: documentId,
}: {
  unit: string;
  candidate: string;
  document: string;
}) {
  const { t } = useTranslation();
  const download = useMutation({
    ...documentDownloadMutation(unit, candidate, documentId),
    onSuccess: ({ url }) => {
      const link = document.createElement("a");
      link.href = url;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      link.click();
    },
  });
  return (
    <span className="inline-flex flex-wrap items-center gap-2">
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={download.isPending}
        onClick={() => download.mutate()}
        data-testid={`document-download-${documentId}`}
      >
        <Download size={16} strokeWidth={1.75} aria-hidden="true" />
        {t("jobs.fastApply.documents.download")}
      </Button>
      {download.isError && (
        <span role="alert" className="text-destructive text-sm" data-testid={`document-error-${documentId}`}>
          {t("jobs.fastApply.documents.downloadFailed")}
        </span>
      )}
    </span>
  );
}

/** The uploaded name, or the generic label for a document without one or with a masked one. */
export function DocumentName({ name }: { name: string | null }) {
  const { t } = useTranslation();
  return (
    <span className="min-w-0 font-medium break-all">
      {name === null ? t("jobs.fastApply.documents.resume") : <bdi {...USER_CONTENT}>{name}</bdi>}
    </span>
  );
}

export function CandidateDocumentsSection({ unit, candidate }: { unit: string; candidate: string }) {
  const me = useMe();
  if (!hasUnitPermission(me, unit, "candidates.read")) return null;
  return <CandidateDocuments unit={unit} candidate={candidate} />;
}

function CandidateDocuments({ unit, candidate }: { unit: string; candidate: string }) {
  const { t } = useTranslation();
  const format = useFormatDate();
  const me = useMe();
  const canReview = hasUnitPermission(me, unit, "candidates.manage");
  const canCreateApplications = hasUnitPermission(me, unit, "applications.manage");
  const documents = useQuery(candidateDocumentsQueryOptions(unit, candidate));
  // A decision removes its buttons, so focus moves to the section's heading once they are gone.
  const heading = useRef<HTMLHeadingElement>(null);
  const [decided, setDecided] = useState<string | null>(null);
  /** The document somebody else decided first. */
  const [decidedElsewhere, setDecidedElsewhere] = useState<string | null>(null);
  const waiting = documents.data?.items.some(
    ({ id, review_status }) => id === decided && review_status === "pending_review",
  );
  useEffect(() => {
    if (decided === null || waiting) return;
    heading.current?.focus();
    setDecided(null);
  }, [decided, waiting]);
  return (
    <section className="bg-card grid gap-3 shadow-card rounded-xl border p-5" data-testid="candidate-documents">
      <h2
        ref={heading}
        tabIndex={-1}
        className="font-display focus-visible:ring-ring rounded-sm text-xl font-bold outline-none focus-visible:ring-2"
        data-testid="candidate-documents-title"
      >
        {t("jobs.fastApply.documents.title")}
      </h2>
      {/* Until its card goes, the card itself says it. */}
      {decidedElsewhere !== null &&
        !documents.data?.items.some(
          ({ id, review_status }) => id === decidedElsewhere && review_status === "pending_review",
        ) && (
          <p role="alert" className="text-destructive text-sm" data-testid="candidate-documents-already-reviewed">
            {t("candidates.documentReview.alreadyReviewed")}
          </p>
        )}
      {documents.isPending && (
        <QueryLoading testId="candidate-documents-loading" label={t("jobs.fastApply.documents.loading")} />
      )}
      {documents.isError && (
        <QueryError
          error={documents.error}
          testId="candidate-documents-error"
          message={t("jobs.fastApply.documents.loadFailed")}
          retryLabel={t("candidates.retry")}
          onRetry={() => void documents.refetch()}
        />
      )}
      {documents.data &&
        (documents.data.items.length === 0 ? (
          <p className="text-muted-foreground text-sm">{t("jobs.fastApply.documents.empty")}</p>
        ) : (
          <ul className="divide-y border-t">
            {documents.data.items.map((item) => (
              <li
                key={item.id}
                className="flex flex-wrap items-center justify-between gap-2 py-2 text-sm"
                data-testid={`candidate-document-${item.id}`}
              >
                <span className="grid min-w-0 gap-0.5">
                  <DocumentName name={item.file_name} />
                  <time className={`text-muted-foreground ${MONO_CLASSES}`} dateTime={item.created_at}>
                    {format(item.created_at)}
                  </time>
                </span>
                {item.can_download && <DocumentDownload unit={unit} candidate={candidate} document={item.id} />}
                {item.review_status === "pending_review" && (
                  <DocumentReview
                    unit={unit}
                    candidate={candidate}
                    document={item}
                    canReview={canReview}
                    canCreateApplications={canCreateApplications}
                    onDecided={() => {
                      setDecidedElsewhere(null);
                      setDecided(item.id);
                    }}
                    onAlreadyDecided={() => {
                      setDecidedElsewhere(item.id);
                      // The card goes with the next read, so focus moves as after a decision.
                      setDecided(item.id);
                    }}
                  />
                )}
              </li>
            ))}
          </ul>
        ))}
    </section>
  );
}
