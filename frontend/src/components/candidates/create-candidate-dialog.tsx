import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { zodResolver } from "@hookform/resolvers/zod";
import type { ParseKeys } from "i18next";
import { CircleAlert } from "lucide-react";
import { Controller, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { z } from "zod";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { type ApiError, isApiError } from "@/lib/api-client";
import { CONFLICT_TYPE } from "@/lib/business-units";
import {
  CANDIDATE_LOCALES,
  type Candidate,
  type CandidateField,
  candidateFieldErrors,
  createCandidate,
} from "@/lib/candidates";
import { fieldErrorKey } from "@/lib/server-errors";
import { bindToIdentity } from "@/lib/session";

function isEmailConflict(error: ApiError): boolean {
  return (
    error.type === CONFLICT_TYPE ||
    (error.type === "urn:talvoro:problem:candidate-key-held" &&
      error.conflicts?.some((conflict) => conflict.key === "email") === true)
  );
}

/** E.164: a plus sign and 8 to 15 digits, the first not zero (spec §5.1). */
const E164 = /^\+[1-9]\d{7,14}$/;

const createCandidateSchema = z.object({
  full_name: z
    .string()
    .refine((value) => [...value.trim()].length >= 1, {
      error: "candidates.create.validation.fullNameRequired" satisfies ParseKeys,
    })
    .refine((value) => [...value.trim()].length <= 200, {
      error: "candidates.create.validation.fullNameTooLong" satisfies ParseKeys,
    }),
  email: z
    .string()
    .trim()
    .pipe(z.email({ error: "candidates.create.validation.emailInvalid" satisfies ParseKeys })),
  phone: z
    .string()
    .trim()
    .refine((value) => value === "" || E164.test(value), {
      error: "candidates.create.validation.phoneInvalid" satisfies ParseKeys,
    }),
  locale: z.enum(CANDIDATE_LOCALES),
});
type CreateCandidateInput = z.input<typeof createCandidateSchema>;
type CreateCandidateValues = z.output<typeof createCandidateSchema>;

type OnCandidateCreated = (candidate: Candidate, identity: ReturnType<typeof bindToIdentity>) => void;

export type CreateCandidateDialogProps = {
  businessUnitId: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreated?: OnCandidateCreated | undefined;
};

/**
 * "Add candidate" (spec §7.1, §9 S9 AC 1): name, email, phone, and the language of the candidate's
 * emails and notices. Creating the candidate emails them the privacy notice with a portal link, so
 * the dialog says so. It opens the new candidate's page.
 */
export function CreateCandidateDialog({ businessUnitId, open, onOpenChange, onCreated }: CreateCandidateDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {open ? (
        <CreateCandidateForm
          businessUnitId={businessUnitId}
          onCreated={onCreated}
          onCancel={() => onOpenChange(false)}
        />
      ) : null}
    </Dialog>
  );
}

