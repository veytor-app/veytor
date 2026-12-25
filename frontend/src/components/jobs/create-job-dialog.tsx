import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { zodResolver } from "@hookform/resolvers/zod";
import type { ParseKeys } from "i18next";
import { CircleAlert } from "lucide-react";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { z } from "zod";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { isApiError } from "@/lib/api-client";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { createJob, JOBS_QUERY_KEY, jobFieldErrors } from "@/lib/jobs/api";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { fieldErrorKey } from "@/lib/server-errors";

const createJobSchema = z.object({
  title: z
    .string()
    .refine((value) => [...value.trim()].length >= 1, {
      error: "jobs.editor.validation.titleRequired" satisfies ParseKeys,
    })
    .refine((value) => [...value.trim()].length <= 200, {
      error: "jobs.editor.validation.titleTooLong" satisfies ParseKeys,
    }),
});
type CreateJobValues = z.infer<typeof createJobSchema>;

export type CreateJobDialogProps = {
  businessUnitId: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
};

/**
 * "New job" (job requisitions spec §7.1, §9 S5 AC 1): a draft needs only a title, so the dialog
 * asks for it, creates the draft, and opens it in the editor.
 */
export function CreateJobDialog({ businessUnitId, open, onOpenChange }: CreateJobDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {open ? <CreateJobForm businessUnitId={businessUnitId} onCancel={() => onOpenChange(false)} /> : null}
    </Dialog>
  );
}

function CreateJobForm({ businessUnitId, onCancel }: { businessUnitId: string; onCancel: () => void }) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const form = useForm<CreateJobValues>({ resolver: zodResolver(createJobSchema), defaultValues: { title: "" } });

  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationFn: (values: CreateJobValues) => write(() => createJob(queryClient, businessUnitId, values.title.trim())),
    onSuccess: (job) => void navigate({ to: "/jobs/$jobId", params: { jobId: job.id } }),
    onError: (error) => {
      if (isCandidateWriteOutcomeUnknown(error)) {
        void queryClient.invalidateQueries({ queryKey: [...JOBS_QUERY_KEY, businessUnitId, "list"] });
      }
      const [titleError] = isApiError(error) ? jobFieldErrors(error).filter(({ path }) => path === "title") : [];
      if (titleError) {
        form.setError("title", { type: "server", message: fieldErrorKey(i18n, titleError.code) });
        form.setFocus("title");
      }
    },
  });
  const titleError = form.formState.errors.title?.message;
  const generalError = (() => {
    const { error } = mutation;
    if (!mutation.isError || (isApiError(error) && jobFieldErrors(error).length > 0)) return null;
    if (isNotSent(error)) return t("errors.notSent");
    return t(isCandidateWriteOutcomeUnknown(error) ? "jobs.create.unconfirmed" : "jobs.create.failed");
  })();

  return (
    <DialogContent data-testid="job-create-dialog">
      <form
        noValidate
        onSubmit={form.handleSubmit((values) => mutation.mutate(values))}
        data-testid="job-create-form"
        className="flex flex-col gap-4 p-6"
      >
        <div className="flex flex-col gap-1">
          <DialogTitle>{t("jobs.create.title")}</DialogTitle>
          <DialogDescription>{t("jobs.create.description")}</DialogDescription>
        </div>
        <FieldShell
          testId="job-create-title"
          label={t("jobs.editor.fields.title")}
          error={titleError ? t(titleError as ParseKeys) : undefined}
        >
          {(control) => (
            <Input {...control} data-testid="field-job-create-title" autoComplete="off" {...form.register("title")} />
          )}
        </FieldShell>
        {generalError ? (
          <p
            role="alert"
            data-testid="job-create-error"
            className="text-destructive flex items-start gap-2 text-sm font-medium"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {generalError}
          </p>
        ) : null}
        <div className="flex justify-end gap-2 pt-2">
          <Button type="button" variant="outline" onClick={onCancel} data-testid="job-create-cancel">
            {t("jobs.create.cancel")}
          </Button>
          <Button type="submit" disabled={mutation.isPending} data-testid="job-create-submit">
            {mutation.isPending ? t("jobs.create.creating") : t("jobs.create.submit")}
          </Button>
        </div>
      </form>
    </DialogContent>
  );
}
