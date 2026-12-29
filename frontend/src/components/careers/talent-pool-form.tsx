import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";

import { useMutation } from "@tanstack/react-query";

import { ArrowLeft } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import {
  type ApplicationForm,
  type ApplicationReceipt,
  type ApplyErrors,
  type ApplyFields,
  EMPTY_FIELDS,
  type FormLocale,
  isSubmitOutcomeUnknown,
  readShownText,
  submitFailure,
} from "@/lib/fast-apply";
import { onlineWrites } from "@/lib/not-sent";
import { talentPoolMessageKey, validateTalentPool } from "@/lib/talent-pool-form";

import {
  ConsentChoice,
  Honeypot,
  PhoneField,
  PrivacyNotice,
  ResumeField,
  Section,
  TextField,
} from "./application-parts";

/** The error each typed field shows. */
const ERROR_NAMES: Partial<Record<keyof ApplyFields, string>> = {
  fullName: "full_name",
  email: "email",
  phone: "phone",
  phoneCountry: "phone",
  linkedinUrl: "linkedin_url",
};

export function TalentPoolForm({
  siteHref,
  locale,
  textLocale,
  form,
  stale,
  loadError,
  submit,
  reload,
  onSent,
}: {
  siteHref: string;
  locale: FormLocale;
  /** The language of the texts in `form`, which lags `locale` while `stale`. */
  textLocale: FormLocale;
  form: Pick<ApplicationForm, "files" | "form_revision" | "privacy">;
  stale: boolean;
  loadError: ReactNode;
  submit: (fields: ApplyFields, resume: File) => Promise<ApplicationReceipt>;
  reload: () => Promise<unknown>;
  onSent: (receipt: ApplicationReceipt) => void;
}) {
  const { t } = useTranslation();
  const [fields, setFields] = useState<ApplyFields>(EMPTY_FIELDS);
  const [resume, setResume] = useState<File | null>(null);
  const [errors, setErrors] = useState<ApplyErrors>({});
  const [shown, setShown] = useState(() => readShownText(null, form, locale).shown);
  const [noticeChanged, setNoticeChanged] = useState(false);
  // Compared while rendering, so a choice made on an older text is never sent with the new one's identity.
  const read = stale ? null : readShownText(shown, form, locale);
  if (read?.isNew) {
    setShown(read.shown);
    if (read.noticeChanged) {
      setFields((value) => ({ ...value, consents: [] }));
      setNoticeChanged(true);
    }
  }

  // A submission whose answer was lost stays unknown, whatever a later offline attempt does.
  const [write] = useState(() => onlineWrites(isSubmitOutcomeUnknown));
  const send = useMutation({
    mutationFn: (file: File) => write(() => submit(fields, file)),
    onSuccess: onSent,
    onError: async (error) => {
      const failure = submitFailure(error);
      setErrors(failure.fields);
      if (failure.reload) {
        setFields((value) => ({ ...value, consents: [] }));
        await reload();
      }
    },
  });
  const failure = send.isError ? submitFailure(send.error) : null;

  // The consent section says why it has to be chosen again, and takes the focus from Send.
  const saidInSection = failure?.reload === "notice-changed" && noticeChanged;
  const sectionMessage = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    if (saidInSection) sectionMessage.current?.focus();
  }, [saidInSection]);

  /** A field the person is correcting no longer shows what was wrong with it. */
  function clearError(name: string) {
    setErrors(({ [name]: _corrected, ...rest }) => rest);
  }

  function set<Key extends keyof ApplyFields>(key: Key, value: ApplyFields[Key]) {
    setFields((current) => ({ ...current, [key]: value }));
    const name = ERROR_NAMES[key];
    if (name) clearError(name);
  }

  function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (send.isPending || stale) return;
    const found = validateTalentPool(fields, resume, form);
    setErrors(found);
    setNoticeChanged(false);
    send.reset();
    if (Object.keys(found).length === 0 && resume) {
      send.mutate(resume);
      return;
    }
    event.currentTarget.querySelector<HTMLElement>(`[data-field="${Object.keys(found)[0]}"]`)?.focus();
  }

  const { controller, purposes } = form.privacy;
  return (
    <form className="mx-auto grid max-w-xl gap-8" data-testid="pool-form" noValidate onSubmit={onSubmit}>
      <header className="grid gap-2 border-b pb-5">
        <Button asChild size="sm" variant="ghost" className="-ms-2 w-fit">
          <a href={siteHref} data-testid="pool-back">
            <ArrowLeft aria-hidden="true" size={16} strokeWidth={1.75} />
            {t("jobs.poolForm.back")}
          </a>
        </Button>
        <p className="text-muted-foreground text-sm" {...USER_CONTENT}>
          {controller.display_name}
        </p>
        <h1 className="font-display text-2xl font-semibold tracking-tight">{t("jobs.poolForm.title")}</h1>
        <p className="text-muted-foreground">{t("jobs.poolForm.intro")}</p>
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
        <TextField
          name="email"
          type="email"
          label={t("jobs.fastApply.fields.email")}
          error={errors.email}
          autoComplete="email"
          value={fields.email}
          onChange={(value) => set("email", value)}
        />
        <PhoneField
          required={false}
          fields={fields}
          error={errors.phone}
          countryPlaceholder={t("jobs.fastApply.fields.phoneCountry")}
          onPhone={(value) => set("phone", value)}
          onCountry={(value) => set("phoneCountry", value)}
        />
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
        <ResumeField
          maxBytes={form.files.max_bytes}
          error={errors.resume}
          onChange={(file) => {
            setResume(file);
            clearError("resume");
          }}
        />
      </div>

      <Section title={t("jobs.fastApply.privacy")}>
        {noticeChanged ? (
          <p
            ref={sectionMessage}
            tabIndex={-1}
            role="alert"
            className="text-destructive text-sm"
            data-testid="pool-notice-changed"
          >
            {t("jobs.fastApply.errors.noticeChanged")}
          </p>
        ) : null}
        <PrivacyNotice privacy={form.privacy} textLocale={textLocale} />
        {purposes.map((item) => (
          <ConsentChoice
            key={item.purpose}
            item={item}
            label={t(`jobs.poolForm.purposes.${item.purpose}`)}
            textLocale={textLocale}
            checked={fields.consents.includes(item.purpose)}
            error={errors[`consent-${item.purpose}`]}
            onChange={(checked) => {
              set(
                "consents",
                checked
                  ? [...fields.consents, item.purpose]
                  : fields.consents.filter((value) => value !== item.purpose),
              );
              clearError(`consent-${item.purpose}`);
              setNoticeChanged(false);
              if (failure?.reload === "notice-changed") send.reset();
            }}
          />
        ))}
        <p className="text-muted-foreground text-xs">{t("jobs.poolForm.consentHint")}</p>
      </Section>

      <Honeypot value={fields.website} onChange={(value) => set("website", value)} />

      <div className="grid gap-3">
        {saidInSection ? null : failure ? (
          <p role="alert" className="text-destructive text-sm" data-testid="pool-error">
            {t(talentPoolMessageKey(failure.message))}
          </p>
        ) : Object.keys(errors).length > 0 ? (
          <p role="alert" className="text-destructive text-sm" data-testid="pool-error">
            {t("jobs.fastApply.errors.invalid")}
          </p>
        ) : null}
        <Button type="submit" size="lg" disabled={send.isPending || stale} data-testid="pool-submit">
          {send.isPending ? t("jobs.fastApply.sending") : t("jobs.poolForm.submit")}
        </Button>
      </div>
    </form>
  );
}
