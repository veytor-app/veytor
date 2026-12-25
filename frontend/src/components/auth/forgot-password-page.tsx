import { onlineManager, useMutation } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { requestPasswordReset } from "@/lib/account-links";
import { readPreference, resolveLocale, STORAGE_KEYS } from "@/lib/preferences";

import { AuthCard, AuthNotice } from "./auth-card";
import { AuthLink } from "./auth-link";
import { type ForgotPasswordValues, forgotPasswordSchema } from "./auth-schemas";
import { FormField } from "./form-field";

/**
 * `/auth/forgot-password` (spec §11 S7 AC 3): organization and email, then always the same
 * confirmation, whatever the API answers (`202`, `429`, an error, or nothing). The page never
 * tells whether the account exists. The organization starts with the last slug signed in to on
 * this device, as on sign-in.
 */
export function ForgotPasswordPage() {
  const { t, i18n } = useTranslation();
  const form = useForm<ForgotPasswordValues>({
    resolver: zodResolver(forgotPasswordSchema),
    defaultValues: { organization: readPreference(STORAGE_KEYS.organization) ?? "", email: "" },
  });
  const { errors } = form.formState;
  const mutation = useMutation({
    // The request never rejects, so offline it would show the confirmation for a request never sent.
    mutationFn: async (values: ForgotPasswordValues) => {
      if (!onlineManager.isOnline()) throw new Error("Offline: nothing was sent");
      await requestPasswordReset({
        organization_slug: values.organization,
        email: values.email,
        locale: resolveLocale(i18n.resolvedLanguage ?? null),
      });
    },
  });
  const onSubmit = form.handleSubmit((values) => mutation.mutate(values));
  const sent = mutation.isSuccess;

  return (
    <AuthCard
      testId="page-auth-forgot-password"
      title={t("auth.forgotPassword.title")}
      description={t("auth.forgotPassword.description")}
      footer={
        <AuthLink to="/auth/sign-in" testId="auth-link-sign-in">
          {t("auth.forgotPassword.backToSignIn")}
        </AuthLink>
      }
    >
      {/* Always in the DOM, so screen readers announce the confirmation when it appears. */}
      <div role="status" aria-live="polite">
        {sent ? (
          <AuthNotice testId="forgot-password-confirmation">
            <p className="font-medium">{t("auth.forgotPassword.sentTitle")}</p>
            <p>{t("auth.forgotPassword.sentDescription")}</p>
          </AuthNotice>
        ) : null}
      </div>
      <div className="empty:hidden" role="alert">
        {mutation.isError ? (
          <AuthNotice testId="forgot-password-offline" tone="error">
            <p>{t("auth.forgotPassword.offline")}</p>
          </AuthNotice>
        ) : null}
      </div>
      {sent ? null : (
        <form noValidate onSubmit={onSubmit} data-testid="auth-form" className="flex flex-col gap-4">
          <FormField
            testId="organization"
            label={t("auth.fields.organization")}
            hint={t("auth.fields.organizationHint")}
            type="text"
            autoComplete="organization"
            autoCapitalize="none"
            spellCheck={false}
            error={errors.organization}
            {...form.register("organization")}
          />
          <FormField
            testId="email"
            label={t("auth.fields.email")}
            type="email"
            autoComplete="email"
            inputMode="email"
            error={errors.email}
            {...form.register("email")}
          />
          <Button type="submit" data-testid="auth-submit" className="w-full" disabled={mutation.isPending}>
            {mutation.isPending ? t("auth.forgotPassword.submitting") : t("auth.forgotPassword.submit")}
          </Button>
        </form>
      )}
    </AuthCard>
  );
}
