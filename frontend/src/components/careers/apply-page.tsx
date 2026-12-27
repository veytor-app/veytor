import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";

import { keepPreviousData, useMutation, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { ArrowLeft } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useCountryName } from "@/components/business-units/use-country-name";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { NoticeText } from "@/components/privacy/notice-text";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { isApiError } from "@/lib/api-client";
import type { Attribution } from "@/lib/attribution";
import {
  type ApplicationForm,
  type ApplicationReceipt,
  type ApplyErrorKey,
  type ApplyErrors,
  type ApplyFields,
  applicationFormQueryOptions,
  applicationInput,
  EMPTY_FIELDS,
  type FormLocale,
  isSubmitOutcomeUnknown,
  readShownText,
  submitApplication,
  submitFailure,
  validateApplication,
} from "@/lib/fast-apply";
import { careersCountriesQueryOptions } from "@/lib/jobs/careers";
import { onlineWrites } from "@/lib/not-sent";
import { portalCodes } from "@/lib/portal-code";

import { ApplyReceipt } from "./apply-receipt";

export function ApplyPage({
  organizationSlug,
  jobId,
  attribution,
}: {
  organizationSlug: string;
  jobId: string;
  attribution: Attribution;
}) {
  const { t, i18n } = useTranslation();
  const locale: FormLocale = i18n.resolvedLanguage === "pt-BR" ? "pt-BR" : "en-US";
  // Changing the language keeps what is typed while the other locale's notices load.
  const form = useQuery({
    ...applicationFormQueryOptions(organizationSlug, jobId, locale),
    placeholderData: keepPreviousData,
  });
  const [receipt, setReceipt] = useState<ApplicationReceipt | null>(null);
  // The last form that loaded stays on screen, with what was typed into it, when another
  // language's form fails to load.
  const [loaded, setLoaded] = useState<{ form: ApplicationForm; locale: FormLocale } | null>(null);
  const fresh = form.isPlaceholderData ? undefined : form.data;
  if (fresh && (loaded?.form !== fresh || loaded.locale !== locale)) setLoaded({ form: fresh, locale });
  const shownForm = fresh ? { form: fresh, locale } : loaded;

  if (receipt) {
    return (
      <ApplyReceipt
        organizationSlug={organizationSlug}
        organizationName={shownForm?.form.privacy.controller.display_name ?? ""}
        receipt={receipt}
      />
    );
  }
  // A job that stopped being public answers 404 in every language, so no retry can bring its form.
  const gone = !fresh && isApiError(form.error) && form.error.status === 404;
  if (shownForm && !gone) {
    return (
      <ApplyFormView
        organizationSlug={organizationSlug}
        jobId={jobId}
        attribution={attribution}
        locale={locale}
        textLocale={shownForm.locale}
        form={shownForm.form}
        stale={!fresh}
        loadError={
          form.isError && !fresh ? (
            <QueryError
              error={form.error}
              testId="apply-language-error"
              message={t("jobs.fastApply.languageFailed")}
              retryLabel={t("jobs.retry")}
              onRetry={() => void form.refetch()}
            />
          ) : null
        }
        reload={async () => (await form.refetch()).data}
        onSent={setReceipt}
      />
    );
  }
  if (form.isPending) return <QueryLoading testId="apply-loading" label={t("jobs.fastApply.loading")} />;
  if (gone) {
    return (
      <div className="bg-card grid gap-2 shadow-card rounded-xl border p-5" data-testid="apply-not-found">
        <h1 className="font-display text-2xl font-semibold">{t("jobs.careers.notFoundTitle")}</h1>
        <p className="text-muted-foreground">{t("jobs.careers.notFoundDescription")}</p>
      </div>
    );
  }
  return (
    <QueryError
      error={form.error}
      testId="apply-load-error"
      message={t("jobs.fastApply.loadFailed")}
      retryLabel={t("jobs.retry")}
      onRetry={() => void form.refetch()}
    />
  );
}

