import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import { type Job, setJobValidThrough } from "@/lib/jobs/api";
import { validThroughDay, validThroughOf } from "@/lib/jobs/valid-through";
import { isNotSent, onlineWrites } from "@/lib/not-sent";

import { EditorSection } from "./form-controls";

/** The one field of an open job that stays editable, so that a posting can be extended. */
export function JobValidThrough({ businessUnitId, job }: { businessUnitId: string; job: Job }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const stored = validThroughDay(job.valid_through);
  // `null` while untouched, so the field follows the job.
  const [edited, setEdited] = useState<string | null>(null);
  const day = edited ?? stored;
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationFn: (value: string) =>
      write(() => setJobValidThrough(queryClient, businessUnitId, job.id, validThroughOf(value))),
    onSuccess: () => setEdited(null),
  });
  const failure = isNotSent(mutation.error)
    ? t("errors.notSent")
    : isWriteOutcomeUnknown(mutation.error)
      ? t("jobs.validThrough.unconfirmed")
      : t("jobs.validThrough.failed");
  return (
    <EditorSection testId="job-section-posting" title={t("jobs.validThrough.title")}>
      <form
        className="flex flex-col items-start gap-3"
        onSubmit={(event) => {
          event.preventDefault();
          mutation.mutate(day);
        }}
      >
        <FieldShell testId="job-valid-through" label={t("jobs.validThrough.label")} hint={t("jobs.validThrough.hint")}>
          {(props) => (
            <Input
              {...props}
              type="date"
              className="w-full sm:w-56"
              data-testid="field-job-valid-through"
              value={day}
              onChange={(event) => {
                mutation.reset();
                setEdited(event.target.value);
              }}
            />
          )}
        </FieldShell>
        <Button type="submit" disabled={mutation.isPending || day === stored} data-testid="job-valid-through-save">
          {mutation.isPending ? t("jobs.editor.saving") : t("jobs.validThrough.save")}
        </Button>
        {mutation.isError && (
          <p role="alert" data-testid="job-valid-through-error" className="text-destructive text-sm font-medium">
            {failure}
          </p>
        )}
        {mutation.isSuccess && (
          <p role="status" data-testid="job-valid-through-saved" className="text-muted-foreground text-sm">
            {t("jobs.editor.saved")}
          </p>
        )}
      </form>
    </EditorSection>
  );
}
