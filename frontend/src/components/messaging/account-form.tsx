import type { UseFormReturn } from "react-hook-form";
import { Controller } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { useErrorText } from "@/components/jobs/form-controls";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import {
  ACCOUNT_KINDS,
  type AccountFormValues,
  EDITED_TEMPLATES,
  MAX_DISPLAY_NAME_CHARS,
  MAX_SECRET_CHARS,
  type MessagingAccount,
} from "@/lib/messaging";

const CODE_INPUT = { autoComplete: "off", spellCheck: false, translate: "no" } as const;

/**
 * The fields of an account, new or stored (spec §9 S5 AC 1). A stored account's secrets are never
 * shown: an empty field keeps them.
 */
export function AccountFields({
  form,
  account,
}: {
  form: UseFormReturn<AccountFormValues>;
  account: MessagingAccount | undefined;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { errors } = form.formState;
  const kind = account?.kind ?? form.watch("kind");
  const whatsapp = kind === "whatsapp";
  const secretHint = account ? t("settings.messaging.form.keepSecret") : undefined;

  const text = (
    name: "display_name" | "sender_id" | "provider_account_id" | "access_secret" | "webhook_secret",
    label: string,
    options: { hint?: string | undefined; secret?: boolean; maxLength?: number } = {},
  ) => (
    <FieldShell testId={name} label={label} hint={options.hint} error={errorText(errors[name]?.message)}>
      {(control) => (
        <Input
          {...control}
          {...CODE_INPUT}
          // `new-password` keeps password managers from filling a provider secret.
          {...(options.secret ? { type: "password", autoComplete: "new-password" } : {})}
          maxLength={options.maxLength}
          data-testid={`field-${name}`}
          {...form.register(name)}
        />
      )}
    </FieldShell>
  );

  return (
    <>
      {account ? null : (
        <FieldShell testId="kind" label={t("settings.messaging.form.kind")}>
          {(control) => (
            <Controller
              control={form.control}
              name="kind"
              render={({ field }) => (
                <Select value={field.value} onValueChange={field.onChange}>
                  <SelectTrigger {...control} ref={field.ref} className="w-full" data-testid="field-kind">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper">
                    {ACCOUNT_KINDS.map((option) => (
                      <SelectItem key={option} value={option} data-testid={`kind-option-${option}`}>
                        {t(`settings.messaging.kinds.${option}`)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            />
          )}
        </FieldShell>
      )}
      {text("display_name", t("settings.messaging.form.displayName"), { maxLength: MAX_DISPLAY_NAME_CHARS })}
      {text("sender_id", t(`settings.messaging.form.senderId.${kind}`))}
      {text("provider_account_id", t(`settings.messaging.form.providerAccountId.${kind}`))}
      {text("access_secret", t(`settings.messaging.form.accessSecret.${kind}`), {
        secret: true,
        hint: secretHint,
        maxLength: MAX_SECRET_CHARS,
      })}
      {whatsapp ? (
        <>
          {text("webhook_secret", t("settings.messaging.form.appSecret"), {
            secret: true,
            hint: secretHint,
            maxLength: MAX_SECRET_CHARS,
          })}
          {EDITED_TEMPLATES.map((set) => (
            <fieldset key={set} className="flex flex-col gap-3 border-t pt-4" data-testid={`template-${set}`}>
              <legend className="sr-only">{t(`settings.messaging.form.templates.${set}`)}</legend>
              <p aria-hidden="true" className="text-sm font-semibold">
                {t(`settings.messaging.form.templates.${set}`)}
              </p>
              {(["name", "en_us", "pt_br"] as const).map((member) => (
                <FieldShell
                  key={member}
                  testId={`${set}-${member}`}
                  label={t(`settings.messaging.form.templates.${member}`)}
                  error={errorText(errors.templates?.[set]?.[member]?.message)}
                >
                  {(control) => (
                    <Input
                      {...control}
                      {...CODE_INPUT}
                      data-testid={`field-${set}-${member}`}
                      {...form.register(`templates.${set}.${member}`)}
                    />
                  )}
                </FieldShell>
              ))}
            </fieldset>
          ))}
        </>
      ) : null}
    </>
  );
}