function ApplyFormView({
  organizationSlug,
  jobId,
  attribution,
  locale,
  textLocale,
  form,
  stale,
  loadError,
  reload,
  onSent,
}: {
  organizationSlug: string;
  jobId: string;
  attribution: Attribution;
  locale: FormLocale;
  /** The language of the texts in `form`, which lags `locale` while `stale`. */
  textLocale: FormLocale;
  form: ApplicationForm;
  stale: boolean;
  loadError: ReactNode;
  reload: () => Promise<ApplicationForm | undefined>;
  onSent: (receipt: ApplicationReceipt) => void;
}) {
  const { t } = useTranslation();
  const [fields, setFields] = useState<ApplyFields>(EMPTY_FIELDS);
  const [resume, setResume] = useState<File | null>(null);
  const [errors, setErrors] = useState<ApplyErrors>({});
  const [shown, setShown] = useState(() => readShownText(null, form, locale).shown);
  const [changed, setChanged] = useState({ notice: false, questions: false });
  // Compared while rendering, so a choice made on an older text is never sent with the new one's identity.
  const read = stale ? null : readShownText(shown, form, locale);
  if (read?.isNew) {
    setShown(read.shown);
    if (read.noticeChanged || read.questionsChanged) {
      setFields((value) => ({
        ...value,
        ...(read.noticeChanged ? { consents: [] } : {}),
        ...(read.questionsChanged ? { answers: {} } : {}),
      }));
      setChanged((value) => ({
        notice: value.notice || read.noticeChanged,
        questions: value.questions || read.questionsChanged,
      }));
    }
  }
  const capabilities = useQuery({
    queryKey: ["portal", "capabilities", organizationSlug],
    queryFn: ({ signal }) => portalCodes().capabilities(organizationSlug, signal),
    gcTime: 0,
  });
  const phoneOffered = capabilities.data?.phone_form === true;
  const usePhone = phoneOffered && fields.usePhone;

  // A submission whose answer was lost stays unknown, whatever a later offline attempt does.
  const [write] = useState(() => onlineWrites(isSubmitOutcomeUnknown));
  const send = useMutation({
    mutationFn: (file: File) =>
      write(() =>
        submitApplication(
          organizationSlug,
          jobId,
          applicationInput({ ...fields, usePhone }, form, locale, attribution),
          file,
        ),
      ),
    onSuccess: onSent,
    onError: async (error) => {
      const failure = submitFailure(error);
      setErrors(failure.fields);
      if (failure.reload) {
        // Answers and choices belong to the text they were given on; everything else stays.
        setFields((value) => ({
          ...value,
          ...(failure.reload === "form-changed" ? { answers: {} } : { consents: [] }),
        }));
        await reload();
      }
    },
  });
  const failure = send.isError ? submitFailure(send.error) : null;

  // After a 409 the section that has to be chosen again says why, so the form says it once.
  const saidInSection =
    (failure?.reload === "form-changed" && changed.questions && form.knockout_questions.length > 0) ||
    (failure?.reload === "notice-changed" && changed.notice);
  // That section can be screens away from Send, so its message takes the focus, which scrolls to it.
  const sectionMessage = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    if (saidInSection) sectionMessage.current?.focus();
  }, [saidInSection]);

  /** The person has chosen again, so what asked them to is gone. */
  function chosenAgain(part: keyof typeof changed) {
    setChanged((value) => ({ ...value, [part]: false }));
    if (failure?.reload === (part === "notice" ? "notice-changed" : "form-changed")) send.reset();
  }

  function set<Key extends keyof ApplyFields>(key: Key, value: ApplyFields[Key]) {
    setFields((current) => ({ ...current, [key]: value }));
    const name = ERROR_NAMES[key];
    if (name) clearError(name);
  }

  /** A field the person is correcting no longer shows what was wrong with it. */
  function clearError(name: string) {
    setErrors(({ [name]: _corrected, ...rest }) => rest);
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (send.isPending || stale) return;
    const found = validateApplication({ ...fields, usePhone }, resume, form);
    setErrors(found);
    setChanged({ notice: false, questions: false });
    send.reset();
    if (Object.keys(found).length === 0 && resume) {
      send.mutate(resume);
      return;
    }
    const first = event.currentTarget.querySelector<HTMLElement>(`[data-field="${Object.keys(found)[0]}"]`);
    first?.focus();
  }

  const { controller, privacy_notice: notice, purposes } = form.privacy;
  return (
    <form className="mx-auto grid max-w-xl gap-8" data-testid="apply-form" noValidate onSubmit={submit}>
      <header className="grid gap-2 border-b pb-5">
        <Button asChild size="sm" variant="ghost" className="-ms-2 w-fit">
          <Link
            to="/careers/$organizationSlug/jobs/$jobId"
            params={{ organizationSlug, jobId }}
            search={attribution}
            data-testid="apply-back"
          >
            <ArrowLeft aria-hidden="true" size={16} strokeWidth={1.75} />
            {t("jobs.fastApply.backToJob")}
          </Link>
        </Button>
        <p className="text-muted-foreground text-sm" {...USER_CONTENT}>
          {controller.display_name}
        </p>
        <h1 className="font-display text-2xl font-semibold tracking-tight break-words">
          <span>{t("jobs.fastApply.applyFor")}</span>{" "}
          <span lang={form.job.language} {...USER_CONTENT}>
            {form.job.title}
          </span>
        </h1>
      </header>

      {loadError}

      <div className="grid gap-4">
        <TextField
          name="full_name"
          label={t("jobs.fastApply.fields.fullName")}
          error={errors.full_name}
          autoComplete="name"
          value={fields.fullName}
          onChange={(value) => set("fullName", value)}
        />
        {usePhone ? null : (
          <TextField
            name="email"
            type="email"
            label={t("jobs.fastApply.fields.email")}
            error={errors.email}
            autoComplete="email"
            value={fields.email}
            onChange={(value) => set("email", value)}
          />
        )}
        <PhoneField
          required={usePhone}
          fields={fields}
          error={errors.phone}
          onPhone={(value) => set("phone", value)}
          onCountry={(value) => set("phoneCountry", value)}
        />
        {phoneOffered ? (
          <Button
            type="button"
            variant="link"
            className="h-auto w-fit p-0"
            data-testid="apply-contact-toggle"
            onClick={() => {
              set("usePhone", !usePhone);
              setErrors({});
            }}
          >
            {usePhone ? t("jobs.fastApply.useEmail") : t("jobs.fastApply.usePhone")}
          </Button>
        ) : null}
        <TextField
          name="linkedin_url"
          type="url"
          label={t("jobs.fastApply.fields.linkedin")}
          optional
          error={errors.linkedin_url}
          autoComplete="url"
          value={fields.linkedinUrl}
          onChange={(value) => set("linkedinUrl", value)}
        />
        {form.tax_id ? (
          <TextField
            name="tax_id"
            label={form.tax_id.label}
            userLabel
            optional
            error={errors.tax_id}
            value={fields.taxId}
            onChange={(value) => set("taxId", value)}
          />
        ) : null}
        <div className="grid gap-1.5">
          <Label htmlFor="apply-resume">{t("jobs.fastApply.fields.resume")}</Label>
          <Input
            id="apply-resume"
            data-field="resume"
            data-testid="apply-resume"
            type="file"
            accept=".pdf,.docx,.jpg,.jpeg,.png,application/pdf,image/jpeg,image/png"
            aria-invalid={errors.resume ? true : undefined}
            aria-describedby={errors.resume ? "apply-resume-hint apply-error-resume" : "apply-resume-hint"}
            onChange={(event) => {
              setResume(event.currentTarget.files?.[0] ?? null);
              clearError("resume");
            }}
          />
          <p id="apply-resume-hint" className="text-muted-foreground text-xs">
            {t("jobs.fastApply.resumeHint", { megabytes: Math.floor(form.files.max_bytes / 1_048_576) })}
          </p>
          <FieldError name="resume" error={errors.resume} />
        </div>
      </div>

      {form.knockout_questions.length > 0 ? (
        <Section title={t("jobs.fastApply.questions")}>
          {changed.questions ? (
            <p
              ref={failure?.reload === "form-changed" ? sectionMessage : undefined}
              tabIndex={-1}
              role="alert"
              className="text-destructive text-sm"
              data-testid="apply-questions-changed"
            >
              {t("jobs.fastApply.errors.formChanged")}
            </p>
          ) : null}
          {form.knockout_questions.map((question) => (
            <fieldset
              key={question.id}
              className="grid gap-2"
              aria-describedby={errors[question.id] ? `apply-error-${question.id}` : undefined}
              data-testid={`apply-question-${question.id}`}
            >
              <legend className="mb-2 text-sm break-words" lang={form.job.language} {...USER_CONTENT}>
                {question.question}
              </legend>
              <div className="flex gap-2">
                {(["yes", "no"] as const).map((answer) => (
                  <label
                    key={answer}
                    className="has-checked:border-primary has-checked:bg-muted has-focus-visible:ring-ring/50 flex min-h-11 flex-1 items-center justify-center gap-2 rounded-md border px-3 text-sm has-focus-visible:ring-[3px]"
                  >
                    <input
                      type="radio"
                      className="accent-primary"
                      name={`question-${question.id}`}
                      data-field={question.id}
                      data-testid={`apply-question-${question.id}-${answer}`}
                      checked={fields.answers[question.id] === answer}
                      onChange={() => {
                        const answers = { ...fields.answers, [question.id]: answer };
                        set("answers", answers);
                        clearError(question.id);
                        if (form.knockout_questions.every(({ id }) => answers[id])) chosenAgain("questions");
                      }}
                    />
                    {t(`jobs.fastApply.answers.${answer}`)}
                  </label>
                ))}
              </div>
              <FieldError name={question.id} error={errors[question.id]} />
            </fieldset>
          ))}
        </Section>
      ) : null}

      <Section title={t("jobs.fastApply.privacy")}>
        {changed.notice ? (
          <p
            ref={failure?.reload === "notice-changed" ? sectionMessage : undefined}
            tabIndex={-1}
            role="alert"
            className="text-destructive text-sm"
            data-testid="apply-notice-changed"
          >
            {t("jobs.fastApply.errors.noticeChanged")}
          </p>
        ) : null}
        <details className="group grid gap-2" data-testid="apply-privacy-notice">
          <summary className="cursor-pointer text-sm underline underline-offset-4">
            {t("jobs.fastApply.readNotice", { organization: controller.display_name })}
          </summary>
          <NoticeText
            className="mt-2"
            text={notice.text}
            lang={textLocale}
            testId="apply-privacy-notice-text"
            label={t("jobs.fastApply.privacy")}
          />
        </details>
        {controller.privacy_contact_email ? (
          <p className="text-muted-foreground text-xs break-all">
            {t("jobs.fastApply.privacyContact")}{" "}
            <a className="underline underline-offset-4" href={`mailto:${controller.privacy_contact_email}`}>
              {controller.privacy_contact_email}
            </a>
          </p>
        ) : null}
        {purposes.map(({ purpose, notice: purposeNotice }) => (
          <div key={purpose} className="grid gap-2 rounded-md border p-3">
            <div className="flex items-start gap-2">
              <Checkbox
                id={`apply-consent-${purpose}`}
                data-testid={`apply-consent-${purpose}`}
                className="mt-0.5"
                checked={fields.consents.includes(purpose)}
                onCheckedChange={(checked) => {
                  set(
                    "consents",
                    checked === true
                      ? [...fields.consents, purpose]
                      : fields.consents.filter((value) => value !== purpose),
                  );
                  chosenAgain("notice");
                }}
              />
              <Label htmlFor={`apply-consent-${purpose}`} className="leading-snug">
                {t(`jobs.fastApply.purposes.${purpose}`)}
              </Label>
            </div>
            <NoticeText
              className="border-0 bg-transparent p-0 pl-6"
              text={purposeNotice.text}
              lang={textLocale}
              testId={`apply-consent-${purpose}-notice`}
              label={t(`jobs.fastApply.purposes.${purpose}`)}
              headingOffset={3}
            />
          </div>
        ))}
        <p className="text-muted-foreground text-xs">{t("jobs.fastApply.consentOptional")}</p>
      </Section>

      {/* The honeypot: off screen and out of the tab order, so only a script fills it. */}
      <div aria-hidden="true" className="absolute -left-[9999px]">
        <input
          tabIndex={-1}
          autoComplete="off"
          name="website"
          value={fields.website}
          onChange={(event) => set("website", event.currentTarget.value)}
        />
      </div>

      <div className="grid gap-3">
        {saidInSection ? null : failure ? (
          <p role="alert" className="text-destructive text-sm" data-testid="apply-error">
            {t(`jobs.fastApply.errors.${failure.message}`)}
          </p>
        ) : Object.keys(errors).length > 0 ? (
          <p role="alert" className="text-destructive text-sm" data-testid="apply-error">
            {t("jobs.fastApply.errors.invalid")}
          </p>
        ) : null}
        <Button type="submit" size="lg" disabled={send.isPending || stale} data-testid="apply-submit">
          {send.isPending ? t("jobs.fastApply.sending") : t("jobs.fastApply.submit")}
        </Button>
      </div>
    </form>
  );
}

