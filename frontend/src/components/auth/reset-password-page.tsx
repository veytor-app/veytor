import { useState } from "react";

import { useMutation } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { zodResolver } from "@hookform/resolvers/zod";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { confirmPasswordReset, isInvalidLink } from "@/lib/account-links";
import { isApiError } from "@/lib/api-client";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { useLinkToken } from "@/lib/link-token";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { serverFieldErrors } from "@/lib/server-errors";

import { AuthCard, AuthNotice } from "./auth-card";
import { AuthLink } from "./auth-link";
import { PASSWORD_MIN_LENGTH, type ResetPasswordValues, resetPasswordSchema } from "./auth-schemas";
import { FormField } from "./form-field";
import { InvalidLinkCard } from "./invalid-link-card";

/**
 * `/auth/reset-password#token=…` (spec §7.4, §11 S7 AC 3): sets a new password with the emailed
 * link, then opens sign-in. The token comes from the fragment and goes only into the request body
 * (`link-token.ts`). A link that is unknown, expired, used, or replaced shows a translated message
 * with a way to ask for a new one.
 */
export function ResetPasswordPage() {
  const token = useLinkToken("/auth/reset-password");
  const { t } = useTranslation();
  const navigate = useNavigate();
  const form = useForm<ResetPasswordValues>({
    resolver: zodResolver(resetPasswordSchema),
    defaultValues: { password: "" },
  });
  const { errors } = form.formState;

  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  // An answer was lost: whatever a later attempt is told, the password may already be set.
  const [unconfirmed, setUnconfirmed] = useState(false);
  const mutation = useMutation({
    mutationFn: (values: ResetPasswordValues) => write(() => confirmPasswordReset(token ?? "", values.password)),
    onSuccess: () => {
      void navigate({ to: "/auth/sign-in", search: { notice: "password-reset" }, replace: true });
    },
    onError: (error) => {
      form.resetField("password");
      if (isCandidateWriteOutcomeUnknown(error)) setUnconfirmed(true);
      if (!isApiError(error)) {
        return;
      }
      const [first] = serverFieldErrors(error, ["password"], { "/new_password": "password" });
      if (first) {
        form.setError("password", { type: "server", message: `errors.fields.${first.code ?? "invalid"}` });
      }
      form.setFocus("password");
    },
  });

  if (!token) {
    return <InvalidLinkCard kind="reset" missing />;
  }
  if (mutation.isError && isInvalidLink(mutation.error)) {
    return <InvalidLinkCard kind="reset" unconfirmed={unconfirmed} />;
  }

  const onSubmit = form.handleSubmit((values) => mutation.mutate(values));
  const failed = mutation.isError && !(isApiError(mutation.error) && mutation.error.status === 422);
  const failure = isNotSent(mutation.error) ? t("errors.notSent") : t("auth.resetPassword.failed");

  return (
    <AuthCard
      testId="page-auth-reset-password"
      title={t("auth.resetPassword.title")}
      description={t("auth.resetPassword.description")}
      footer={
        // Only while the notice below carries its own sign-in link.
        failed && unconfirmed ? null : (
          <AuthLink to="/auth/sign-in" testId="auth-link-sign-in">
            {t("auth.resetPassword.backToSignIn")}
          </AuthLink>
        )
      }
    >
      <form noValidate onSubmit={onSubmit} data-testid="auth-form" className="flex flex-col gap-4">
        <FormField
          testId="password"
          label={t("auth.fields.newPassword")}
          hint={t("auth.fields.newPasswordHint", { count: PASSWORD_MIN_LENGTH })}
          type="password"
          autoComplete="new-password"
          error={errors.password}
          {...form.register("password")}
        />
        <div role="alert" aria-live="assertive">
          {failed ? (
            <AuthNotice testId="auth-error" tone="error">
              <p>{unconfirmed ? t("auth.resetPassword.unconfirmed") : failure}</p>
              {unconfirmed ? (
                <AuthLink to="/auth/sign-in" testId="auth-link-sign-in">
                  {t("auth.invalidLink.signIn")}
                </AuthLink>
              ) : null}
            </AuthNotice>
          ) : null}
        </div>
        <Button type="submit" data-testid="auth-submit" className="w-full" disabled={mutation.isPending}>
          {mutation.isPending ? t("auth.resetPassword.submitting") : t("auth.resetPassword.submit")}
        </Button>
      </form>
    </AuthCard>
  );
}
