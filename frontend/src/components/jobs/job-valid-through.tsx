import { type FormEvent, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { CircleAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import {
  LeaveDialog,
  type UnitSwitch,
  type UnsavedInUnit,
  useLeaveGuard,
  useReportUnsaved,
} from "@/components/shell/leave-guard";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { JOB_STATE_CONFLICT_TYPE, type Job, jobFieldErrors, setJobValidThrough } from "@/lib/jobs/api";
import { onlineWrites } from "@/lib/not-sent";
import { fieldErrorKey } from "@/lib/server-errors";

import { EditorSection, useErrorText } from "./form-controls";
import { validThroughDay, validThroughInstant } from "./job-form";

/** `valid_through` of an open job (career builder spec §5.2), so that a posting can be extended. */
export function JobValidThrough({
  businessUnitId,
  job,
  open,
  onRefused,
  onUnsavedChange,
  unitSwitch,
}: {
  businessUnitId: string;
  job: Job;
  /** `false` once the job is read as no longer open: only the refusal of the save stays. */
  open: boolean;
  onRefused: () => void;
  onUnsavedChange: (unsaved: UnsavedInUnit | null) => void;
  unitSwitch: UnitSwitch | null;
}) {
  const { t, i18n } = useTranslation();
  const errorText = useErrorText();
  const queryClient = useQueryClient();
  // What the person typed, or `null` while the field follows the job.
  const [typed, setTyped] = useState<string | null>(null);
  const stored = validThroughDay(job.valid_through);
  const value = typed ?? stored;
  const dirty = open && typed !== null && typed !== stored;
  // A half-typed or impossible day reads as `""`, which would clear the stored one.
  const [badDate, setBadDate] = useState(false);
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationFn: (day: string) =>
      write(() => setJobValidThrough(queryClient, businessUnitId, job.id, validThroughInstant(day))),
    onSuccess: () => setTyped(null),
    onError: (error) => {
      if (isApiError(error) && error.type === JOB_STATE_CONFLICT_TYPE) onRefused();
    },
  });
  const { blocker: leaving, openedBy } = useLeaveGuard(dirty);
  useReportUnsaved(dirty, businessUnitId, openedBy, onUnsavedChange);

  const fieldError = mutation.isError && isApiError(mutation.error) ? jobFieldErrors(mutation.error)[0] : undefined;
  const generalError = (() => {
    if (!mutation.isError || fieldError) return null;
    const { error } = mutation;
    if (isApiError(error) && error.type === JOB_STATE_CONFLICT_TYPE) return t("jobs.validThrough.conflict");
    if (isWriteOutcomeUnknown(error)) return t("jobs.editor.errors.unconfirmed");
    return t("jobs.editor.errors.failed");
  })();

  const onSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!dirty || mutation.isPending) return;
    if (event.currentTarget.querySelector("input")?.validity.badInput) {
      mutation.reset();
      setBadDate(true);
      return;
    }
    // Emptying the rest of a half-typed day fires no `onChange`: its value was `""` already.
    setBadDate(false);
    mutation.mutate(value);
  };

  const errorKey = badDate ? "jobs.editor.validation.dateInvalid" : fieldError && fieldErrorKey(i18n, fieldError.code);

  return (
    <EditorSection testId="job-valid-through" title={t("jobs.validThrough.title")}>
      {open ? (
        <form noValidate onSubmit={onSubmit} className="flex flex-col gap-3" data-testid="job-valid-through-form">
          <FieldShell
            testId="job-valid-through"
            label={t("jobs.editor.fields.validThrough")}
            hint={t("jobs.editor.fields.validThroughHint")}
            error={errorText(errorKey)}
          >
            {(props) => (
              <Input
                {...props}
                type="date"
                className="tabular-nums sm:w-56"
                data-testid="field-job-valid-through"
                value={value}
                // An edit during a save would be replaced by its answer.
                readOnly={mutation.isPending}
                onChange={(event) => {
                  setBadDate(false);
                  mutation.reset();
                  setTyped(event.target.value);
                }}
              />
            )}
          </FieldShell>
          <div className="flex flex-wrap items-center gap-3">
            <Button type="submit" disabled={!dirty || mutation.isPending} data-testid="job-valid-through-save">
              {mutation.isPending ? t("jobs.editor.saving") : t("jobs.validThrough.save")}
            </Button>
            {mutation.isSuccess && !dirty ? (
              <p role="status" data-testid="job-valid-through-status" className="text-muted-foreground text-sm">
                {t("jobs.editor.saved")}
              </p>
            ) : null}
            {generalError ? (
              <p
                role="alert"
                data-testid="job-valid-through-error"
                className="text-destructive flex items-start gap-2 text-sm font-medium"
              >
                <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
                {generalError}
              </p>
            ) : null}
          </div>
        </form>
      ) : (
        <p
          role="alert"
          data-testid="job-valid-through-error"
          className="text-destructive flex items-start gap-2 text-sm font-medium"
        >
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
          {t("jobs.validThrough.conflict")}
        </p>
      )}
      <LeaveDialog
        open={leaving.status === "blocked" || !!unitSwitch}
        onStay={() => {
          leaving.reset?.();
          unitSwitch?.stay();
        }}
        onLeave={() => (leaving.status === "blocked" ? leaving.proceed?.() : unitSwitch?.leave())}
        title={t("jobs.editor.leave.title")}
        description={t("jobs.editor.leave.description")}
        stayLabel={t("jobs.editor.leave.stay")}
        leaveLabel={t("jobs.editor.leave.confirm")}
        testId="job-leave"
      />
    </EditorSection>
  );
}