/** The error each typed field shows. */
const ERROR_NAMES: Partial<Record<keyof ApplyFields, string>> = {
  fullName: "full_name",
  email: "email",
  phone: "phone",
  phoneCountry: "phone",
  linkedinUrl: "linkedin_url",
  taxId: "tax_id",
};

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="grid gap-4 border-t pt-6">
      <h2 className="font-display text-xl font-bold tracking-tight">{title}</h2>
      {children}
    </section>
  );
}

function FieldError({ name, error }: { name: string; error?: ApplyErrorKey }) {
  const { t } = useTranslation();
  if (!error) return null;
  return (
    <p id={`apply-error-${name}`} className="text-destructive text-sm" data-testid={`apply-error-${name}`}>
      {t(`jobs.fastApply.errors.${error}`)}
    </p>
  );
}

function TextField({
  name,
  label,
  userLabel,
  optional,
  error,
  value,
  onChange,
  type = "text",
  autoComplete,
}: {
  name: string;
  label: string;
  userLabel?: boolean;
  optional?: boolean;
  error?: ApplyErrorKey;
  value: string;
  onChange: (value: string) => void;
  type?: "text" | "email" | "url";
  autoComplete?: string;
}) {
  const { t } = useTranslation();
  return (
    <div className="grid gap-1.5">
      <Label htmlFor={`apply-${name}`}>
        <span {...(userLabel ? USER_CONTENT : {})}>{label}</span>
        {optional ? <span className="text-muted-foreground font-normal">{t("jobs.fastApply.optional")}</span> : null}
      </Label>
      <Input
        id={`apply-${name}`}
        data-field={name}
        data-testid={`apply-${name}`}
        type={type}
        autoComplete={autoComplete}
        value={value}
        aria-invalid={error ? true : undefined}
        aria-describedby={error ? `apply-error-${name}` : undefined}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
      <FieldError name={name} error={error} />
    </div>
  );
}

