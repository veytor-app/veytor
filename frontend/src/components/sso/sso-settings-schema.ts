import type { ParseKeys } from "i18next";
import { z } from "zod";

import {
  MAX_ALLOWED_DOMAINS,
  MAX_CLIENT_ID_CHARS,
  MAX_CLIENT_SECRET_CHARS,
  MAX_ISSUER_CHARS,
  type SsoFormValues,
} from "@/lib/sso";

/**
 * The SSO form (spec §9.2.2). The browser checks presence and length; the API validates the issuer
 * (address, discovery) and the domains, and answers with error codes the form translates. Whether
 * the secret is required depends on the stored configuration, so the page checks it on submit
 * (`secretRule`). Messages are translation keys.
 */
export const ssoSettingsSchema = z.object({
  issuer: z
    .string()
    .trim()
    .min(1, { error: "settings.sso.validation.issuerRequired" satisfies ParseKeys })
    .max(MAX_ISSUER_CHARS, { error: "errors.fields.issuer.invalid_url" satisfies ParseKeys }),
  client_id: z
    .string()
    .min(1, { error: "settings.sso.validation.clientIdRequired" satisfies ParseKeys })
    .max(MAX_CLIENT_ID_CHARS, { error: "errors.fields.client_id.invalid" satisfies ParseKeys }),
  client_secret: z
    .string()
    .max(MAX_CLIENT_SECRET_CHARS, { error: "errors.fields.client_secret.invalid" satisfies ParseKeys }),
  allowed_email_domains: z
    .array(z.string())
    .min(1, { error: "errors.fields.allowed_email_domains.required" satisfies ParseKeys })
    .max(MAX_ALLOWED_DOMAINS, { error: "errors.fields.allowed_email_domains.too_many" satisfies ParseKeys }),
  enabled: z.boolean(),
}) satisfies z.ZodType<SsoFormValues>;
