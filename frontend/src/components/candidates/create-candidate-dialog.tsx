import { useId, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";

import { zodResolver } from "@hookform/resolvers/zod";
import type { ParseKeys } from "i18next";
import { Controller, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { z } from "zod";

import { useCountryName } from "@/components/business-units/use-country-name";
import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import type { MeBusinessUnit } from "@/lib/active-business-unit";
import { isApiError } from "@/lib/api-client";
import {
  CANDIDATE_LOCALES,
  type Candidate,
  type CandidateField,
  candidateFieldErrors,
  candidateKeyConflicts,
  candidateWriteMutationKey,
  createCandidate,
  isCandidateWriteOutcomeUnknown,
  updateCandidate,
} from "@/lib/candidates";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { fieldErrorKey, serverErrorCodes } from "@/lib/server-errors";
import { bindToIdentity } from "@/lib/session";

const IDENTITY_REQUIRED = "errors.fields.candidate.identity_required" satisfies ParseKeys;

const candidateSchema = z.object({
  full_name: z
    .string()
    .trim()
    .refine((value) => value.length > 0, { error: "candidates.create.validation.fullNameRequired" satisfies ParseKeys })
    .refine((value) => [...value].length <= 200, {
      error: "candidates.create.validation.fullNameTooLong" satisfies ParseKeys,
    }),
  email: z
    .string()
    .trim()
    .refine((value) => !value || z.email().safeParse(value).success, {
      error: "candidates.create.validation.emailInvalid" satisfies ParseKeys,
    }),
  phone: z.string().trim(),
  phone_country_code: z
    .string()
    .trim()
    .toUpperCase()
    .refine((value) => !value || /^[A-Z]{2}$/.test(value), {
      error: "errors.fields.phone_country_code.unknown" satisfies ParseKeys,
    }),
  linkedin_url: z.string().trim(),
  tax_id: z.string().trim(),
  postal_code: z.string().trim(),
  remove_tax_id: z.boolean(),
  locale: z.enum(CANDIDATE_LOCALES),
});

type CandidateValues = z.output<typeof candidateSchema>;

type OnCandidateCreated = (candidate: Candidate, identity: ReturnType<typeof bindToIdentity>) => void;

type CandidateDialogProps = {
  unit: MeBusinessUnit;
  candidate?: Candidate;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreated?: OnCandidateCreated | undefined;
};

export function CandidateDialog({ unit, candidate, open, onOpenChange, onCreated }: CandidateDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {open ? (
        <CandidateForm unit={unit} candidate={candidate} onClose={() => onOpenChange(false)} onCreated={onCreated} />
      ) : null}
    </Dialog>
  );
}

function CandidateForm({
  unit,
  candidate,
  onClose,
  onCreated,
}: {
  unit: MeBusinessUnit;
  candidate: Candidate | undefined;
  onClose: () => void;
  onCreated: OnCandidateCreated | undefined;
}) {
  const { t, i18n } = useTranslation();
  const countryName = useCountryName();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const removeTaxId = useId();
  const mode = candidate ? "edit" : "create";
  const defaultCountry = candidate?.country_code ?? unit.country_code;
  // I1's country endpoint exposes organization tax IDs only. The BR and US packs
  // are the only packs with a person tax ID.
  const taxKind = defaultCountry === "BR" ? "cpf" : defaultCountry === "US" ? "ssn" : null;
  const [defaults] = useState<CandidateValues>(() => ({
    full_name: candidate?.full_name ?? "",
    email: candidate?.email ?? "",
    phone: candidate?.phone ?? "",
    phone_country_code: "",
    linkedin_url: candidate?.linkedin_url ?? "",
    tax_id: "",
    remove_tax_id: false,
    postal_code: candidate?.postal_code ?? "",
    locale: candidate?.locale ?? CANDIDATE_LOCALES.find((locale) => locale === i18n.language) ?? "en-US",
  }));
  const form = useForm<CandidateValues>({ resolver: zodResolver(candidateSchema), defaultValues: defaults });
  const removingTaxId = form.watch("remove_tax_id");
  // A candidate whose answer was lost stays unknown, whatever a later offline attempt does.
  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationKey: candidate ? candidateWriteMutationKey(candidate.business_unit_id, candidate.id) : undefined,
    mutationFn: async ({
      values,
      identity,
    }: {
      values: CandidateValues;
      identity: ReturnType<typeof bindToIdentity>;
    }) =>
      identity(() =>
        write(async () => {
          const phoneCountry = values.phone && values.phone_country_code ? values.phone_country_code : undefined;
          const taxId =
            taxKind && values.tax_id && !values.remove_tax_id ? { kind: taxKind, value: values.tax_id } : null;
          if (!candidate) {
            return createCandidate(queryClient, unit.id, {
              full_name: values.full_name,
              email: values.email || null,
              phone: values.phone || null,
              ...(phoneCountry ? { phone_country_code: phoneCountry } : {}),
              ...(values.linkedin_url ? { linkedin_url: values.linkedin_url } : {}),
              ...(taxId ? { tax_id: taxId } : {}),
              ...(values.postal_code ? { postal_code: values.postal_code } : {}),
              locale: values.locale,
            });
          }
          const changes = {
            ...(values.full_name !== defaults.full_name ? { full_name: values.full_name } : {}),
            ...(values.email !== defaults.email ? { email: values.email || null } : {}),
            ...(values.phone !== defaults.phone ? { phone: values.phone || null } : {}),
            ...(phoneCountry ? { phone_country_code: phoneCountry } : {}),
            ...(values.linkedin_url !== defaults.linkedin_url ? { linkedin_url: values.linkedin_url || null } : {}),
            ...(taxId || values.remove_tax_id ? { tax_id: taxId } : {}),
            ...(values.postal_code !== defaults.postal_code ? { postal_code: values.postal_code || null } : {}),
            ...(values.locale !== defaults.locale ? { locale: values.locale } : {}),
          };
          if (Object.keys(changes).length) await updateCandidate(queryClient, candidate, changes);
        }),
      ),
    onSuccess: (created, { identity }) => {
      identity(() => {
        onClose();
        if (created) {
          if (onCreated) onCreated(created, identity);
          else void navigate({ to: "/candidates/$candidateId", params: { candidateId: created.id } });
        }
      });
    },
    onError: (error) => {
      if (!isApiError(error)) return;
      const conflicts = candidateKeyConflicts(error);
      const fieldErrors = candidateFieldErrors(error);
      for (const { field } of conflicts) {
        form.setError(field, { type: "conflict", message: `candidates.create.conflicts.${field}` });
      }
      for (const { field, code } of fieldErrors) {
        form.setError(field, { type: "server", message: fieldErrorKey(i18n, code) });
      }
      const firstField = conflicts[0]?.field ?? fieldErrors[0]?.field;
      if (firstField) form.setFocus(firstField);
      if (serverErrorCodes(error).includes("candidate.identity_required")) {
        form.setError("root.identity", { message: IDENTITY_REQUIRED });
      }
    },
  });

  const outcomeUnknown = Boolean(candidate) && isCandidateWriteOutcomeUnknown(mutation.error);
  const submit = form.handleSubmit((values) => {
    if (mutation.isPending || outcomeUnknown) return;
    if (
      !values.email &&
      !values.phone &&
      !values.linkedin_url &&
      (!values.tax_id || values.remove_tax_id) &&
      !(candidate?.tax_id?.on_file && !values.remove_tax_id)
    ) {
      form.setError("root.identity", { message: IDENTITY_REQUIRED });
      form.setFocus("email");
      return;
    }
    mutation.mutate({ values, identity: bindToIdentity() });
  });
  const { errors } = form.formState;
  const apiError = isApiError(mutation.error) ? mutation.error : undefined;
  const conflicts = apiError ? candidateKeyConflicts(apiError) : [];
  const generalError = outcomeUnknown
    ? t("candidates.writeOutcomeUnknown")
    : errors.root?.identity
      ? t(IDENTITY_REQUIRED)
      : isNotSent(mutation.error)
        ? t("errors.notSent")
        : !candidate && isCandidateWriteOutcomeUnknown(mutation.error)
          ? t("candidates.create.unconfirmed")
          : mutation.isError && (!apiError || (!conflicts.length && !candidateFieldErrors(apiError).length))
            ? t(`candidates.${mode}.failed`)
            : null;
  const errorText = (field: CandidateField) => {
    const message = errors[field]?.message;
    return message ? t(message as ParseKeys) : undefined;
  };
  const identityFields = [
    { name: "email", testId: "email", type: "email", label: t("candidates.create.fields.email") },
    { name: "phone", testId: "phone", type: "tel", label: t("candidates.create.fields.phone") },
    {
      name: "phone_country_code",
      testId: "phone-country",
      type: "text",
      label: t("candidates.create.fields.phoneCountry"),
      hint: t("candidates.create.fields.phoneCountryHint", { country: countryName(defaultCountry) ?? defaultCountry }),
    },
    { name: "linkedin_url", testId: "linkedin-url", type: "url", label: t("candidates.detail.fields.linkedin_url") },
    ...(taxKind
      ? ([
          {
            name: "tax_id",
            testId: "tax-id",
            type: "text",
            label: t(`candidates.create.fields.${taxKind}`),
            hint: candidate?.tax_id?.on_file ? t("candidates.edit.taxIdHint") : undefined,
          },
        ] as const)
      : []),
  ] as const;

  return (
    <DialogContent
      data-testid={`candidate-${mode}-dialog`}
      className="top-1/2 max-h-[calc(100dvh-2rem)] -translate-y-1/2 overflow-y-auto"
    >
      <form
        noValidate
        onSubmit={submit}
        className="flex min-w-0 flex-col gap-4 p-6"
        data-testid={`candidate-${mode}-form`}
      >
        <div className="flex flex-col gap-1">
          <DialogTitle>{t(`candidates.${mode}.title`)}</DialogTitle>
          <DialogDescription>{t(`candidates.${mode}.description`)}</DialogDescription>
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
        <fieldset className="grid min-w-0 gap-3 rounded-md border p-3 sm:grid-cols-2">
          <legend className="px-1 text-sm font-medium">{t("candidates.create.identityKeys")}</legend>
          {identityFields.map(({ name, testId, label, type, ...options }) => {
            const holder =
              errors[name]?.type === "conflict" ? conflicts.find(({ field }) => field === name) : undefined;
            return (
              <div key={name} className="min-w-0">
                <FieldShell
                  testId={`candidate-${testId}`}
                  label={label}
                  error={errorText(name)}
                  hint={"hint" in options ? options.hint : undefined}
                >
                  {(control) => (
                    <Input
                      {...control}
                      type={type}
                      autoComplete="off"
                      disabled={name === "tax_id" && removingTaxId}
                      data-testid={`field-candidate-${testId}`}
                      {...form.register(name)}
                    />
                  )}
                </FieldShell>
                {holder ? (
                  <Link
                    to="/candidates/$candidateId"
                    params={{ candidateId: holder.candidateId }}
                    onClick={onClose}
                    data-testid={`candidate-conflict-${name}`}
                    className="text-foreground text-xs underline underline-offset-4"
                  >
                    {t("candidates.create.viewHolder")}
                  </Link>
                ) : null}
              </div>
            );
          })}
          {candidate?.tax_id?.on_file ? (
            <label htmlFor={removeTaxId} className="flex items-center gap-2 text-sm sm:col-span-2">
              <Controller
                control={form.control}
                name="remove_tax_id"
                render={({ field }) => (
                  <Checkbox
                    id={removeTaxId}
                    data-testid="field-candidate-remove-tax-id"
                    checked={field.value}
                    onCheckedChange={(checked) => field.onChange(checked === true)}
                  />
                )}
              />
              {t("candidates.edit.removeTaxId")}
            </label>
          ) : null}
        </fieldset>
        <FieldShell
          testId="candidate-postal-code"
          label={t("candidates.create.fields.postalCode")}
          error={errorText("postal_code")}
        >
          {(control) => (
            <Input
              {...control}
              className="font-mono"
              data-testid="field-candidate-postal-code"
              autoComplete="off"
              {...form.register("postal_code")}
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
          <p role="alert" data-testid={`candidate-${mode}-error`} className="text-destructive text-sm font-medium">
            {generalError}
          </p>
        ) : null}
        <div className="flex justify-end gap-2">
          <Button type="button" variant="outline" onClick={onClose} data-testid={`candidate-${mode}-cancel`}>
            {t("candidates.create.cancel")}
          </Button>
          <Button
            type="submit"
            disabled={mutation.isPending || outcomeUnknown}
            data-testid={`candidate-${mode}-submit`}
          >
            {mutation.isPending ? t(`candidates.${mode}.saving`) : t(`candidates.${mode}.submit`)}
          </Button>
        </div>
      </form>
    </DialogContent>
  );
}
