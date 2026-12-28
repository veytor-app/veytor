import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import type { ParseKeys } from "i18next";
import { CircleAlert } from "lucide-react";
import { Controller, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { z } from "zod";

import { FieldShell } from "@/components/forms/field-shell";
import { USER_CONTENT } from "@/components/privacy/portal-format";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { CONFLICT_TYPE } from "@/lib/business-units";
import { type PrivacyRequest, RESPONSE_MAX_LENGTH, REVIEW_RESOLUTIONS, resolveReview } from "@/lib/candidates";
import { onlineWrites, writeFailureKey } from "@/lib/not-sent";
import { fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";

import { useRequestLabels } from "./candidate-labels";

const resolutionSchema = z.object({
  resolution: z.enum(REVIEW_RESOLUTIONS, {
    error: "candidates.review.validation.resolutionRequired" satisfies ParseKeys,
  }),
  response: z
    .string()
    .refine((value) => value.trim().length >= 1, {
      error: "candidates.review.validation.responseRequired" satisfies ParseKeys,
    })
    .refine((value) => [...value].length <= RESPONSE_MAX_LENGTH, {
      error: "candidates.review.validation.responseTooLong" satisfies ParseKeys,
    }),
});
type ResolutionInput = z.input<typeof resolutionSchema>;
type ResolutionValues = z.output<typeof resolutionSchema>;

export type ReviewResolutionDialogProps = {
  request: PrivacyRequest | null;
  onOpenChange: (open: boolean) => void;
};

/**
 * The human review resolution form (spec §7.5, §7.10): for users with `candidates.manage` in the
 * candidate's unit. The decision is the person's: nothing changes automatically. The answer reaches
 * the candidate only behind the portal sign-in; the email says an answer is ready.
 */
export function ReviewResolutionDialog({ request, onOpenChange }: ReviewResolutionDialogProps) {
  return (
    <Dialog open={request !== null} onOpenChange={onOpenChange}>
      {request ? <ResolutionForm request={request} onDone={() => onOpenChange(false)} /> : null}
    </Dialog>
  );
}

function ResolutionForm({ request, onDone }: { request: PrivacyRequest; onDone: () => void }) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const labels = useRequestLabels();
  const form = useForm<ResolutionInput, unknown, ResolutionValues>({
    resolver: zodResolver(resolutionSchema),
    defaultValues: { response: "" },
  });
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationFn: (values: ResolutionValues) =>
      write(() => resolveReview(queryClient, request, { resolution: values.resolution, response: values.response })),
    onSuccess: onDone,
    onError: (error) => {
      const [responseError] = isApiError(error) ? serverFieldErrors(error, ["response"] as const) : [];
      if (responseError) {
        form.setError("response", { type: "server", message: fieldErrorKey(i18n, responseError.code) });
        form.setFocus("response");
      }
    },
  });
  const { errors } = form.formState;
  const generalError = (() => {
    if (!mutation.isError || (isApiError(mutation.error) && serverFieldErrors(mutation.error, ["response"]).length)) {
      return null;
    }
    return isApiError(mutation.error) && mutation.error.type === CONFLICT_TYPE
      ? t("candidates.review.conflict")
      : t(writeFailureKey(mutation.error, "candidates.review.failed" as const));
  })();

  return (
    <DialogContent data-testid="review-resolution-dialog">
      <form
        noValidate
        onSubmit={form.handleSubmit((values) => mutation.mutate(values))}
        data-testid="review-resolution-form"
        className="flex flex-col gap-4 p-6"
      >
        <div className="flex flex-col gap-1">
          <DialogTitle>{t("candidates.review.title", { kind: labels.kind(request.kind) })}</DialogTitle>
          <DialogDescription>{t("candidates.review.description")}</DialogDescription>
        </div>
        {request.message ? (
          <figure className="bg-muted/50 flex flex-col gap-1 rounded-md border p-3">
            <figcaption className="text-muted-foreground text-xs">{t("candidates.review.candidateMessage")}</figcaption>
            <blockquote
              className="text-sm break-words whitespace-pre-wrap"
              data-testid="review-resolution-message"
              {...USER_CONTENT}
            >
              {request.message}
            </blockquote>
          </figure>
        ) : null}
        <FieldShell
          testId="review-resolution"
          label={t("candidates.review.resolutionLabel")}
          error={errors.resolution?.message ? t(errors.resolution.message as ParseKeys) : undefined}
        >
          {(control) => (
            <Controller
              control={form.control}
              name="resolution"
              render={({ field }) => (
                <Select value={field.value ?? ""} onValueChange={field.onChange}>
                  <SelectTrigger {...control} ref={field.ref} className="w-full" data-testid="field-review-resolution">
                    <SelectValue placeholder={t("candidates.review.resolutionPlaceholder")} />
                  </SelectTrigger>
                  <SelectContent position="popper">
                    {REVIEW_RESOLUTIONS.map((resolution) => (
                      <SelectItem
                        key={resolution}
                        value={resolution}
                        data-testid={`review-resolution-option-${resolution}`}
                      >
                        {labels.resolution(resolution)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="review-response"
          label={t("candidates.review.responseLabel")}
          hint={t("candidates.review.responseHint")}
          error={errors.response?.message ? t(errors.response.message as ParseKeys) : undefined}
        >
          {(control) => (
            <Textarea {...control} rows={5} data-testid="field-review-response" {...form.register("response")} />
          )}
        </FieldShell>
        {generalError ? (
          <p
            role="alert"
            data-testid="review-resolution-error"
            className="text-destructive flex items-start gap-2 text-sm font-medium"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {generalError}
          </p>
        ) : null}
        <div className="flex justify-end gap-2 pt-2">
          <Button type="button" variant="outline" onClick={onDone} data-testid="review-resolution-cancel">
            {t("candidates.review.cancel")}
          </Button>
          <Button type="submit" disabled={mutation.isPending} data-testid="review-resolution-submit">
            {mutation.isPending ? t("candidates.review.submitting") : t("candidates.review.submit")}
          </Button>
        </div>
      </form>
    </DialogContent>
  );
}
