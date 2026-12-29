/** The parts of a public careers form: contact, resume, notices and consent. */
import type { ReactNode } from "react";

import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { useCountryName } from "@/components/business-units/use-country-name";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { NoticeText } from "@/components/privacy/notice-text";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import type { ApplicationForm, ApplyErrorKey, ApplyFields, FormLocale } from "@/lib/fast-apply";
import { careersCountriesQueryOptions } from "@/lib/jobs/careers";

export function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="grid gap-4 border-t pt-6">
      <h2 className="font-display text-xl font-bold tracking-tight">{title}</h2>
      {children}
    </section>
  );
}

export function FieldError({ name, error }: { name: string; error?: ApplyErrorKey }) {
  const { t } = useTranslation();
  if (!error) return null;
  return (
    <p id={`apply-error-${name}`} className="text-destructive text-sm" data-testid={`apply-error-${name}`}>
      {t(`jobs.fastApply.errors.${error}`)}
    </p>
  );
}

export function TextField({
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

export function PhoneField({
  required,
  fields,
  error,
  countryPlaceholder,
  onPhone,
  onCountry,
}: {
  required: boolean;
  fields: ApplyFields;
  error?: ApplyErrorKey;
  /** What the empty country choice says. A form without a job has no job's country. */
  countryPlaceholder?: string;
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
          <option value="">{countryPlaceholder ?? t("jobs.fastApply.jobCountry")}</option>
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

export function ResumeField({
  maxBytes,
  error,
  onChange,
}: {
  maxBytes: number;
  error?: ApplyErrorKey;
  onChange: (file: File | null) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="grid gap-1.5">
      <Label htmlFor="apply-resume">{t("jobs.fastApply.fields.resume")}</Label>
      <Input
        id="apply-resume"
        data-field="resume"
        data-testid="apply-resume"
        type="file"
        accept=".pdf,.docx,.jpg,.jpeg,.png,application/pdf,image/jpeg,image/png"
        aria-invalid={error ? true : undefined}
        aria-describedby={error ? "apply-resume-hint apply-error-resume" : "apply-resume-hint"}
        onChange={(event) => onChange(event.currentTarget.files?.[0] ?? null)}
      />
      <p id="apply-resume-hint" className="text-muted-foreground text-xs">
        {t("jobs.fastApply.resumeHint", { megabytes: Math.floor(maxBytes / 1_048_576) })}
      </p>
      <FieldError name="resume" error={error} />
    </div>
  );
}

export function PrivacyNotice({
  privacy,
  textLocale,
}: {
  privacy: ApplicationForm["privacy"];
  textLocale: FormLocale;
}) {
  const { t } = useTranslation();
  return (
    <>
      <details className="group grid gap-2" data-testid="apply-privacy-notice">
        <summary className="cursor-pointer text-sm underline underline-offset-4">
          {t("jobs.fastApply.readNotice", { organization: privacy.controller.display_name })}
        </summary>
        <NoticeText
          className="mt-2"
          text={privacy.privacy_notice.text}
          lang={textLocale}
          testId="apply-privacy-notice-text"
          label={t("jobs.fastApply.privacy")}
        />
      </details>
      {privacy.controller.privacy_contact_email ? (
        <p className="text-muted-foreground text-xs break-all">
          {t("jobs.fastApply.privacyContact")}{" "}
          <a className="underline underline-offset-4" href={`mailto:${privacy.controller.privacy_contact_email}`}>
            {privacy.controller.privacy_contact_email}
          </a>
        </p>
      ) : null}
    </>
  );
}

export function ConsentChoice({
  item: { purpose, notice },
  label,
  textLocale,
  checked,
  error,
  onChange,
}: {
  item: ApplicationForm["privacy"]["purposes"][number];
  label: string;
  textLocale: FormLocale;
  checked: boolean;
  error?: ApplyErrorKey;
  onChange: (checked: boolean) => void;
}) {
  return (
    <div className="grid gap-2 rounded-md border p-3">
      <div className="flex items-start gap-2">
        <Checkbox
          id={`apply-consent-${purpose}`}
          data-testid={`apply-consent-${purpose}`}
          className="mt-0.5"
          checked={checked}
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? `apply-error-consent-${purpose}` : undefined}
          data-field={`consent-${purpose}`}
          onCheckedChange={(value) => onChange(value === true)}
        />
        <Label htmlFor={`apply-consent-${purpose}`} className="leading-snug">
          {label}
        </Label>
      </div>
      <NoticeText
        className="border-0 bg-transparent p-0 pl-6"
        text={notice.text}
        lang={textLocale}
        testId={`apply-consent-${purpose}-notice`}
        label={label}
        headingOffset={3}
      />
      <FieldError name={`consent-${purpose}`} error={error} />
    </div>
  );
}

export function Honeypot({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  return (
    // The honeypot: off screen and out of the tab order, so only a script fills it.
    <div aria-hidden="true" className="absolute -left-[9999px]">
      <input
        tabIndex={-1}
        autoComplete="off"
        name="website"
        value={value}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </div>
  );
}
