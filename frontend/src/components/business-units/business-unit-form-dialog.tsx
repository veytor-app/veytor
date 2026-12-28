import { useId, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import { CircleAlert } from "lucide-react";
import { Controller, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { isApiError } from "@/lib/api-client";
import {
  BUSINESS_UNITS_QUERY_KEY,
  type BusinessUnit,
  CONFLICT_TYPE,
  type Country,
  countriesQueryOptions,
  createBusinessUnit,
  DISTANCE_UNITS,
  MAX_WEBSITE_URL_CHARS,
  serverFieldErrors,
  type UpdateBusinessUnit,
  updateBusinessUnit,
} from "@/lib/business-units";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { isTranslationKey } from "@/lib/i18n";
import { INDUSTRY_VERTICALS } from "@/lib/industry-verticals";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { SESSION_QUERY_KEY } from "@/lib/session";

import {
  type BusinessUnitFormInput,
  type BusinessUnitFormValues,
  businessUnitSchema,
  EMPTY_BUSINESS_UNIT_FORM,
  formValuesOf,
} from "./business-unit-schema";
import { useCountryName } from "./use-country-name";

/** The translated text of a field error: a key from the schema or from a server error code. */
function useErrorText(): (message: string | undefined) => string | undefined {
  const { t, i18n } = useTranslation();
  return (message) => {
    if (message === undefined) {
      return undefined;
    }
    return isTranslationKey(i18n, message) ? t(message) : t("settings.businessUnits.serverErrors.invalid");
  };
}

/** Countries with their names in the active locale, sorted by name. */
function useSortedCountries(countries: readonly Country[] | undefined): { country: Country; name: string }[] {
  const { i18n } = useTranslation();
  const countryName = useCountryName();
  const collator = new Intl.Collator(i18n.language);
  return (countries ?? [])
    .map((country) => ({ country, name: countryName(country.code) ?? country.code }))
    .toSorted((a, b) => collator.compare(a.name, b.name));
}

/** Radix selects have no empty value: this one stands for "none" and is stored as `""`. */
const NONE = "none";

export type BusinessUnitFormDialogProps = {
  /** The unit to edit, or `null` to create one. */
  unit: BusinessUnit | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
};

/**
 * Creates or edits a business unit (spec §11 S5 AC 3): name, a country select with names from the
 * locale bundles, a tax ID labelled for the country's kind, currency and distance unit prefilled
 * from `GET /v1/countries` on create, and the external-client flag. Server validation errors are
 * translated from their `code` and shown on their field.
 */
export function BusinessUnitFormDialog({ unit, open, onOpenChange }: BusinessUnitFormDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {/* Remount the form for each unit, so it starts from that unit's values. */}
      {open ? <BusinessUnitForm key={unit?.id ?? "new"} unit={unit} onDone={() => onOpenChange(false)} /> : null}
    </Dialog>
  );
}

function BusinessUnitForm({ unit, onDone }: { unit: BusinessUnit | null; onDone: () => void }) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const errorText = useErrorText();
  const countries = useQuery(countriesQueryOptions());
  const sortedCountries = useSortedCountries(countries.data);
  const editing = unit !== null;

  const form = useForm<BusinessUnitFormInput, unknown, BusinessUnitFormValues>({
    resolver: zodResolver(businessUnitSchema),
    defaultValues: unit ? formValuesOf(unit) : EMPTY_BUSINESS_UNIT_FORM,
  });
  const { errors, dirtyFields } = form.formState;
  const countryCode = form.watch("country_code");
  const country = countries.data?.find((candidate) => candidate.code === countryCode);
  const taxIdKind = country?.organization_tax_id_kind ?? null;
  // The tax ID field is labelled for the country's kind (EIN, VAT number, CNPJ), from the bundles.
  const taxIdKindKey = `settings.businessUnits.taxIdKinds.${taxIdKind?.id ?? "tax_id"}`;
  const taxIdLabel = isTranslationKey(i18n, taxIdKindKey)
    ? t(taxIdKindKey)
    : t("settings.businessUnits.taxIdKinds.tax_id");

  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  // The name of a create whose answer was lost: a `409` for it is most likely that unit.
  const unconfirmedName = useRef<string | null>(null);
  const retried = (name: string) => !editing && unconfirmedName.current === name.toLowerCase();

  // Members of an edit whose answer was lost: the server may hold them, so they go again.
  const unconfirmedMembers = useRef(new Set<keyof UpdateBusinessUnit>());

  const save = async (values: BusinessUnitFormValues) => {
    const taxId = taxIdKind && values.tax_id !== "" ? values.tax_id : null;
    if (!unit) {
      const { industry_vertical, company_summary, website_url, ...required } = values;
      return createBusinessUnit(queryClient, {
        ...required,
        tax_id: taxId,
        ...(industry_vertical ? { industry_vertical } : {}),
        ...(company_summary ? { company_summary } : {}),
        ...(website_url ? { website_url } : {}),
      });
    }
    // Only what changed, so an untouched tax ID is not sent again.
    const send = (name: keyof UpdateBusinessUnit & keyof BusinessUnitFormValues) =>
      dirtyFields[name] || unconfirmedMembers.current.has(name);
    const changes: UpdateBusinessUnit = {
      ...(send("name") ? { name: values.name } : {}),
      ...(send("country_code") ? { country_code: values.country_code } : {}),
      ...(send("tax_id") || dirtyFields.country_code ? { tax_id: taxId } : {}),
      ...(send("currency_code") ? { currency_code: values.currency_code } : {}),
      ...(send("distance_unit") ? { distance_unit: values.distance_unit } : {}),
      ...(send("is_external_client") ? { is_external_client: values.is_external_client } : {}),
      // `null` clears a member of the public profile: the API refuses an empty text.
      ...(send("industry_vertical") ? { industry_vertical: values.industry_vertical || null } : {}),
      ...(send("company_summary") ? { company_summary: values.company_summary || null } : {}),
      ...(send("website_url") ? { website_url: values.website_url || null } : {}),
    };
    try {
      return await updateBusinessUnit(queryClient, unit.id, changes);
    } catch (error) {
      if (isCandidateWriteOutcomeUnknown(error)) {
        for (const name of Object.keys(changes)) unconfirmedMembers.current.add(name as keyof UpdateBusinessUnit);
      }
      throw error;
    }
  };

  const mutation = useMutation({
    mutationFn: (values: BusinessUnitFormValues) => write(() => save(values)),
    onSuccess: onDone,
    onError: (error, values) => {
      if (isCandidateWriteOutcomeUnknown(error)) {
        if (!editing) unconfirmedName.current = values.name.toLowerCase();
        void queryClient.invalidateQueries({ queryKey: BUSINESS_UNITS_QUERY_KEY });
        void queryClient.invalidateQueries({ queryKey: SESSION_QUERY_KEY });
        return;
      }
      if (!isApiError(error) || (error.type === CONFLICT_TYPE && retried(values.name))) {
        return;
      }
      const fieldErrors = serverFieldErrors(error);
      for (const { field, code } of fieldErrors) {
        form.setError(field, { type: "server", message: `settings.businessUnits.serverErrors.${code ?? "invalid"}` });
      }
      const [first] = fieldErrors;
      if (first) {
        form.setFocus(first.field);
      }
      if (error.type === CONFLICT_TYPE && !editing) {
        // Creating can only conflict on the name (spec §7.6).
        form.setError("name", { type: "server", message: "settings.businessUnits.errors.nameTaken" });
        form.setFocus("name");
      }
    },
  });

  /** A message for a failure that no field shows. */
  const generalError = (() => {
    if (!mutation.isError) {
      return null;
    }
    const error = mutation.error;
    if (isNotSent(error)) {
      return t("errors.notSent");
    }
    if (isCandidateWriteOutcomeUnknown(error)) {
      return t("settings.businessUnits.errors.unconfirmed");
    }
    if (isApiError(error) && error.type === CONFLICT_TYPE && retried(mutation.variables.name)) {
      return t("settings.businessUnits.errors.unconfirmedRetry");
    }
    if (isApiError(error) && serverFieldErrors(error).length > 0) {
      return null;
    }
    if (isApiError(error) && error.type === CONFLICT_TYPE) {
      return editing ? t("settings.businessUnits.errors.updateConflict") : null;
    }
    return t("settings.businessUnits.errors.failed");
  })();

  const onCountryChange = (code: string) => {
    form.setValue("country_code", code, { shouldDirty: true, shouldValidate: form.formState.isSubmitted });
    form.clearErrors("tax_id");
    // A new unit takes the country's defaults; an existing unit keeps its currency and distance unit (spec §5.2).
    const defaults = countries.data?.find((candidate) => candidate.code === code);
    if (!editing && defaults) {
      form.setValue("currency_code", defaults.currency_code, { shouldDirty: true });
      form.setValue("distance_unit", defaults.distance_unit, { shouldDirty: true });
      form.clearErrors("currency_code");
    }
  };

  const onSubmit = form.handleSubmit((values) => mutation.mutate(values));

  return (
    <DialogContent className="top-[8%] max-h-[84vh] overflow-y-auto" data-testid="business-unit-dialog">
      <form noValidate onSubmit={onSubmit} data-testid="business-unit-form" className="flex flex-col gap-4 p-6">
        <div className="flex flex-col gap-1">
          <DialogTitle>
            {editing ? t("settings.businessUnits.form.editTitle") : t("settings.businessUnits.form.createTitle")}
          </DialogTitle>
          <DialogDescription>
            {editing
              ? t("settings.businessUnits.form.editDescription")
              : t("settings.businessUnits.form.createDescription")}
          </DialogDescription>
        </div>

        <FieldShell testId="name" label={t("settings.businessUnits.form.name")} error={errorText(errors.name?.message)}>
          {(control) => (
            <Input
              {...control}
              data-testid="field-name"
              autoComplete="off"
              maxLength={120}
              {...form.register("name")}
            />
          )}
        </FieldShell>

        <FieldShell
          testId="country"
          label={t("settings.businessUnits.form.country")}
          error={errorText(errors.country_code?.message)}
        >
          {(control) => (
            <Controller
              control={form.control}
              name="country_code"
              render={({ field }) => (
                <Select value={field.value} onValueChange={onCountryChange} disabled={!countries.data}>
                  <SelectTrigger {...control} ref={field.ref} className="w-full" data-testid="field-country">
                    <SelectValue placeholder={t("settings.businessUnits.form.countryPlaceholder")} />
                  </SelectTrigger>
                  <SelectContent position="popper" className="max-h-72" data-testid="country-options">
                    {sortedCountries.map(({ country: option, name }) => (
                      <SelectItem key={option.code} value={option.code} data-testid={`country-option-${option.code}`}>
                        {name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>

        {taxIdKind ? (
          <FieldShell
            testId="tax-id"
            label={taxIdLabel}
            hint={t("settings.businessUnits.form.taxIdHint")}
            error={errorText(errors.tax_id?.message)}
          >
            {(control) => (
              <Input
                {...control}
                data-testid="field-tax-id"
                data-tax-id-kind={taxIdKind.id}
                autoComplete="off"
                spellCheck={false}
                className="font-mono"
                {...form.register("tax_id")}
              />
            )}
          </FieldShell>
        ) : null}

        <div className="grid gap-4 sm:grid-cols-2">
          <FieldShell
            testId="currency"
            label={t("settings.businessUnits.form.currency")}
            hint={t("settings.businessUnits.form.currencyHint")}
            error={errorText(errors.currency_code?.message)}
          >
            {(control) => (
              <Input
                {...control}
                data-testid="field-currency"
                autoComplete="off"
                spellCheck={false}
                maxLength={3}
                className="font-mono uppercase"
                {...form.register("currency_code")}
              />
            )}
          </FieldShell>

          <FieldShell
            testId="distance"
            label={t("settings.businessUnits.form.distance")}
            error={errorText(errors.distance_unit?.message)}
          >
            {(control) => (
              <Controller
                control={form.control}
                name="distance_unit"
                render={({ field }) => (
                  <Select value={field.value} onValueChange={(value) => field.onChange(value)}>
                    <SelectTrigger {...control} ref={field.ref} className="w-full" data-testid="field-distance">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent position="popper" data-testid="distance-options">
                      {DISTANCE_UNITS.map((option) => (
                        <SelectItem key={option} value={option} data-testid={`distance-option-${option}`}>
                          {t(`settings.businessUnits.distanceUnits.${option}`)}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )}
              />
            )}
          </FieldShell>
        </div>

        <Controller
          control={form.control}
          name="is_external_client"
          render={({ field }) => (
            <ExternalClientField
              checked={field.value}
              onChange={field.onChange}
              error={errorText(errors.is_external_client?.message)}
            />
          )}
        />

        <FieldShell
          testId="industry"
          label={t("settings.businessUnits.form.industry")}
          error={errorText(errors.industry_vertical?.message)}
        >
          {(control) => (
            <Controller
              control={form.control}
              name="industry_vertical"
              render={({ field }) => (
                <Select
                  value={field.value === "" ? NONE : field.value}
                  onValueChange={(value) => field.onChange(value === NONE ? "" : value)}
                >
                  <SelectTrigger {...control} ref={field.ref} className="w-full" data-testid="field-industry">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper" className="max-h-72" data-testid="industry-options">
                    <SelectItem value={NONE} data-testid="industry-option-none">
                      {t("settings.businessUnits.form.industryNone")}
                    </SelectItem>
                    {INDUSTRY_VERTICALS.map((vertical) => (
                      <SelectItem key={vertical} value={vertical} data-testid={`industry-option-${vertical}`}>
                        {t(`settings.businessUnits.verticals.${vertical}`)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>

        <FieldShell
          testId="company-summary"
          label={t("settings.businessUnits.form.companySummary")}
          hint={t("settings.businessUnits.form.companySummaryHint")}
          error={errorText(errors.company_summary?.message)}
        >
          {(control) => (
            <Textarea {...control} data-testid="field-company-summary" rows={4} {...form.register("company_summary")} />
          )}
        </FieldShell>

        <FieldShell
          testId="website"
          label={t("settings.businessUnits.form.website")}
          hint={t("settings.businessUnits.form.websiteHint")}
          error={errorText(errors.website_url?.message)}
        >
          {(control) => (
            <Input
              {...control}
              data-testid="field-website"
              type="url"
              autoComplete="url"
              spellCheck={false}
              maxLength={MAX_WEBSITE_URL_CHARS}
              {...form.register("website_url")}
            />
          )}
        </FieldShell>

        {generalError ? (
          <p
            role="alert"
            data-testid="business-unit-form-error"
            className="text-destructive flex items-start gap-2 text-sm font-medium"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {generalError}
          </p>
        ) : null}

        <div className="flex justify-end gap-2 pt-2">
          <Button type="button" variant="outline" onClick={onDone} data-testid="business-unit-cancel">
            {t("settings.businessUnits.form.cancel")}
          </Button>
          <Button type="submit" disabled={mutation.isPending} data-testid="business-unit-submit">
            {mutation.isPending
              ? t("settings.businessUnits.form.saving")
              : editing
                ? t("settings.businessUnits.form.save")
                : t("settings.businessUnits.form.create")}
          </Button>
        </div>
      </form>
    </DialogContent>
  );
}

function ExternalClientField({
  checked,
  onChange,
  error,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  error: string | undefined;
}) {
  const { t } = useTranslation();
  const id = useId();

  return (
    <div className="flex items-start gap-3">
      <Checkbox
        id={id}
        checked={checked}
        onCheckedChange={(value) => onChange(value === true)}
        data-testid="field-external-client"
        aria-describedby={`${id}-hint`}
        className="mt-0.5"
      />
      <div className="flex flex-col gap-1">
        <Label htmlFor={id}>{t("settings.businessUnits.form.externalClient")}</Label>
        <p id={`${id}-hint`} className="text-muted-foreground text-xs">
          {t("settings.businessUnits.form.externalClientHint")}
        </p>
        {error ? (
          <p data-testid="field-external-client-error" className="text-destructive text-xs font-medium">
            {error}
          </p>
        ) : null}
      </div>
    </div>
  );
}
