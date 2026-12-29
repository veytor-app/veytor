import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import { CircleAlert, Plus, Scale, Trash2 } from "lucide-react";
import {
  Controller,
  type FieldPath,
  FormProvider,
  useFieldArray,
  useForm,
  useFormContext,
  useWatch,
} from "react-hook-form";
import { useTranslation } from "react-i18next";

import { useCountryName } from "@/components/business-units/use-country-name";
import { FieldShell } from "@/components/forms/field-shell";
import {
  LeaveDialog,
  type UnitSwitch,
  type UnsavedInUnit,
  useLeaveGuard,
  useReportUnsaved,
} from "@/components/shell/leave-guard";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { Textarea } from "@/components/ui/textarea";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { countriesQueryOptions } from "@/lib/business-units";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import {
  DISQUALIFYING_ANSWERS,
  JOB_LANGUAGES,
  JOB_STATE_CONFLICT_TYPE,
  type Job,
  JobSaveError,
  jobFieldErrors,
  jobProfileQueryOptions,
  SALARY_PERIODS,
  saveJob,
  type UpdateJob,
  WORKPLACE_TYPES,
} from "@/lib/jobs/api";
import { CURRENCY_CODES, subdivisionsOf } from "@/lib/jobs/reference-data";
import { subdivisionOptions, useSubdivisionNames } from "@/lib/jobs/subdivision-names";
import { MAX_CRITERIA, normalizeWeights, parseWeight, WEIGHT_TOTAL, weightTotal } from "@/lib/jobs/weights";
import { fieldErrorKey } from "@/lib/server-errors";
import { cn } from "@/lib/utils";

import { EditorSection, EmptyList, ListError, useErrorText } from "./form-controls";
import { JobArchitectPanel } from "./job-architect-panel";
import {
  type JobFormValues,
  jobFormSchema,
  jobFormValues,
  MAX_ATTRIBUTES,
  MAX_KNOCKOUT_QUESTIONS,
  MAX_OPENINGS,
  openingsBody,
  updateJobBody,
} from "./job-form";
import { useJobLabels } from "./job-labels";
import { USER_CONTENT } from "./user-content";

/** Radix selects have no empty value: this one stands for "none" and is stored as `""`. */
const NONE = "none";

export type JobEditorProps = {
  businessUnitId: string;
  job: Job;
  /** The active unit's currency: the job's currency while it has no salary. */
  unitCurrency: string;
  transitioning: boolean;
  workflow: (draftLocked: boolean) => ReactNode;
  onUnsavedChange: (unsaved: UnsavedInUnit | null) => void;
  /** Set while the edits of this unit hold back a switch to another one. */
  unitSwitch: UnitSwitch | null;
};

/**
 * The editor of a `draft` (job requisitions spec §9 S5 AC 2, AC 3): every content field, saved with
 * `PATCH` and, when they changed, the openings with `PUT …/openings`. Server validation errors show
 * on their fields, translated from their code.
 */
