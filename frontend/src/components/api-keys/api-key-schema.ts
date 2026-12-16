import type { ParseKeys } from "i18next";
import { z } from "zod";

import { type ApiKeyFormValues, CREATE_API_KEY_ROLES, isUnitApiKeyRole, MAX_NAME_CHARS } from "@/lib/api-keys";

/**
 * The create-key form (spec §7.7): a name of 1 to 80 characters without control characters, a
 * grant (organization-wide `admin`, or a unit role with its business unit), and an optional future
 * expiry. The browser checks what it can here; the API revalidates and answers with error codes
 * the form translates. Messages are translation keys.
 */
export const apiKeySchema = z
  .object({
    name: z
      .string()
      .trim()
      .min(1, { error: "settings.apiKeys.validation.nameRequired" satisfies ParseKeys })
      .max(MAX_NAME_CHARS, { error: "settings.apiKeys.validation.nameTooLong" satisfies ParseKeys })
      .refine(
        (value) =>
          [...value].every((char) => {
            const code = char.codePointAt(0) ?? 0;
            return code > 0x1f && code !== 0x7f;
          }),
        {
          error: "settings.apiKeys.validation.nameControlCharacters" satisfies ParseKeys,
        },
      ),
    role: z.enum(CREATE_API_KEY_ROLES),
    business_unit_id: z.string(),
    expires_at: z
      .string()
      .refine((value) => value === "" || (!Number.isNaN(Date.parse(value)) && new Date(value).getTime() > Date.now()), {
        error: "settings.apiKeys.validation.expiryInPast" satisfies ParseKeys,
      }),
  })
  .superRefine((values, ctx) => {
    if (isUnitApiKeyRole(values.role) && values.business_unit_id === "") {
      ctx.addIssue({
        code: "custom",
        path: ["business_unit_id"],
        message: "settings.apiKeys.validation.unitRequired" satisfies ParseKeys,
      });
    }
  });

export type ApiKeyFormInput = z.input<typeof apiKeySchema>;

/** The form's starting values: an organization-wide admin grant, no expiry. */
export function emptyApiKeyForm(defaultUnitId: string): ApiKeyFormValues {
  return { name: "", role: "admin", business_unit_id: defaultUnitId, expires_at: "" };
}