function PhoneField({
  required,
  fields,
  error,
  onPhone,
  onCountry,
}: {
  required: boolean;
  fields: ApplyFields;
  error?: ApplyErrorKey;
  onPhone: (value: string) => void;
  onCountry: (value: string) => void;
}) {
  const { t } = useTranslation();
  const countryName = useCountryName();
  const countries = useQuery(careersCountriesQueryOptions());
  return (
    <div className="grid gap-1.5">
      <Label htmlFor="apply-phone">
        {t("jobs.fastApply.fields.phone")}
        {required ? null : <span className="text-muted-foreground font-normal">{t("jobs.fastApply.optional")}</span>}
      </Label>
      <div className="flex gap-2">
        <select
          className="border-input bg-card shadow-control focus-visible:ring-ring/50 h-11 w-1/2 min-w-0 rounded-md border px-3 text-sm outline-none focus-visible:ring-[3px]"
          aria-label={t("jobs.fastApply.fields.phoneCountry")}
          data-testid="apply-phone-country"
          value={fields.phoneCountry}
          onChange={(event) => onCountry(event.currentTarget.value)}
        >
          <option value="">{t("jobs.fastApply.jobCountry")}</option>
          {countries.data?.map(({ code }) => (
            <option key={code} value={code}>
              {countryName(code) ?? code}
            </option>
          ))}
        </select>
        <Input
          id="apply-phone"
          className="min-w-0 flex-1"
          data-field="phone"
          data-testid="apply-phone"
          type="tel"
          autoComplete="tel"
          value={fields.phone}
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? "apply-error-phone" : undefined}
          onChange={(event) => onPhone(event.currentTarget.value)}
        />
      </div>
      <FieldError name="phone" error={error} />
    </div>
  );
}