export function JobEditor({
  businessUnitId,
  job,
  unitCurrency,
  transitioning,
  workflow,
  onUnsavedChange,
  unitSwitch,
}: JobEditorProps) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  // The values the edit started from: a save sends what differs from them, never from a later read.
  const [baseline, setBaseline] = useState(() => jobFormValues(job, unitCurrency));
  // Members of a save that failed after the server may have stored them.
  const unconfirmed = useRef(new Set<keyof UpdateJob>());
  // The openings were sent and the answer was lost.
  const openingsUnconfirmed = useRef(false);
  const form = useForm<JobFormValues>({ resolver: zodResolver(jobFormSchema), defaultValues: baseline });
  const [savedAt, setSavedAt] = useState<string | null>(null);
  // Set when parts of an AI proposal went into the form; cleared by the next save.
  const [aiApplied, setAiApplied] = useState(false);

  // A job without a salary stores no currency, so this choice stays in the form, unsaved.
  function keepUnsavedCurrency(currency: string) {
    setSavedAt(null);
    form.setValue("currency", currency, { shouldDirty: true });
    form.setError("currency", { type: "manual", message: "jobs.editor.errors.currencyNeedsSalary" });
  }

  const mutation = useMutation({
    mutationFn: async (values: JobFormValues) => {
      const content = updateJobBody(values, baseline, unconfirmed.current);
      const openings = openingsBody(values, baseline, openingsUnconfirmed.current);
      try {
        const saved = await saveJob(queryClient, businessUnitId, job.id, content, openings);
        return { saved, sentCurrency: content.currency };
      } catch (error) {
        if (error instanceof JobSaveError && error.step === "openings" && isCandidateWriteOutcomeUnknown(error.cause)) {
          openingsUnconfirmed.current = true;
        }
        if (
          error instanceof JobSaveError &&
          (error.step === "openings" || isCandidateWriteOutcomeUnknown(error.cause))
        ) {
          for (const name of Object.keys(content)) unconfirmed.current.add(name as keyof UpdateJob);
        }
        throw error;
      }
    },
    onSuccess: ({ saved, sentCurrency }, values) => {
      unconfirmed.current.clear();
      openingsUnconfirmed.current = false;
      // Without a salary the job body states no currency: the job has the one sent, or keeps its own.
      const next = jobFormValues(saved, saved.salary ? unitCurrency : (sentCurrency ?? baseline.currency));
      setBaseline(next);
      form.reset(next);
      setAiApplied(false);
      if (!saved.salary && values.currency !== next.currency) {
        keepUnsavedCurrency(values.currency);
        return;
      }
      setSavedAt(saved.updated_at);
    },
    onError: (error) => {
      if (!(error instanceof JobSaveError) || !isApiError(error.cause)) {
        return;
      }
      const fieldErrors = jobFieldErrors(error.cause, error.step);
      for (const { path, code } of fieldErrors) {
        form.setError(path as FieldPath<JobFormValues>, { type: "server", message: fieldErrorKey(i18n, code) });
      }
      const [first] = fieldErrors;
      if (first && !first.path.endsWith(".root")) {
        form.setFocus(first.path as FieldPath<JobFormValues>);
      }
    },
  });

  const { isDirty } = form.formState;
  const { blocker: leaving, openedBy } = useLeaveGuard(isDirty);
  useReportUnsaved(isDirty, businessUnitId, openedBy, onUnsavedChange);
  // Save is disabled while it runs, which drops its focus: the next Tab would start from the top.
  const saveButton = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!mutation.isIdle && !mutation.isPending && document.activeElement === document.body) {
      saveButton.current?.focus();
    }
  }, [mutation.isIdle, mutation.isPending]);

  const generalError = (() => {
    if (!mutation.isError) {
      return null;
    }
    const { error } = mutation;
    const cause = error instanceof JobSaveError ? error.cause : error;
    if (isApiError(cause) && cause.type === JOB_STATE_CONFLICT_TYPE) {
      return t("jobs.editor.errors.conflict");
    }
    if (isApiError(cause) && error instanceof JobSaveError && jobFieldErrors(cause, error.step).length > 0) {
      return t("jobs.editor.errors.invalid");
    }
    if (isWriteOutcomeUnknown(cause)) {
      return t("jobs.editor.errors.unconfirmed");
    }
    return t("jobs.editor.errors.failed");
  })();

  const submit = form.handleSubmit(
    (values) => {
      if (transitioning || mutation.isPending) return;
      const content = updateJobBody(values, baseline, unconfirmed.current);
      if (Object.keys(content).length === 0 && !openingsBody(values, baseline, openingsUnconfirmed.current)) {
        mutation.reset();
        if (values.currency !== baseline.currency) {
          keepUnsavedCurrency(values.currency);
          return;
        }
        // Nothing to send: the form goes back to the values it started from.
        form.reset(baseline);
        setSavedAt(job.updated_at);
        return;
      }
      setSavedAt(null);
      mutation.mutate(values);
    },
    () => setSavedAt(null),
  );

  // A half-typed or impossible day reads as `""`, which would clear the stored one.
  const onSubmit = (event: FormEvent<HTMLFormElement>) => {
    const day = event.currentTarget.querySelector<HTMLInputElement>('input[name="valid_through"]');
    if (day?.validity.badInput) {
      event.preventDefault();
      setSavedAt(null);
      mutation.reset();
      form.setError("valid_through", { type: "manual", message: "jobs.editor.validation.dateInvalid" });
      day.focus();
      return;
    }
    void submit(event);
  };

  return (
    <FormProvider {...form}>
      <form noValidate onSubmit={onSubmit} data-testid="job-editor" className="flex flex-col gap-6">
        <div className="flex flex-wrap items-center justify-end gap-3">
          <JobArchitectPanel
            businessUnitId={businessUnitId}
            jobId={job.id}
            onApplied={() => {
              setSavedAt(null);
              setAiApplied(true);
            }}
          />
        </div>
        <p
          role="status"
          data-testid={aiApplied ? "job-ai-drafted-notice" : undefined}
          className={aiApplied ? "bg-muted text-muted-foreground rounded-md border p-3 text-sm" : "sr-only"}
        >
          {aiApplied ? t("jobs.architect.applied") : ""}
        </p>
        {workflow(mutation.isPending || form.formState.isDirty)}
        <fieldset disabled={transitioning} className="flex min-w-0 flex-col gap-6">
          <BasicsSection />
          <LocationSection />
          <SalarySection />
          <DescriptionSection />
          <OpeningsSection />
          <CriteriaSection />
          <KnockoutSection />
          <ScorecardSection />
        </fieldset>

        <div className="bg-background sticky bottom-0 flex flex-wrap items-center justify-end gap-3 border-t py-4">
          {generalError ? (
            <p
              role="alert"
              data-testid="job-save-error"
              className="text-destructive mr-auto flex items-start gap-2 text-sm font-medium"
            >
              <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
              {generalError}
            </p>
          ) : null}
          {savedAt && !form.formState.isDirty ? (
            <p role="status" data-testid="job-save-status" className="text-muted-foreground text-sm">
              {t("jobs.editor.saved")}
            </p>
          ) : null}
          <Button ref={saveButton} type="submit" disabled={mutation.isPending || transitioning} data-testid="job-save">
            {mutation.isPending ? t("jobs.editor.saving") : t("jobs.editor.save")}
          </Button>
        </div>
      </form>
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
    </FormProvider>
  );
}

