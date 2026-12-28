import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { Check, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MONO_CLASSES, USER_CONTENT } from "@/components/privacy/portal-format";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import { CANDIDATES_QUERY_KEY } from "@/lib/candidates";
import type { CandidateDocument } from "@/lib/fast-apply";
import { onlineWrites } from "@/lib/not-sent";
import { pipelineKey } from "@/lib/pipeline/api";
import { resumeKey, reviewDocumentMutation, reviewErrorKey } from "@/lib/resume-matching";

/**
 * A document that waits for a person (resume matching spec §7.4): where it came from, what vouches
 * for its sender, the job its message asked for, and the decision.
 */
export function DocumentReview({
  unit,
  candidate,
  document,
  canReview,
  canCreateApplications,
  onDecided,
  onAlreadyDecided,
}: {
  unit: string;
  candidate: string;
  document: CandidateDocument;
  canReview: boolean;
  canCreateApplications: boolean;
  onDecided: () => void;
  /** Somebody else decided first. The list's next read removes this card, so the list says it. */
  onAlreadyDecided: () => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [confirming, setConfirming] = useState(false);
  // The list and the applications are under the pipeline key.
  const refresh = () =>
    Promise.all([
      client.invalidateQueries({ queryKey: pipelineKey(unit) }),
      client.invalidateQueries({ queryKey: resumeKey(unit, candidate) }),
      client.invalidateQueries({ queryKey: [...CANDIDATES_QUERY_KEY, unit] }),
    ]);
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const review = useMutation({
    ...reviewDocumentMutation(unit, candidate, document.id, write),
    onSuccess: onDecided,
    onError: (error) => {
      if (reviewErrorKey(error) === "candidates.documentReview.alreadyReviewed") onAlreadyDecided();
    },
    // A refusal can mean that the list is out of date, so both outcomes read it again.
    onSettled: refresh,
  });
  // Closed only once the request settled: the dialog gives focus back to the Reject button, which is
  // disabled while the request runs.
  const reject = () => review.mutate("reject", { onSettled: () => setConfirming(false) });
  const { sender_authentication: authentication, posted_by: poster, requested_job: job } = document;
  const mayAccept = !job || canCreateApplications;
  const testId = `document-review-${document.id}`;

  return (
    <div className="grid w-full gap-3 rounded-md border p-3" data-testid={testId}>
      <Badge variant="outline" className="border-warning justify-self-start">
        {t("candidates.documentReview.waiting")}
      </Badge>
      <dl className="grid gap-2 sm:grid-cols-2">
        <Fact label={t("candidates.documentReview.channel")} testId={`${testId}-channel`}>
          {t(`candidates.documentReview.channels.${document.channel}`)}
        </Fact>
        {poster ? (
          <Fact label={t("candidates.documentReview.postedBy")} testId={`${testId}-poster`}>
            {t(`candidates.documentReview.posters.${poster.kind}`)}{" "}
            <span className={MONO_CLASSES} {...USER_CONTENT}>
              {poster.id.slice(-8)}
            </span>
          </Fact>
        ) : null}
        {document.channel === "inbound_email" ? (
          <Fact label={t("candidates.documentReview.sender")} testId={`${testId}-sender`}>
            {authentication ? (
              <>
                {t("candidates.documentReview.authenticated")}{" "}
                <span className={`${MONO_CLASSES} wrap-anywhere`} {...USER_CONTENT}>
                  {[authentication.header_from_domain, authentication.authserv_id].filter(Boolean).join(" · ")}
                </span>
              </>
            ) : (
              t("candidates.documentReview.notAuthenticated")
            )}
          </Fact>
        ) : null}
        {job ? (
          <Fact label={t("candidates.documentReview.job")} testId={`${testId}-job`}>
            <bdi {...USER_CONTENT}>{job.title}</bdi>
          </Fact>
        ) : null}
      </dl>
      {canReview ? (
        <>
          {job ? (
            <p className="text-muted-foreground text-sm" data-testid={`${testId}-effect`}>
              {t(
                mayAccept
                  ? "candidates.documentReview.createsApplication"
                  : "candidates.documentReview.needsApplications",
              )}
            </p>
          ) : null}
          <div className="flex flex-wrap gap-2">
            {mayAccept ? (
              <Button
                type="button"
                size="sm"
                disabled={review.isPending}
                onClick={() => review.mutate("accept")}
                data-testid={`${testId}-accept`}
              >
                <Check size={16} strokeWidth={1.75} aria-hidden="true" />
                {t(job ? "candidates.documentReview.acceptAndApply" : "candidates.documentReview.accept")}
              </Button>
            ) : null}
            <AlertDialog open={confirming} onOpenChange={(open) => !review.isPending && setConfirming(open)}>
              <AlertDialogTrigger asChild>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={review.isPending}
                  data-testid={`${testId}-reject`}
                >
                  <X size={16} strokeWidth={1.75} aria-hidden="true" />
                  {t("candidates.documentReview.reject")}
                </Button>
              </AlertDialogTrigger>
              <AlertDialogContent data-testid={`${testId}-confirm`}>
                <AlertDialogHeader>
                  <AlertDialogTitle>{t("candidates.documentReview.rejectDialog.title")}</AlertDialogTitle>
                  <AlertDialogDescription>
                    {t("candidates.documentReview.rejectDialog.description")}
                  </AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                  <AlertDialogCancel disabled={review.isPending} data-testid={`${testId}-cancel`}>
                    {t("candidates.documentReview.rejectDialog.cancel")}
                  </AlertDialogCancel>
                  <Button
                    type="button"
                    variant="destructive"
                    disabled={review.isPending}
                    onClick={reject}
                    data-testid={`${testId}-confirm-reject`}
                  >
                    {t("candidates.documentReview.rejectDialog.confirm")}
                  </Button>
                </AlertDialogFooter>
              </AlertDialogContent>
            </AlertDialog>
          </div>
        </>
      ) : null}
      {review.isError ? (
        <p role="alert" className="text-destructive text-sm" data-testid={`${testId}-error`}>
          {t(reviewErrorKey(review.error))}
        </p>
      ) : null}
    </div>
  );
}

function Fact({ label, testId, children }: { label: string; testId: string; children: React.ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-0.5" data-testid={testId}>
      <dt className="text-muted-foreground text-xs">{label}</dt>
      <dd className="break-words">{children}</dd>
    </div>
  );
}
