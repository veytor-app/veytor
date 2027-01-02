import { useEffect, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";

import { zodResolver } from "@hookform/resolvers/zod";
import type { ParseKeys } from "i18next";
import { CircleAlert } from "lucide-react";
import { Controller, useForm, useWatch } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { z } from "zod";

import { useRequestLabels } from "@/components/candidates/candidate-labels";
import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { isApiError } from "@/lib/api-client";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import {
  createReviewRequest,
  isPortalSessionChanged,
  isReviewOutcomeUncertain,
  isSignedOutOfPortal,
  newIdempotencyKey,
  PORTAL_ME_QUERY_KEY,
  type PortalMe,
  REVIEW_KINDS,
  REVIEW_MESSAGE_MAX,
} from "@/lib/portal";
import { serverFieldErrors } from "@/lib/server-errors";

import { OlderEvaluationsControl, useOlderEvaluations } from "./older-evaluations";
import { MONO_CLASSES, USER_CONTENT, useFormatDateTime } from "./portal-format";
import { PortalMeGate } from "./portal-me-gate";
import { PortalBackLink, PortalPageHeader } from "./portal-section";
import { useLeavePortal } from "./use-leave-portal";

/** A locked field keeps its text at full contrast: the lock shows as a muted background, not as dimming. */
const LOCKED_CLASSES = "disabled:bg-muted disabled:opacity-100";

/** The evaluation select's value for a request about no evaluation in particular. */
const NO_EVALUATION = "none";

const reviewSchema = z.object({
  kind: z.enum(REVIEW_KINDS),
  evaluation: z.string(),
  message: z
    .string()
    .refine((value) => value.trim().length >= 1, {
      error: "privacy.review.validation.messageRequired" satisfies ParseKeys,
    })
    .refine((value) => [...value].length <= REVIEW_MESSAGE_MAX, {
      error: "privacy.review.validation.messageTooLong" satisfies ParseKeys,
    }),
});
type ReviewValues = z.infer<typeof reviewSchema>;

/** The submission as the API receives it, and the key that stores it once however often it is sent. */
type Submission = { fingerprint: string; key: string; body: ReviewBody };

type ReviewBody = Parameters<typeof createReviewRequest>[0];

/**
 * `/privacy/{organization_slug}/requests/new` (spec §7.5, §9 R3): a human review of an AI
 * evaluation, or a dispute of the data. The request changes nothing by itself: a person at the
 * organization reads it and answers, and the answer is read on the request's page.
 */
export function ReviewRequestPage() {
  const { organizationSlug } = useParams({ from: "/privacy/$organizationSlug/requests/new" });
  const { t } = useTranslation();
  return (
    <PortalMeGate organizationSlug={organizationSlug} testId="page-privacy-review" title={t("privacy.review.title")}>
      {(me) => <ReviewRequestForm organizationSlug={organizationSlug} me={me} />}
    </PortalMeGate>
  );
}

/**
 * The form keeps the session reference of the overview it opened with, for every attempt: a later
 * overview, from another sign-in, never replaces it. The API then refuses an attempt of a session
 * that changed (`portal-session-changed`), and the candidate starts again from a fresh overview.
 */
function ReviewRequestForm({ organizationSlug, me }: { organizationSlug: string; me: PortalMe }) {
  const { t, i18n } = useTranslation();
  const [sessionReference] = useState(me.session_reference);
  const labels = useRequestLabels();
  const formatDateTime = useFormatDateTime();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const leavePortal = useLeavePortal(organizationSlug);
  const submission = useRef<Submission | null>(null);
  // Set when a reply is lost and cleared only by leaving the page: the submission it holds is the
  // only one the form can send again.
  const [locked, setLocked] = useState(false);
  // The list is the one of the overview the form opened with, so a choice stays in it.
  const [opened] = useState({ latest: me.ai_evaluations, olderCursor: me.ai_evaluations_next_cursor ?? null });
  const older = useOlderEvaluations(sessionReference, opened.olderCursor);
  const evaluations = [...opened.latest, ...older.items];
  const evaluationSelect = useRef<HTMLButtonElement | null>(null);
  // The last page removes the button that had the focus: it goes to the list the page added to.
  useEffect(() => {
    if (older.loaded > 0 && !older.hasMore && document.activeElement === document.body) {
      evaluationSelect.current?.focus();
    }
  }, [older.loaded, older.hasMore]);
  const { evaluation: asked } = useSearch({ from: "/privacy/$organizationSlug/requests/new" });
  // An application's evaluation that the overview does not list is still offered, so it stays named.
  const unlisted = asked && !evaluations.some((evaluation) => evaluation.id === asked) ? asked : undefined;
  const form = useForm<ReviewValues>({
    resolver: zodResolver(reviewSchema),
    defaultValues: { kind: "human_review", evaluation: asked ?? NO_EVALUATION, message: "" },
  });
  const kind = useWatch({ control: form.control, name: "kind" });
  const mutation = useMutation({
    mutationFn: async (body: ReviewBody) => {
      // A locked form stays locked, with its message: the lock does not depend on this error.
      assertOnline();
      // The same submission keeps its key on every retry; a changed one is a new submission.
      const fingerprint = JSON.stringify(body);
      if (submission.current?.fingerprint !== fingerprint) {
        submission.current = { fingerprint, key: newIdempotencyKey(), body };
      }
      return createReviewRequest(submission.current.body, submission.current.key);
    },
    onSuccess: (request) => {
      void queryClient.invalidateQueries({ queryKey: PORTAL_ME_QUERY_KEY });
      void navigate({
        to: "/privacy/$organizationSlug/requests/$requestId",
        params: { organizationSlug, requestId: request.id },
        search: { sent: true },
      });
    },
    onError: (error) => {
      if (isNotSent(error)) {
        return;
      }
      if (isReviewOutcomeUncertain(error)) {
        setLocked(true);
      }
      // A session that ended or changed: forget the stale overview and the draft. The candidate
      // loads a fresh overview and starts a new request; nothing is sent again.
      if (isSignedOutOfPortal(error) || isPortalSessionChanged(error)) {
        leavePortal(isPortalSessionChanged(error) ? "session-changed" : "session-ended");
        return;
      }
      const issue = isApiError(error) ? serverFieldErrors(error, ["message"] as const)[0] : undefined;
      if (issue) {
        form.setError("message", {
          type: "server",
          message:
            issue.code === "message.too_long"
              ? "privacy.review.validation.messageTooLong"
              : "privacy.review.validation.messageRequired",
        });
        form.setFocus("message");
      }
    },
  });
  const { errors } = form.formState;
  // A lost answer: the request may exist. The form locks, so a second attempt is the same
  // submission, and the candidate can check their requests for the outcome first.
  const unconfirmed = locked;
  const frozen = locked || mutation.isPending;
  const refused = mutation.isError && !locked && !errors.message;
  const submit = (values: ReviewValues) =>
    mutation.mutate({
      session_reference: sessionReference,
      kind: values.kind,
      message: values.message,
      ai_audit_entry_id:
        values.kind === "human_review" && values.evaluation !== NO_EVALUATION ? values.evaluation : null,
    });

  return (
    <section
      data-testid="privacy-review"
      aria-labelledby="privacy-review-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalBackLink organizationSlug={organizationSlug} testId="privacy-review-back" />
      <PortalPageHeader
        id="privacy-review-title"
        title={t("privacy.review.title")}
        description={t("privacy.review.description")}
      />
      <form
        noValidate
        onSubmit={form.handleSubmit(submit)}
        data-testid="privacy-review-form"
        data-locked={unconfirmed ? "true" : undefined}
        className="bg-card text-card-foreground flex flex-col gap-5 shadow-card rounded-xl border p-5"
      >
        <fieldset disabled={frozen} className="flex min-w-0 flex-col gap-5">
          <FieldShell
            testId="review-kind"
            label={t("privacy.review.kindLabel")}
            hint={t(`privacy.review.kindHints.${kind}`)}
          >
            {(control) => (
              <Controller
                control={form.control}
                name="kind"
                render={({ field }) => (
                  <Select value={field.value} onValueChange={field.onChange} disabled={frozen}>
                    <SelectTrigger
                      {...control}
                      ref={field.ref}
                      className={`w-full ${LOCKED_CLASSES}`}
                      data-testid="field-review-kind"
                    >
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent position="popper">
                      {REVIEW_KINDS.map((option) => (
                        <SelectItem key={option} value={option} data-testid={`review-kind-option-${option}`}>
                          {labels.kind(option)}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )}
              />
            )}
          </FieldShell>
          {kind === "human_review" && (evaluations.length > 0 || unlisted) ? (
            <FieldShell
              testId="review-evaluation"
              label={t("privacy.review.evaluationLabel")}
              hint={t("privacy.review.evaluationHint")}
            >
              {(control) => (
                <Controller
                  control={form.control}
                  name="evaluation"
                  render={({ field }) => (
                    <Select value={field.value} onValueChange={field.onChange} disabled={frozen}>
                      <SelectTrigger
                        {...control}
                        ref={(element) => {
                          field.ref(element);
                          evaluationSelect.current = element;
                        }}
                        className={`w-full ${LOCKED_CLASSES}`}
                        data-testid="field-review-evaluation"
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent position="popper">
                        <SelectItem value={NO_EVALUATION} data-testid="review-evaluation-option-none">
                          {t("privacy.review.anyEvaluation")}
                        </SelectItem>
                        {unlisted ? (
                          <SelectItem value={unlisted} data-testid={`review-evaluation-option-${unlisted}`}>
                            {t("privacy.review.applicationEvaluation")}
                          </SelectItem>
                        ) : null}
                        {evaluations.map((evaluation) => (
                          <SelectItem
                            key={evaluation.id}
                            value={evaluation.id}
                            data-testid={`review-evaluation-option-${evaluation.id}`}
                          >
                            {"recipient_unverified" in evaluation
                              ? t("privacy.review.unverifiedRecipient")
                              : t(`privacy.purposes.${evaluation.purpose}.title`)}{" "}
                            <span className={MONO_CLASSES} {...USER_CONTENT}>
                              {formatDateTime(evaluation.occurred_at)}
                            </span>
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  )}
                />
              )}
            </FieldShell>
          ) : null}
          {kind === "human_review" && opened.olderCursor ? <OlderEvaluationsControl older={older} /> : null}
          {kind === "human_review" && evaluations.length === 0 && !unlisted ? (
            <p className="text-muted-foreground text-sm" data-testid="privacy-review-no-evaluations">
              {t("privacy.review.noEvaluations")}
            </p>
          ) : null}
          <FieldShell
            testId="review-message"
            label={t("privacy.review.messageLabel")}
            hint={t("privacy.review.messageHint", {
              max: new Intl.NumberFormat(i18n.language).format(REVIEW_MESSAGE_MAX),
            })}
            error={errors.message?.message ? t(errors.message.message as ParseKeys) : undefined}
          >
            {(control) => (
              <Textarea
                {...control}
                rows={6}
                className={LOCKED_CLASSES}
                data-testid="field-review-message"
                {...form.register("message")}
              />
            )}
          </FieldShell>
        </fieldset>
        <div role="alert" aria-live="assertive">
          {unconfirmed || refused ? (
            <p
              data-testid="privacy-review-error"
              className="text-destructive flex items-start gap-2 text-sm font-medium"
            >
              <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
              {unconfirmed
                ? t("privacy.review.unconfirmed")
                : isNotSent(mutation.error)
                  ? t("errors.notSent")
                  : t("privacy.review.failed")}
            </p>
          ) : null}
        </div>
        <div className="flex flex-wrap items-center justify-between gap-3">
          {unconfirmed ? (
            <Link
              to="/privacy/$organizationSlug"
              params={{ organizationSlug }}
              data-testid="privacy-review-unconfirmed-check"
              onClick={() => void queryClient.resetQueries({ queryKey: PORTAL_ME_QUERY_KEY })}
              className="text-foreground focus-visible:ring-ring/50 w-fit rounded-sm text-sm font-medium underline underline-offset-4 outline-hidden focus-visible:ring-[3px]"
            >
              {t("privacy.review.checkRequests")}
            </Link>
          ) : (
            <span />
          )}
          <Button
            type={unconfirmed ? "button" : "submit"}
            variant={unconfirmed ? "outline" : "default"}
            disabled={mutation.isPending}
            data-testid="privacy-review-submit"
            onClick={
              unconfirmed
                ? () => {
                    if (submission.current) mutation.mutate(submission.current.body);
                  }
                : undefined
            }
          >
            {mutation.isPending
              ? t("privacy.review.submitting")
              : unconfirmed
                ? t("privacy.review.sendAgain")
                : t("privacy.review.submit")}
          </Button>
        </div>
      </form>
    </section>
  );
}
