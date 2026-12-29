/** The rules of the talent pool form, which is the application form without a job. The API stays the authority. */
import {
  type ApplicationForm,
  type ApplyErrorKey,
  type ApplyErrors,
  type ApplyFields,
  type FormLocale,
  type TalentPoolInput,
  validateApplication,
} from "./fast-apply";

/** As an application, always by email, and only with the talent pool consent: without it there is nothing to keep. */
export function validateTalentPool(
  fields: ApplyFields,
  resume: File | null,
  form: Pick<ApplicationForm, "files">,
): ApplyErrors {
  const errors = validateApplication({ ...fields, usePhone: false }, resume, { ...form, knockout_questions: [] });
  // Nothing here names a default country, and the server would silently read a national number as the unit's.
  const phone = fields.phone.trim();
  if (phone && !fields.phoneCountry && !/^(\+|00)/.test(phone)) errors.phone = "phone";
  if (!fields.consents.includes("talent_pool")) errors["consent-talent_pool"] = "consentRequired";
  return errors;
}

export function talentPoolInput(
  fields: ApplyFields,
  form: Pick<ApplicationForm, "form_revision" | "privacy">,
  locale: FormLocale,
): TalentPoolInput {
  const phone = fields.phone.trim();
  return {
    full_name: fields.fullName.trim(),
    email: fields.email.trim(),
    phone: phone || undefined,
    phone_country_code: phone && fields.phoneCountry ? fields.phoneCountry : undefined,
    linkedin_url: fields.linkedinUrl.trim() || undefined,
    locale,
    form_revision: form.form_revision,
    consents: form.privacy.purposes
      .filter(({ purpose }) => fields.consents.includes(purpose))
      .map(({ purpose, notice }) => ({ purpose, notice_version: notice.version, notice_sha256: notice.sha256 })),
    privacy_notice: {
      version: form.privacy.privacy_notice.version,
      sha256: form.privacy.privacy_notice.sha256,
    },
    website: fields.website,
  };
}

/** The failures whose application wording would speak of a job or an application. */
const OWN_MESSAGES = [
  "rateLimited",
  "closed",
  "formChanged",
  "csrf",
  "unavailable",
  "offline",
  "unknownOutcome",
] as const;

export function talentPoolMessageKey(message: ApplyErrorKey) {
  const own = OWN_MESSAGES.find((key) => key === message);
  return own ? (`jobs.poolForm.errors.${own}` as const) : (`jobs.fastApply.errors.${message}` as const);
}
