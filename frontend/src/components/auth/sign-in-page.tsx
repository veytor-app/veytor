import { useEffect, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useSearch } from "@tanstack/react-router";

import { zodResolver } from "@hookform/resolvers/zod";
import { CircleAlert, KeyRound } from "lucide-react";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { readPreference, STORAGE_KEYS, writePreference } from "@/lib/preferences";
import { safeRedirectPath, ssoRedirectPath } from "@/lib/safe-redirect";
import { signIn } from "@/lib/session";
import { editionQueryOptions, type SsoErrorResult, startSso } from "@/lib/sso";

import { AuthCard, AuthNotice } from "./auth-card";
import { AuthLink } from "./auth-link";
import { type SignInValues, signInSchema } from "./auth-schemas";
import { FormField } from "./form-field";
import { signInError, ssoStartError } from "./sign-in-error";

/**
 * Sign-in with organization, email, and password (spec §11 S2, AC 2 and AC 3). The organization
 * field starts with the last slug signed in to on this device. Success opens the `redirect` path,
 * if it is on this origin, else the Overview. After a password reset, a notice says the new
 * password is set (spec §11 S7 AC 3).
 */
export function SignInPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { redirect, notice, sso_error: ssoErrorParam } = useSearch({ from: "/auth/sign-in" });
  const form = useForm<SignInValues>({
    resolver: zodResolver(signInSchema),
    defaultValues: { organization: readPreference(STORAGE_KEYS.organization) ?? "", email: "", password: "" },
  });
  const { errors } = form.formState;
  // SSO is offered only when the API says it is the Enterprise build; if that cannot be read, the
  // password form is all the page shows.
  const edition = useQuery(editionQueryOptions());
  const ssoOffered = edition.data === "enterprise";

  // The result of an SSO sign-in shows once: it is kept here and removed from the address bar.
  const [ssoResult, setSsoResult] = useState<SsoErrorResult | undefined>(ssoErrorParam);
  useEffect(() => {
    if (ssoErrorParam) {
      setSsoResult(ssoErrorParam);
      void navigate({
        to: "/auth/sign-in",
        search: { ...(redirect ? { redirect } : {}), ...(notice ? { notice } : {}) },
        replace: true,
      });
    }
  }, [ssoErrorParam, redirect, notice, navigate]);

  const mutation = useMutation({
    mutationFn: (values: SignInValues) =>
      signIn(queryClient, {
        organization_slug: values.organization,
        email: values.email,
        password: values.password,
      }),
    onSuccess: (me) => {
      writePreference(STORAGE_KEYS.organization, me.organization.slug);
      void navigate({ href: safeRedirectPath(redirect) ?? "/", replace: true });
    },
    onError: () => {
      // The password is never kept after a failed attempt; the user types it again.
      form.resetField("password");
      form.setFocus("password");
    },
  });

  const ssoMutation = useMutation({
    mutationFn: (values: Pick<SignInValues, "organization" | "email">) => {
      const target = ssoRedirectPath(redirect);
      return startSso({
        organization_slug: values.organization,
        email: values.email,
        ...(target ? { redirect: target } : {}),
      });
    },
    onSuccess: (authorizationUrl, { organization }) => {
      writePreference(STORAGE_KEYS.organization, organization);
      window.location.assign(authorizationUrl);
    },
  });

  const resetSso = ssoMutation.reset;
  useEffect(() => {
    const restore = (event: PageTransitionEvent) => {
      if (event.persisted) resetSso();
    };
    window.addEventListener("pageshow", restore);
    return () => window.removeEventListener("pageshow", restore);
  }, [resetSso]);

  // SSO needs only the organization and the email: the password is not checked.
  const onSsoClick = async () => {
    setSsoResult(undefined);
    mutation.reset();
    const valid = await form.trigger(["organization", "email"]);
    if (!valid) {
      return;
    }
    const { organization, email } = form.getValues();
    ssoMutation.mutate({ organization: organization.trim(), email: email.trim() });
  };

  const onSubmit = form.handleSubmit((values) => {
    ssoMutation.reset();
    mutation.mutate(values);
  });
  const failure = mutation.isError
    ? signInError(mutation.error)
    : ssoMutation.isError
      ? ssoStartError(ssoMutation.error)
      : null;

  return (
    <AuthCard
      testId="page-auth-sign-in"
      title={t("auth.signIn.title")}
      description={t("auth.signIn.description")}
      footer={<span data-testid="auth-no-account">{t("auth.signIn.noAccount")}</span>}
    >
      {notice === "password-reset" ? (
        <div role="status" aria-live="polite">
          <AuthNotice testId="sign-in-notice">
            <p>{t("auth.signIn.passwordResetNotice")}</p>
          </AuthNotice>
        </div>
      ) : null}
      {ssoResult ? (
        <div role="alert" aria-live="assertive">
          <AuthNotice testId="sso-result" tone="error">
            <p>{t(`auth.signIn.sso.results.${ssoResult}`)}</p>
          </AuthNotice>
        </div>
      ) : null}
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
        <FormField
          testId="password"
          label={t("auth.fields.password")}
          type="password"
          autoComplete="current-password"
          error={errors.password}
          {...form.register("password")}
        />
        <div className="-mt-1 flex justify-end text-sm">
          <AuthLink to="/auth/forgot-password" testId="auth-link-forgot-password">
            {t("auth.signIn.forgotPasswordLink")}
          </AuthLink>
        </div>
        {/* Always in the DOM, so screen readers announce a message when it appears. */}
        <div role="alert" aria-live="assertive">
          {failure ? (
            <p
              data-testid="auth-error"
              className="bg-card text-destructive border-destructive/40 flex items-start gap-2 rounded-md border p-3 text-sm"
            >
              <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
              <span>
                {failure.key === "auth.signIn.errors.rateLimited"
                  ? t(failure.key, { count: failure.count })
                  : t(failure.key)}
              </span>
            </p>
          ) : null}
        </div>
        <Button type="submit" data-testid="auth-submit" className="w-full" disabled={mutation.isPending}>
          {mutation.isPending ? t("auth.signIn.submitting") : t("auth.signIn.submit")}
        </Button>
        {ssoOffered ? (
          <Button
            type="button"
            variant="outline"
            data-testid="sso-sign-in"
            className="w-full"
            disabled={ssoMutation.isPending || ssoMutation.isSuccess}
            onClick={() => void onSsoClick()}
          >
            <KeyRound size={16} strokeWidth={1.75} aria-hidden="true" />
            {ssoMutation.isPending || ssoMutation.isSuccess
              ? t("auth.signIn.sso.starting")
              : t("auth.signIn.sso.action")}
          </Button>
        ) : null}
      </form>
    </AuthCard>
  );
}