/** Title, language, contract type, and workplace type. */
function BasicsSection() {
  const { t } = useTranslation();
  const labels = useJobLabels();
  const errorText = useErrorText();
  const { register, control, formState, clearErrors } = useFormContext<JobFormValues>();
  const { errors } = formState;
  const country = useWatch({ control, name: "location_country_code" });
  const profile = useQuery({ ...jobProfileQueryOptions(country), enabled: country !== "" });

  return (
    <EditorSection testId="job-section-basics" title={t("jobs.editor.sections.basics")}>
      <FieldShell
        testId="job-department"
        label={t("jobs.editor.fields.department")}
        error={errorText(errors.department?.message)}
      >
        {(props) => (
          <Input {...props} data-testid="field-job-department" autoComplete="off" {...register("department")} />
        )}
      </FieldShell>
      <FieldShell testId="job-title" label={t("jobs.editor.fields.title")} error={errorText(errors.title?.message)}>
        {(props) => <Input {...props} data-testid="field-job-title" autoComplete="off" {...register("title")} />}
      </FieldShell>
      <div className="grid gap-4 sm:grid-cols-3">
        <FieldShell
          testId="job-language"
          label={t("jobs.editor.fields.language")}
          hint={t("jobs.editor.fields.languageHint")}
          error={errorText(errors.language?.message)}
        >
          {(props) => (
            <Controller
              control={control}
              name="language"
              render={({ field }) => (
                <Select value={field.value} onValueChange={field.onChange}>
                  <SelectTrigger {...props} ref={field.ref} className="w-full" data-testid="field-job-language">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper" data-testid="job-language-options">
                    {JOB_LANGUAGES.map((language) => (
                      <SelectItem key={language} value={language} data-testid={`job-language-option-${language}`}>
                        {labels.language(language)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="job-contract-type"
          label={t("jobs.editor.fields.contractType")}
          error={errorText(errors.contract_type?.message)}
        >
          {(props) => (
            <Controller
              control={control}
              name="contract_type"
              render={({ field }) => (
                <Select
                  value={field.value === "" ? NONE : field.value}
                  onValueChange={(value) => field.onChange(value === NONE ? "" : value)}
                  disabled={!profile.data}
                >
                  <SelectTrigger
                    {...props}
                    ref={field.ref}
                    className="w-full"
                    data-testid="field-job-contract-type"
                    data-pack={profile.data?.pack}
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper" data-testid="job-contract-type-options">
                    <SelectItem value={NONE} data-testid="job-contract-type-option-none">
                      {t("jobs.editor.fields.contractTypeNone")}
                    </SelectItem>
                    {profile.data?.contract_types.map((type) => (
                      <SelectItem key={type.id} value={type.id} data-testid={`job-contract-type-option-${type.id}`}>
                        {labels.contractType(profile.data.pack, type.id, type.label)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="job-workplace-type"
          label={t("jobs.editor.fields.workplaceType")}
          error={errorText(errors.workplace_type?.message)}
        >
          {(props) => (
            <Controller
              control={control}
              name="workplace_type"
              render={({ field }) => (
                <Select value={field.value} onValueChange={field.onChange}>
                  <SelectTrigger {...props} ref={field.ref} className="w-full" data-testid="field-job-workplace-type">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper" data-testid="job-workplace-type-options">
                    {WORKPLACE_TYPES.map((type) => (
                      <SelectItem key={type} value={type} data-testid={`job-workplace-type-option-${type}`}>
                        {labels.workplaceType(type)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
      </div>
      <FieldShell
        testId="job-valid-through"
        label={t("jobs.editor.fields.validThrough")}
        hint={t("jobs.editor.fields.validThroughHint")}
        error={errorText(errors.valid_through?.message)}
      >
        {(props) => (
          <Input
            {...props}
            type="date"
            className="tabular-nums sm:w-56"
            data-testid="field-job-valid-through"
            {...register("valid_through", { onChange: () => clearErrors("valid_through") })}
          />
        )}
      </FieldShell>
    </EditorSection>
  );
}

/** Country (which selects the Country Pack), subdivision, and city. */
function LocationSection() {
  const { t, i18n } = useTranslation();
  const errorText = useErrorText();
  const countryName = useCountryName();
  const { register, control, formState, setValue, getValues } = useFormContext<JobFormValues>();
  const { errors, isSubmitted } = formState;
  const countries = useQuery(countriesQueryOptions());
  const country = useWatch({ control, name: "location_country_code" });
  const codes = subdivisionsOf(country);
  const names = useSubdivisionNames(codes.length > 0 ? [country] : []);
  const subdivisions = subdivisionOptions(codes, i18n.language, names.nameOf);
  const collator = new Intl.Collator(i18n.language);
  const sortedCountries = (countries.data ?? [])
    .map((option) => ({ code: option.code, name: countryName(option.code) ?? option.code }))
    .toSorted((a, b) => collator.compare(a.name, b.name));

  const onCountryChange = (code: string) => {
    const packOf = (value: string) => countries.data?.find((option) => option.code === value)?.pack_id;
    // Another pack has other contract types (spec §6.1); a subdivision belongs to one country.
    if (packOf(code) !== packOf(getValues("location_country_code"))) {
      setValue("contract_type", "", { shouldDirty: true });
    }
    setValue("location_subdivision_code", "", { shouldDirty: true });
    setValue("location_country_code", code, { shouldDirty: true, shouldValidate: isSubmitted });
  };

  return (
    <EditorSection
      testId="job-section-location"
      title={t("jobs.editor.sections.location")}
      description={t("jobs.editor.sections.locationHint")}
    >
      <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
        <FieldShell
          testId="job-country"
          label={t("jobs.editor.fields.country")}
          error={errorText(errors.location_country_code?.message)}
        >
          {(props) => (
            <Controller
              control={control}
              name="location_country_code"
              render={({ field }) => (
                <Select value={field.value} onValueChange={onCountryChange} disabled={!countries.data}>
                  <SelectTrigger {...props} ref={field.ref} className="w-full" data-testid="field-job-country">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper" className="max-h-72" data-testid="job-country-options">
                    {sortedCountries.map((option) => (
                      <SelectItem
                        key={option.code}
                        value={option.code}
                        data-testid={`job-country-option-${option.code}`}
                      >
                        {option.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="job-subdivision"
          label={t("jobs.editor.fields.subdivision")}
          error={errorText(errors.location_subdivision_code?.message)}
        >
          {(props) => (
            <Controller
              control={control}
              name="location_subdivision_code"
              render={({ field }) =>
                names.pending ? (
                  <Skeleton className="h-11 w-full" />
                ) : (
                  <Select
                    value={field.value === "" ? NONE : field.value}
                    onValueChange={(value) => field.onChange(value === NONE ? "" : value)}
                  >
                    <SelectTrigger {...props} ref={field.ref} className="w-full" data-testid="field-job-subdivision">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent position="popper" className="max-h-72" data-testid="job-subdivision-options">
                      <SelectItem value={NONE} data-testid="job-subdivision-option-none">
                        {t("jobs.editor.fields.subdivisionNone")}
                      </SelectItem>
                      {subdivisions.map(({ code, name, ambiguous }) => (
                        <SelectItem key={code} value={code} data-testid={`job-subdivision-option-${code}`}>
                          {/* Reference data, not app copy: the browser and the string audit leave it. */}
                          <span {...USER_CONTENT}>{name}</span>
                          {ambiguous ? (
                            <span className="text-muted-foreground font-mono text-xs" {...USER_CONTENT}>
                              {code}
                            </span>
                          ) : null}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )
              }
            />
          )}
        </FieldShell>
        <FieldShell
          testId="job-city"
          label={t("jobs.editor.fields.city")}
          error={errorText(errors.location_city?.message)}
        >
          {(props) => (
            <Input {...props} data-testid="field-job-city" autoComplete="off" {...register("location_city")} />
          )}
        </FieldShell>
        <FieldShell
          testId="job-postal-code"
          label={t("jobs.editor.fields.postalCode")}
          hint={t("jobs.editor.fields.postalCodeHint")}
          error={errorText(errors.location_postal_code?.message)}
        >
          {(props) => (
            <Input
              {...props}
              className="font-mono"
              data-testid="field-job-postal-code"
              autoComplete="off"
              {...register("location_postal_code")}
            />
          )}
        </FieldShell>
      </div>
    </EditorSection>
  );
}

/** Minimum and maximum in major units, the currency, and the period. */
function SalarySection() {
  const { t } = useTranslation();
  const labels = useJobLabels();
  const errorText = useErrorText();
  const { register, control, formState, trigger } = useFormContext<JobFormValues>();
  const { errors, isSubmitted } = formState;
  const currency = useWatch({ control, name: "currency" });

  return (
    <EditorSection
      testId="job-section-salary"
      title={t("jobs.editor.sections.salary")}
      description={t("jobs.editor.sections.salaryHint")}
    >
      <div className="grid gap-4 sm:grid-cols-4">
        <FieldShell
          testId="job-salary-min"
          label={t("jobs.editor.fields.salaryMin")}
          hint={t("jobs.editor.fields.amountHint", { currency })}
          error={errorText(errors.salary_min?.message)}
        >
          {(props) => (
            <Input
              {...props}
              data-testid="field-job-salary-min"
              inputMode="decimal"
              autoComplete="off"
              className="tabular-nums"
              {...register("salary_min")}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="job-salary-max"
          label={t("jobs.editor.fields.salaryMax")}
          hint={t("jobs.editor.fields.amountHint", { currency })}
          error={errorText(errors.salary_max?.message)}
        >
          {(props) => (
            <Input
              {...props}
              data-testid="field-job-salary-max"
              inputMode="decimal"
              autoComplete="off"
              className="tabular-nums"
              {...register("salary_max")}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="job-currency"
          label={t("jobs.editor.fields.currency")}
          error={errorText(errors.currency?.message)}
        >
          {(props) => (
            <Controller
              control={control}
              name="currency"
              render={({ field }) => (
                <Select
                  value={field.value}
                  onValueChange={(value) => {
                    field.onChange(value);
                    // The amounts' allowed decimals follow the currency's exponent.
                    if (isSubmitted) {
                      void trigger(["salary_min", "salary_max"]);
                    }
                  }}
                >
                  <SelectTrigger
                    {...props}
                    ref={field.ref}
                    className="w-full font-mono"
                    data-testid="field-job-currency"
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper" className="max-h-72" data-testid="job-currency-options">
                    {CURRENCY_CODES.map((code) => (
                      <SelectItem key={code} value={code} data-testid={`job-currency-option-${code}`}>
                        <span className="font-mono" {...USER_CONTENT}>
                          {code}
                        </span>
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
        <FieldShell
          testId="job-salary-period"
          label={t("jobs.editor.fields.period")}
          error={errorText(errors.salary_period?.message)}
        >
          {(props) => (
            <Controller
              control={control}
              name="salary_period"
              render={({ field }) => (
                <Select
                  value={field.value === "" ? NONE : field.value}
                  onValueChange={(value) => field.onChange(value === NONE ? "" : value)}
                >
                  <SelectTrigger {...props} ref={field.ref} className="w-full" data-testid="field-job-salary-period">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper" data-testid="job-salary-period-options">
                    <SelectItem value={NONE} data-testid="job-salary-period-option-none">
                      {t("jobs.editor.fields.periodNone")}
                    </SelectItem>
                    {SALARY_PERIODS.map((period) => (
                      <SelectItem key={period} value={period} data-testid={`job-salary-period-option-${period}`}>
                        {labels.period(period)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
      </div>
    </EditorSection>
  );
}

function DescriptionSection() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { register, formState } = useFormContext<JobFormValues>();

  return (
    <EditorSection testId="job-section-description" title={t("jobs.editor.sections.description")}>
      <FieldShell
        testId="job-description"
        label={t("jobs.editor.fields.description")}
        hint={t("jobs.editor.fields.descriptionHint")}
        error={errorText(formState.errors.description?.message)}
      >
        {(props) => (
          <Textarea
            {...props}
            data-testid="field-job-description"
            rows={8}
            className="min-h-40"
            {...register("description")}
          />
        )}
      </FieldShell>
    </EditorSection>
  );
}

/** One row per opening, each with an optional target start date. */
function OpeningsSection() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { register, control, formState } = useFormContext<JobFormValues>();
  const { fields, append, remove } = useFieldArray({ control, name: "openings", keyName: "rowKey" });
  const errors = formState.errors.openings;

  return (
    <EditorSection
      testId="job-section-openings"
      title={t("jobs.editor.sections.openings")}
      description={t("jobs.editor.sections.openingsHint")}
      actions={
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => append({ id: null, target_start_date: "" })}
          disabled={fields.length >= MAX_OPENINGS}
          data-testid="job-opening-add"
        >
          <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("jobs.editor.openings.add")}
        </Button>
      }
    >
      <ol className="flex flex-col gap-3" data-testid="job-openings">
        {fields.map((opening, index) => (
          <li key={opening.rowKey} className="flex items-end gap-3" data-testid={`job-opening-${index}`}>
            <div className="flex-1">
              <FieldShell
                testId={`job-opening-${index}-date`}
                label={t("jobs.editor.openings.targetStartDate", { number: String(index + 1) })}
                error={errorText(errors?.[index]?.target_start_date?.message)}
              >
                {(props) => (
                  <Input
                    {...props}
                    type="date"
                    className="tabular-nums sm:w-56"
                    data-testid={`field-job-opening-${index}-date`}
                    {...register(`openings.${index}.target_start_date`)}
                  />
                )}
              </FieldShell>
            </div>
            {/* A job has at least one opening (spec §5.2). */}
            {fields.length > 1 ? (
              <RemoveButton
                label={t("jobs.editor.openings.remove", { number: String(index + 1) })}
                testId={`job-opening-${index}-remove`}
                onClick={() => remove(index)}
              />
            ) : null}
          </li>
        ))}
      </ol>
      <ListError testId="job-openings-error" error={errorText(errors?.root?.message ?? errors?.message)} />
    </EditorSection>
  );
}

/** Weighted criteria with a live total and "Normalize to 100" (spec §5.3). */
function CriteriaSection() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { register, control, formState, setValue, getValues } = useFormContext<JobFormValues>();
  const { fields, append, remove } = useFieldArray({ control, name: "criteria", keyName: "rowKey" });
  const criteria = useWatch({ control, name: "criteria" });
  const errors = formState.errors.criteria;
  const total = weightTotal(criteria.map(({ weight }) => parseWeight(weight)));
  const balanced = total === WEIGHT_TOTAL;

  const normalize = () => {
    // Blank or invalid entries count as 0; one above the API's `u32` range is capped there.
    const weights = getValues("criteria").map(({ weight }) => parseWeight(weight) ?? 0);
    normalizeWeights(weights).forEach((weight, index) => {
      setValue(`criteria.${index}.weight`, String(weight), {
        shouldDirty: true,
        shouldValidate: formState.isSubmitted,
      });
    });
  };

  return (
    <EditorSection
      testId="job-section-criteria"
      title={t("jobs.editor.sections.criteria")}
      description={t("jobs.editor.sections.criteriaHint")}
      actions={
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => append({ key: crypto.randomUUID(), name: "", description: "", weight: "", must_have: false })}
          disabled={fields.length >= MAX_CRITERIA}
          data-testid="job-criterion-add"
        >
          <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("jobs.editor.criteria.add")}
        </Button>
      }
    >
      {fields.length === 0 ? (
        <EmptyList testId="job-criteria-empty">{t("jobs.editor.criteria.empty")}</EmptyList>
      ) : null}
      <ol className="flex flex-col gap-4" data-testid="job-criteria">
        {fields.map((criterion, index) => (
          <li
            key={criterion.rowKey}
            className="flex flex-col gap-3 border-b pb-4 last:border-b-0 last:pb-0"
            data-testid={`job-criterion-${index}`}
          >
            <div className="flex items-end gap-3">
              <div className="flex-1">
                <FieldShell
                  testId={`job-criterion-${index}-name`}
                  label={t("jobs.editor.criteria.name", { number: String(index + 1) })}
                  error={errorText(errors?.[index]?.name?.message)}
                >
                  {(props) => (
                    <Input
                      {...props}
                      autoComplete="off"
                      data-testid={`field-job-criterion-${index}-name`}
                      {...register(`criteria.${index}.name`)}
                    />
                  )}
                </FieldShell>
              </div>
              <div className="w-24">
                <FieldShell
                  testId={`job-criterion-${index}-weight`}
                  label={t("jobs.editor.criteria.weight")}
                  error={errorText(errors?.[index]?.weight?.message)}
                >
                  {(props) => (
                    <Input
                      {...props}
                      inputMode="numeric"
                      autoComplete="off"
                      className="tabular-nums"
                      data-testid={`field-job-criterion-${index}-weight`}
                      {...register(`criteria.${index}.weight`)}
                    />
                  )}
                </FieldShell>
              </div>
              <RemoveButton
                label={t("jobs.editor.criteria.remove", { number: String(index + 1) })}
                testId={`job-criterion-${index}-remove`}
                onClick={() => remove(index)}
              />
            </div>
            <FieldShell
              testId={`job-criterion-${index}-description`}
              label={t("jobs.editor.criteria.description")}
              error={errorText(errors?.[index]?.description?.message)}
            >
              {(props) => (
                <Textarea
                  {...props}
                  rows={2}
                  data-testid={`field-job-criterion-${index}-description`}
                  {...register(`criteria.${index}.description`)}
                />
              )}
            </FieldShell>
            <Controller
              control={control}
              name={`criteria.${index}.must_have`}
              render={({ field }) => (
                <div className="flex items-center gap-2">
                  <Checkbox
                    id={`job-criterion-${index}-must-have`}
                    checked={field.value}
                    onCheckedChange={(value) => field.onChange(value === true)}
                    data-testid={`field-job-criterion-${index}-must-have`}
                  />
                  <Label htmlFor={`job-criterion-${index}-must-have`}>{t("jobs.editor.criteria.mustHave")}</Label>
                </div>
              )}
            />
          </li>
        ))}
      </ol>
      {fields.length > 0 ? (
        <div className="flex flex-wrap items-center justify-between gap-3 border-t pt-4">
          <p className="text-sm" data-testid="job-criteria-total-row">
            <span className="text-muted-foreground">{t("jobs.editor.criteria.total")}</span>{" "}
            <span
              className={cn("font-medium tabular-nums", balanced ? "text-foreground" : "text-destructive")}
              data-testid="job-criteria-total"
              data-balanced={balanced}
              aria-live="polite"
              {...USER_CONTENT}
            >
              {total}
            </span>
            <span className="text-muted-foreground font-mono" {...USER_CONTENT}>
              {" / "}
              {WEIGHT_TOTAL}
            </span>
          </p>
          <Button type="button" variant="outline" size="sm" onClick={normalize} data-testid="job-criteria-normalize">
            <Scale size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("jobs.editor.criteria.normalize")}
          </Button>
        </div>
      ) : null}
      <ListError testId="job-criteria-error" error={errorText(errors?.root?.message ?? errors?.message)} />
    </EditorSection>
  );
}

/** Yes-or-no questions with the answer that does not meet the requirement. */
function KnockoutSection() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { register, control, formState } = useFormContext<JobFormValues>();
  const { fields, append, remove } = useFieldArray({ control, name: "knockout_questions", keyName: "rowKey" });
  const errors = formState.errors.knockout_questions;

  return (
    <EditorSection
      testId="job-section-knockout"
      title={t("jobs.editor.sections.knockout")}
      description={t("jobs.editor.sections.knockoutHint")}
      actions={
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => append({ id: null, question: "", disqualifying_answer: "no" })}
          disabled={fields.length >= MAX_KNOCKOUT_QUESTIONS}
          data-testid="job-knockout-add"
        >
          <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("jobs.editor.knockout.add")}
        </Button>
      }
    >
      {fields.length === 0 ? (
        <EmptyList testId="job-knockout-empty">{t("jobs.editor.knockout.empty")}</EmptyList>
      ) : null}
      <ol className="flex flex-col gap-4" data-testid="job-knockout-questions">
        {fields.map((question, index) => (
          <li key={question.rowKey} className="flex items-end gap-3" data-testid={`job-knockout-${index}`}>
            <div className="flex-1">
              <FieldShell
                testId={`job-knockout-${index}-question`}
                label={t("jobs.editor.knockout.question", { number: String(index + 1) })}
                error={errorText(errors?.[index]?.question?.message)}
              >
                {(props) => (
                  <Input
                    {...props}
                    autoComplete="off"
                    data-testid={`field-job-knockout-${index}-question`}
                    {...register(`knockout_questions.${index}.question`)}
                  />
                )}
              </FieldShell>
            </div>
            <div className="w-44">
              <FieldShell testId={`job-knockout-${index}-answer`} label={t("jobs.editor.knockout.disqualifyingAnswer")}>
                {(props) => (
                  <Controller
                    control={control}
                    name={`knockout_questions.${index}.disqualifying_answer`}
                    render={({ field }) => (
                      <Select value={field.value} onValueChange={field.onChange}>
                        <SelectTrigger
                          {...props}
                          ref={field.ref}
                          className="w-full"
                          data-testid={`field-job-knockout-${index}-answer`}
                        >
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent position="popper" data-testid={`job-knockout-${index}-answer-options`}>
                          {DISQUALIFYING_ANSWERS.map((answer) => (
                            <SelectItem
                              key={answer}
                              value={answer}
                              data-testid={`job-knockout-${index}-answer-option-${answer}`}
                            >
                              {t(`jobs.disqualifyingAnswers.${answer}`)}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                    )}
                  />
                )}
              </FieldShell>
            </div>
            <RemoveButton
              label={t("jobs.editor.knockout.remove", { number: String(index + 1) })}
              testId={`job-knockout-${index}-remove`}
              onClick={() => remove(index)}
            />
          </li>
        ))}
      </ol>
      <ListError testId="job-knockout-error" error={errorText(errors?.root?.message ?? errors?.message)} />
    </EditorSection>
  );
}

/** The attributes interviewers rate, each optionally linked to one of the job's criteria. */
function ScorecardSection() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { register, control, formState } = useFormContext<JobFormValues>();
  const { fields, append, remove } = useFieldArray({ control, name: "attributes", keyName: "rowKey" });
  const criteria = useWatch({ control, name: "criteria" });
  const errors = formState.errors.attributes;

  return (
    <EditorSection
      testId="job-section-scorecard"
      title={t("jobs.editor.sections.scorecard")}
      description={t("jobs.editor.sections.scorecardHint")}
      actions={
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => append({ id: null, name: "", description: "", criterion_key: "" })}
          disabled={fields.length >= MAX_ATTRIBUTES}
          data-testid="job-attribute-add"
        >
          <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("jobs.editor.attributes.add")}
        </Button>
      }
    >
      {fields.length === 0 ? (
        <EmptyList testId="job-attributes-empty">{t("jobs.editor.attributes.empty")}</EmptyList>
      ) : null}
      <ol className="flex flex-col gap-4" data-testid="job-attributes">
        {fields.map((attribute, index) => (
          <li
            key={attribute.rowKey}
            className="flex flex-col gap-3 border-b pb-4 last:border-b-0 last:pb-0"
            data-testid={`job-attribute-${index}`}
          >
            <div className="flex items-end gap-3">
              <div className="flex-1">
                <FieldShell
                  testId={`job-attribute-${index}-name`}
                  label={t("jobs.editor.attributes.name", { number: String(index + 1) })}
                  error={errorText(errors?.[index]?.name?.message)}
                >
                  {(props) => (
                    <Input
                      {...props}
                      autoComplete="off"
                      data-testid={`field-job-attribute-${index}-name`}
                      {...register(`attributes.${index}.name`)}
                    />
                  )}
                </FieldShell>
              </div>
              <div className="w-56">
                <FieldShell
                  testId={`job-attribute-${index}-criterion`}
                  label={t("jobs.editor.attributes.criterion")}
                  error={errorText(errors?.[index]?.criterion_key?.message)}
                >
                  {(props) => (
                    <Controller
                      control={control}
                      name={`attributes.${index}.criterion_key`}
                      render={({ field }) => {
                        // A link to a removed criterion reads as none; saving drops it.
                        const linked = criteria.some((criterion) => criterion.key === field.value);
                        return (
                          <Select
                            value={linked ? field.value : NONE}
                            onValueChange={(value) => field.onChange(value === NONE ? "" : value)}
                          >
                            <SelectTrigger
                              {...props}
                              ref={field.ref}
                              className="w-full"
                              data-testid={`field-job-attribute-${index}-criterion`}
                            >
                              <SelectValue />
                            </SelectTrigger>
                            <SelectContent position="popper" data-testid={`job-attribute-${index}-criterion-options`}>
                              <SelectItem value={NONE} data-testid={`job-attribute-${index}-criterion-option-none`}>
                                {t("jobs.editor.attributes.noCriterion")}
                              </SelectItem>
                              {criteria.map((criterion, criterionIndex) => (
                                <SelectItem
                                  key={criterion.key}
                                  value={criterion.key}
                                  data-testid={`job-attribute-${index}-criterion-option-${criterionIndex}`}
                                >
                                  {criterion.name.trim() === "" ? (
                                    t("jobs.editor.attributes.unnamedCriterion", {
                                      number: String(criterionIndex + 1),
                                    })
                                  ) : (
                                    <span {...USER_CONTENT}>{criterion.name}</span>
                                  )}
                                </SelectItem>
                              ))}
                            </SelectContent>
                          </Select>
                        );
                      }}
                    />
                  )}
                </FieldShell>
              </div>
              <RemoveButton
                label={t("jobs.editor.attributes.remove", { number: String(index + 1) })}
                testId={`job-attribute-${index}-remove`}
                onClick={() => remove(index)}
              />
            </div>
            <FieldShell
              testId={`job-attribute-${index}-description`}
              label={t("jobs.editor.attributes.description")}
              error={errorText(errors?.[index]?.description?.message)}
            >
              {(props) => (
                <Textarea
                  {...props}
                  rows={2}
                  data-testid={`field-job-attribute-${index}-description`}
                  {...register(`attributes.${index}.description`)}
                />
              )}
            </FieldShell>
          </li>
        ))}
      </ol>
      <ListError testId="job-attributes-error" error={errorText(errors?.root?.message ?? errors?.message)} />
    </EditorSection>
  );
}

function RemoveButton({ label, testId, onClick }: { label: string; testId: string; onClick: () => void }) {
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon"
      className="size-11 shrink-0"
      aria-label={label}
      title={label}
      onClick={onClick}
      data-testid={testId}
    >
      <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
    </Button>
  );
}
