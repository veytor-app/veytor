import { type FormEvent, type ReactNode, useState } from "react";

import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "@/components/privacy/portal-format";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isApiError } from "@/lib/api-client";
import {
  type Candidate,
  candidateQueryOptions,
  candidateWriteMutationKey,
  isCandidateWriteOutcomeUnknown,
  recordPrivacyNotice,
} from "@/lib/candidates";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";

const METHODS = ["in_person", "phone_call", "letter", "other"] as const;
const STATUSES = ["pending", "sent", "ambiguous", "undelivered", "recorded"] as const;
const REASONS = ["no_address", "channel_unavailable"] as const;
const RECORD_FIELDS = ["received_via", "given_on"] as const;

type NoticeCandidate = Candidate | Pick<Candidate, "id" | "business_unit_id" | "privacy_notice">;
export function CandidateNotice({
  candidate,
  canManage,
  onRecord,
}: {
  candidate: NoticeCandidate;
  canManage: boolean;
  onRecord?: () => void;
}) {
  const { t, i18n } = useTranslation();
  const formatDate = useFormatDate();
  const [open, setOpen] = useState(false);
  const writing =
    useIsMutating({ mutationKey: candidateWriteMutationKey(candidate.business_unit_id, candidate.id) }) > 0;
  const notice = candidate.privacy_notice;
  if (!notice) return null;

  const status = STATUSES.find((value) => value === notice.status);
  const owed = status === "pending" || status === "ambiguous" || status === "undelivered";
  const reason = REASONS.find((value) => value === notice.outcome);
  const method = METHODS.find((value) => value === notice.outcome);

  return (
    <div
      className={`flex flex-col gap-2 rounded-md border p-3 text-sm ${notice.overdue ? "border-destructive bg-card" : owed ? "bg-warning-subtle" : "bg-card"}`}
      data-testid="candidate-notice"
    >
      <p
        data-testid="candidate-notice-status"
        className={notice.overdue ? "text-destructive font-medium" : "font-medium"}
      >
        {status ? t(`candidates.notice.statuses.${status}`) : t("candidates.notice.title")}
      </p>
      {status === "undelivered" && reason ? (
        <p data-testid="candidate-notice-reason">{t(`candidates.notice.reasons.${reason}`)}</p>
      ) : null}
      {owed && notice.due_at ? (
        <p data-testid="candidate-notice-due" className={notice.overdue ? "text-destructive" : "text-muted-foreground"}>
          {notice.overdue ? t("candidates.notice.overdue") : t("candidates.notice.due")}{" "}
          <time className={MONO_CLASSES} dateTime={notice.due_at} {...USER_CONTENT}>
            {formatDate(notice.due_at)}
          </time>
        </p>
      ) : null}
      {status === "recorded" && method ? (
        <p data-testid="candidate-notice-method">{t(`candidates.notice.methods.${method}`)}</p>
      ) : null}
      {notice.at && (status === "recorded" || status === "sent") ? (
        <time data-testid="candidate-notice-date" className={MONO_CLASSES} dateTime={notice.at} {...USER_CONTENT}>
          {status === "recorded"
            ? new Intl.DateTimeFormat(i18n.language, { dateStyle: "medium", timeZone: "UTC" }).format(
                new Date(notice.at),
              )
            : formatDate(notice.at)}
        </time>
      ) : null}
      {owed && canManage ? (
        <Button
          size="sm"
          variant="outline"
          className="self-start"
          disabled={writing}
          data-testid="candidate-notice-record"
          onClick={onRecord ?? (() => setOpen(true))}
        >
          {t("candidates.notice.record")}
        </Button>
      ) : null}
      {open && canManage && <RecordNoticeDialog candidate={candidate} onClose={() => setOpen(false)} />}
    </div>
  );
}

