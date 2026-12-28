/** The rules of the talent pool form, which is the application form without a job. The API stays the authority. */
import {
  type ApplicationForm,
  type ApplyErrorKey,
  type ApplyErrors,
  type ApplyFields,
  validateApplication,
} from "./fast-apply";

/** As an application, always by email, and only with the talent pool consent: without it there is nothing to keep. */
export function validateTalentPool(
  fields: ApplyFields,
  resume: File | null,
  form: Pick<ApplicationForm, "files">,
): ApplyErrors {
  const errors = validateApplication({ ...fields, usePhone: false }, resume, { ...form, knockout_questions: [] });
  if (!fields.consents.includes("talent_pool")) errors["consent-talent_pool"] = "consentRequired";
  return errors;
}

/** The failures whose application wording would speak of a job or an application. */
const OWN_MESSAGES = ["rateLimited", "closed", "csrf", "unavailable", "offline", "unknownOutcome"] as const;

export function talentPoolMessageKey(message: ApplyErrorKey) {
  const own = OWN_MESSAGES.find((key) => key === message);
  return own ? (`jobs.poolForm.errors.${own}` as const) : (`jobs.fastApply.errors.${message}` as const);
}
