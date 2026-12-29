import { type ReactNode, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { ConfirmationOutcome, confirmationFailure } from "@/components/careers/confirmation-outcome";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { isApiError } from "@/lib/api-client";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import {
  type ApplicationConfirmation,
  confirmSubmission,
  type UnconfirmedSubmission,
  unconfirmedSubmissionsQueryOptions,
} from "@/lib/fast-apply";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { PORTAL_ME_QUERY_KEY } from "@/lib/portal";

import { MONO_CLASSES, useFormatDateTime } from "./portal-format";
import { PortalRow } from "./portal-section";

type Failure = "jobClosed" | "cap" | "gone" | "noticeChanged" | "talentPoolClosed" | "talentPoolCap" | "talentPoolGone";

type Result = { id: string; title: string } & (
  | { confirmation: ApplicationConfirmation; talentPool: boolean }
  | { failure: Failure }
);

/** Why a refused submission is over, or `undefined` when it still waits. */
export function settledFailure(error: unknown, talentPool: boolean): Failure | undefined {
  // A 404: the submission waited more than 48 hours and is gone.
  if (isApiError(error) && error.status === 404) return talentPool ? "talentPoolGone" : "gone";
  // A talent pool request is deleted when its consent notice changed.
  if (talentPool && isApiError(error) && error.type === "urn:talvoro:problem:notice-changed") return "noticeChanged";
  // A closed job or an archived unit deleted the submission; a full application never takes it.
  const failure = confirmationFailure(error);
  if (failure === "jobClosed") return talentPool ? "talentPoolClosed" : failure;
  if (failure === "cap") return talentPool ? "talentPoolCap" : failure;
  return undefined;
}

/**
 * The unconfirmed submissions of the session's email, the linked one first, each confirmed on its
 * own (spec §7.6). The outcome of each confirmation stays here after its entry leaves the list.
 */
export function ApplicationsToConfirm({
  sessionKey,
  organizationName,
  whenEmpty,
  children,
}: {
  sessionKey: string;
  organizationName?: string;
  /** What to show when nothing was confirmed here and nothing waits. */
  whenEmpty?: ReactNode;
  /** The heading above the list; left out with it. */
  children?: ReactNode;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [results, setResults] = useState<Result[]>([]);
  const list = useQuery(unconfirmedSubmissionsQueryOptions(sessionKey));

  if (list.isPending) {
    return <QueryLoading testId="to-confirm-loading" label={t("jobs.fastApply.toConfirm.loading")} />;
  }
  if (list.isError) {
    return (
      <QueryError
        error={list.error}
        testId="to-confirm-error"
        message={t("jobs.fastApply.toConfirm.loadFailed")}
        retryLabel={t("jobs.fastApply.toConfirm.retry")}
        onRetry={() => void list.refetch()}
      />
    );
  }

  const { linked_submission_id: linked } = list.data;
  // The list still holds a settled entry until its reload returns.
  const items = list.data.items.filter((item) => !results.some((result) => result.id === item.id));
  if (items.length === 0 && results.length === 0) return whenEmpty ?? null;
  // The spec's order: the linked one first, the others as the API sends them.
  const ordered = [...items].sort((a, b) => Number(b.id === linked) - Number(a.id === linked));

  return (
    <div className="grid gap-4" data-testid="to-confirm">
      {children}
      {results.map((result) => (
        <div
          key={result.id}
          className="bg-card grid gap-2 shadow-card rounded-xl border p-5"
          data-testid="to-confirm-result"
        >
          <p className="text-muted-foreground text-sm" {...USER_CONTENT}>
            {result.title}
          </p>
          {"confirmation" in result ? (
            <ConfirmationOutcome
              confirmation={result.confirmation}
              talentPool={result.talentPool}
              organizationName={organizationName ?? t("jobs.fastApply.toConfirm.theOrganization")}
            />
          ) : (
            <p role="alert" data-testid={`to-confirm-${result.failure}`}>
              {t(`jobs.fastApply.code.errors.${result.failure}`)}
            </p>
          )}
        </div>
      ))}
      {ordered.length === 0 ? (
        <p className="text-muted-foreground text-sm" data-testid="to-confirm-done">
          {t("jobs.fastApply.toConfirm.empty")}
        </p>
      ) : (
        <ul className="grid gap-4">
          {ordered.map((submission) => (
            <Submission
              key={submission.id}
              submission={submission}
              linked={submission.id === linked}
              onSettled={(result) => {
                if (result) setResults((current) => [...current, result]);
                void list.refetch();
                // In the portal, the consent cards below show what this confirmation changed.
                void queryClient.invalidateQueries({ queryKey: PORTAL_ME_QUERY_KEY });
              }}
            />
          ))}
        </ul>
      )}
    </div>
  );
}

function Submission({
  submission,
  linked,
  onSettled,
}: {
  submission: UnconfirmedSubmission;
  linked: boolean;
  /** `undefined` when nothing is known to have changed but the list may be out of date. */
  onSettled: (result?: Result) => void;
}) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const { id, job, document } = submission;
  // A submission without a job is a request to join the talent pool.
  const title = job?.title ?? t("jobs.fastApply.toConfirm.talentPool");
  // A confirmation whose answer was lost stays unknown, whatever a later offline attempt does.
  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  const confirm = useMutation({
    gcTime: 0,
    mutationFn: () => write(() => confirmSubmission(id)),
    onSuccess: (confirmation) => onSettled({ id, title, confirmation, talentPool: !job }),
    onError: (error) => {
      if (isNotSent(error)) return;
      const failure = settledFailure(error, !job);
      onSettled(failure ? { id, title, failure } : undefined);
    },
  });

  return (
    <li
      className="bg-card text-card-foreground grid gap-3 shadow-card rounded-xl border p-5"
      data-testid={`submission-${id}`}
    >
      <div className="grid gap-1">
        {linked ? (
          <p className="text-muted-foreground text-xs" data-testid="submission-linked">
            {t("jobs.fastApply.toConfirm.linked")}
          </p>
        ) : null}
        <h3 className="font-display text-base font-semibold tracking-tight break-words" {...USER_CONTENT}>
          {title}
        </h3>
      </div>
      <dl>
        <PortalRow label={t("jobs.fastApply.toConfirm.reference")} testId="submission-reference">
          <span className={MONO_CLASSES} {...USER_CONTENT}>
            {/* In the 4-4 form of the email and the receipt. */}
            {submission.reference.replace(/^(\w{4})(?=\w)/, "$1-")}
          </span>
        </PortalRow>
        <PortalRow label={t("jobs.fastApply.toConfirm.submitted")} testId="submission-submitted">
          <span className={MONO_CLASSES} {...USER_CONTENT}>
            {formatDateTime(submission.created_at)}
          </span>
        </PortalRow>
        <PortalRow label={t("jobs.fastApply.toConfirm.file")} testId="submission-file">
          {document.file_name ? (
            <bdi className="break-all" {...USER_CONTENT}>
              {document.file_name}
            </bdi>
          ) : (
            t("jobs.fastApply.toConfirm.noFile")
          )}
        </PortalRow>
        {submission.knockout_answers.length > 0 ? (
          <PortalRow label={t("jobs.fastApply.toConfirm.answers")} testId="submission-answers">
            <ul className="grid gap-1">
              {submission.knockout_answers.map(({ question, answer }) => (
                <li key={question}>
                  <span {...USER_CONTENT}>{question}</span> <strong>{t(`jobs.fastApply.answers.${answer}`)}</strong>
                </li>
              ))}
            </ul>
          </PortalRow>
        ) : null}
        <PortalRow label={t("jobs.fastApply.toConfirm.purposes")} testId="submission-purposes">
          {submission.pending_purposes.length > 0 ? (
            <ul className="grid gap-1">
              {submission.pending_purposes.map((purpose) => (
                <li key={purpose}>{t(`jobs.fastApply.purposes.${purpose}`)}</li>
              ))}
            </ul>
          ) : (
            t("jobs.fastApply.toConfirm.noPurposes")
          )}
        </PortalRow>
      </dl>
      {confirm.isError ? (
        <p role="alert" className="text-destructive text-sm" data-testid="submission-error">
          {t(
            isNotSent(confirm.error)
              ? "errors.notSent"
              : isCandidateWriteOutcomeUnknown(confirm.error)
                ? job
                  ? "jobs.fastApply.toConfirm.unconfirmed"
                  : "jobs.fastApply.toConfirm.unconfirmedTalentPool"
                : "jobs.fastApply.toConfirm.failed",
          )}
        </p>
      ) : null}
      <Button
        className="w-full sm:w-fit"
        disabled={confirm.isPending}
        data-testid={`submission-confirm-${id}`}
        onClick={() => confirm.mutate()}
      >
        {confirm.isPending
          ? t("jobs.fastApply.toConfirm.confirming")
          : t(job ? "jobs.fastApply.toConfirm.confirm" : "jobs.fastApply.toConfirm.confirmTalentPool")}
      </Button>
    </li>
  );
}