function CreateCandidateForm({
  businessUnitId,
  onCancel,
  onCreated,
}: {
  businessUnitId: string;
  onCancel: () => void;
  onCreated?: OnCandidateCreated | undefined;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const form = useForm<CreateCandidateInput, unknown, CreateCandidateValues>({
    resolver: zodResolver(createCandidateSchema),
    defaultValues: {
      full_name: "",
      email: "",
      phone: "",
      locale: CANDIDATE_LOCALES.find((locale) => locale === i18n.language) ?? "en-US",
    },
  });
  const mutation = useMutation({
    mutationFn: async ({
      values,
      identity,
    }: {
      values: CreateCandidateValues;
      identity: ReturnType<typeof bindToIdentity>;
    }) => ({
      identity,
      candidate: await identity(() =>
        createCandidate(queryClient, businessUnitId, {
          full_name: values.full_name.trim(),
          email: values.email,
          phone: values.phone === "" ? null : values.phone,
          locale: values.locale,
        }),
      ),
    }),
    onSuccess: ({ candidate, identity }) => {
      if (!candidate) return;
      identity(() => {
        if (onCreated) onCreated(candidate, identity);
        else void navigate({ to: "/candidates/$candidateId", params: { candidateId: candidate.id } });
      });
    },
    onError: (error) => {
      if (!isApiError(error)) {
        return;
      }
      if (isEmailConflict(error)) {
        form.setError("email", { type: "server", message: "candidates.create.emailTaken" satisfies ParseKeys });
        form.setFocus("email");
        return;
      }
      const fieldErrors = candidateFieldErrors(error);
      for (const { field, code } of fieldErrors) {
        form.setError(field, { type: "server", message: fieldErrorKey(i18n, code) });
      }
      const [first] = fieldErrors;
      if (first) {
        form.setFocus(first.field);
      }
    },
  });
  const { errors } = form.formState;
  const errorText = (field: CandidateField) => {
    const key = errors[field]?.message;
    return key ? t(key as ParseKeys) : undefined;
  };
  const generalError =
    mutation.isError &&
    !(isApiError(mutation.error) && (isEmailConflict(mutation.error) || candidateFieldErrors(mutation.error).length))
      ? t("candidates.create.failed")
      : null;

  return (
    <DialogContent data-testid="candidate-create-dialog">
      <form
        noValidate
        onSubmit={form.handleSubmit((values) => mutation.mutate({ values, identity: bindToIdentity() }))}
        data-testid="candidate-create-form"
        className="flex flex-col gap-4 p-6"
      >
        <div className="flex flex-col gap-1">
          <DialogTitle>{t("candidates.create.title")}</DialogTitle>
          <DialogDescription>{t("candidates.create.description")}</DialogDescription>
        </div>
        <FieldShell
          testId="candidate-full-name"
          label={t("candidates.create.fields.fullName")}
          error={errorText("full_name")}
        >
          {(control) => (
            <Input
              {...control}
              data-testid="field-candidate-full-name"
              autoComplete="off"
              {...form.register("full_name")}
            />
          )}
        </FieldShell>
        <FieldShell testId="candidate-email" label={t("candidates.create.fields.email")} error={errorText("email")}>
          {(control) => (
            <Input
              {...control}
              type="email"
              inputMode="email"
              autoComplete="off"
              data-testid="field-candidate-email"
              {...form.register("email")}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="candidate-phone"
          label={t("candidates.create.fields.phone")}
          hint={t("candidates.create.fields.phoneHint")}
          error={errorText("phone")}
        >
          {(control) => (
            <Input
              {...control}
              type="tel"
              inputMode="tel"
              autoComplete="off"
              data-testid="field-candidate-phone"
              {...form.register("phone")}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="candidate-locale"
          label={t("candidates.create.fields.locale")}
          hint={t("candidates.create.fields.localeHint")}
          error={errorText("locale")}
        >
          {(control) => (
            <Controller
              control={form.control}
              name="locale"
              render={({ field }) => (
                <Select value={field.value} onValueChange={field.onChange}>
                  <SelectTrigger {...control} ref={field.ref} className="w-full" data-testid="field-candidate-locale">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper">
                    {CANDIDATE_LOCALES.map((locale) => (
                      <SelectItem key={locale} value={locale} data-testid={`candidate-locale-option-${locale}`}>
                        {t(`jobs.languages.${locale}`)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
        {generalError ? (
          <p
            role="alert"
            data-testid="candidate-create-error"
            className="text-destructive flex items-start gap-2 text-sm font-medium"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {generalError}
          </p>
        ) : null}
        <div className="flex justify-end gap-2 pt-2">
          <Button type="button" variant="outline" onClick={onCancel} data-testid="candidate-create-cancel">
            {t("candidates.create.cancel")}
          </Button>
          <Button type="submit" disabled={mutation.isPending} data-testid="candidate-create-submit">
            {mutation.isPending ? t("candidates.create.creating") : t("candidates.create.submit")}
          </Button>
        </div>
      </form>
    </DialogContent>
  );
}