export function RecordNoticeDialog({
  candidate,
  onClose,
  onRefresh,
  refreshError,
}: {
  candidate: NoticeCandidate;
  onClose: () => void;
  onRefresh?: () => Promise<void>;
  refreshError?: ReactNode;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const [method, setMethod] = useState("");
  const [date, setDate] = useState(() => new Date().toISOString().slice(0, 10));
  const [submitted, setSubmitted] = useState(false);
  // Prospect rows omit the creation date used by the recording form.
  const detail = useQuery({
    ...candidateQueryOptions(candidate.business_unit_id, candidate.id),
    enabled: !("created_at" in candidate),
  });
  const full = "created_at" in candidate ? candidate : detail.data;
  const loading = !("created_at" in candidate) && detail.isFetching;
  const failed = !("created_at" in candidate) && detail.isError;
  const mutation = useMutation({
    mutationKey: candidateWriteMutationKey(candidate.business_unit_id, candidate.id),
    mutationFn: async (record: Candidate) => {
      assertOnline();
      return recordPrivacyNotice(queryClient, record, { received_via: method, given_on: date });
    },
    onSuccess: onClose,
    onSettled: onRefresh,
  });
  const outcomeUnknown = isCandidateWriteOutcomeUnknown(mutation.error);
  const allowed =
    full &&
    !full.anonymized_at &&
    full.masked_fields.length === 0 &&
    STATUSES.some(
      (status) => status === full.privacy_notice?.status && ["pending", "ambiguous", "undelivered"].includes(status),
    );
  const today = new Date().toISOString().slice(0, 10);
  const createdOn = full?.created_at.slice(0, 10);
  const locked = mutation.isPending || outcomeUnknown || !allowed || loading || failed;
  const status = STATUSES.find((value) => value === full?.privacy_notice?.status);
  const fieldErrors = isApiError(mutation.error) ? serverFieldErrors(mutation.error, RECORD_FIELDS) : [];
  const dateInvalid = !date || !createdOn || date < createdOn || date > today;
  const fieldError = (name: (typeof RECORD_FIELDS)[number]) => {
    const error = fieldErrors.find(({ field }) => field === name);
    return error ? t(fieldErrorKey(i18n, error.code)) : undefined;
  };

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setSubmitted(true);
    if (method && !dateInvalid && !locked && full) mutation.mutate(full);
  }

  return (
    <Dialog
      open
      onOpenChange={(visible) => {
        if (!visible && !mutation.isPending) onClose();
      }}
    >
      <DialogContent
        data-testid="candidate-notice-dialog"
        className="top-1/2 max-h-[calc(100dvh-2rem)] -translate-y-1/2 overflow-y-auto"
      >
        {full && (mutation.isPending || outcomeUnknown || (allowed && !failed && !loading)) ? (
          <form noValidate onSubmit={submit} className="flex flex-col gap-4 p-6">
            <div className="flex flex-col gap-1">
              <DialogTitle>{t("candidates.notice.record")}</DialogTitle>
              <DialogDescription>{t("candidates.notice.recordDescription")}</DialogDescription>
            </div>
            <FieldShell
              testId="candidate-notice-method"
              label={t("candidates.notice.method")}
              error={submitted && !method ? t("errors.fields.received_via.invalid") : fieldError("received_via")}
            >
              {(control) => (
                <Select value={method} onValueChange={setMethod} disabled={locked}>
                  <SelectTrigger {...control} className="w-full" data-testid="field-candidate-notice-method">
                    <SelectValue placeholder={t("candidates.notice.selectMethod")} />
                  </SelectTrigger>
                  <SelectContent position="popper">
                    {METHODS.map((value) => (
                      <SelectItem key={value} value={value} data-testid={`candidate-notice-method-${value}`}>
                        {t(`candidates.notice.methods.${value}`)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            </FieldShell>
            <FieldShell
              testId="candidate-notice-date"
              label={t("candidates.notice.date")}
              error={submitted && dateInvalid ? t("errors.fields.given_on.out_of_range") : fieldError("given_on")}
            >
              {(control) => (
                <Input
                  {...control}
                  type="date"
                  disabled={locked}
                  value={date}
                  min={createdOn}
                  max={today}
                  onChange={(event) => setDate(event.target.value)}
                  data-testid="field-candidate-notice-date"
                />
              )}
            </FieldShell>
            {outcomeUnknown && (
              <p role="status" data-testid="candidate-notice-recovery-status">
                {loading
                  ? t("sourcing.loading")
                  : failed || !status
                    ? t("sourcing.loadFailed")
                    : t(`candidates.notice.statuses.${status}`)}
              </p>
            )}
            {mutation.isError && !fieldErrors.length ? (
              <p role="alert" className="text-destructive text-sm" data-testid="candidate-notice-error">
                {t(
                  outcomeUnknown
                    ? "candidates.writeOutcomeUnknown"
                    : isNotSent(mutation.error)
                      ? "errors.notSent"
                      : "candidates.notice.failed",
                )}
              </p>
            ) : null}
            {refreshError}
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                variant="outline"
                disabled={mutation.isPending}
                onClick={onClose}
                data-testid="candidate-notice-cancel"
              >
                {t("candidates.create.cancel")}
              </Button>
              <Button type="submit" disabled={locked} data-testid="candidate-notice-submit">
                {mutation.isPending ? t("candidates.edit.saving") : t("candidates.notice.save")}
              </Button>
            </div>
          </form>
        ) : (
          <div className="grid gap-3 p-6">
            <DialogTitle>{t("candidates.notice.record")}</DialogTitle>
            <DialogDescription>{t(loading ? "sourcing.loading" : "candidates.notice.failed")}</DialogDescription>
            <Button
              onClick={() => {
                void onRefresh?.();
                onClose();
              }}
              data-testid="candidate-notice-cancel"
            >
              {t("candidates.create.cancel")}
            </Button>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}
