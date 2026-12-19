import { useMutation } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { AuthCard, AuthNotice } from "@/components/auth/auth-card";
import { type PortalLinkValues, portalLinkSchema } from "@/components/auth/auth-schemas";
import { FormField } from "@/components/auth/form-field";
import { Button } from "@/components/ui/button";
import { requestPortalLink } from "@/lib/portal";

/** Why the request form shows: a first visit, a refused or spent link, a sign-out, or an ended session. */
export type PortalRequestReason =
  | "visit"
  | "invalid-link"
  | "link-consumed"
  | "signed-out"
  | "session-ended"
  | "organization-mismatch";

/**
 * `/privacy/{organization_slug}` without a portal session (spec §7.3, §9 S4 AC 1): asks for an
 * email and always shows the same confirmation, whatever the API answers. The page never tells
 * whether the organization or a candidate with that email exists (decision B1).
 */
export function PortalRequestCard({
  organizationSlug,
  reason = "visit",
}: {
  organizationSlug: string;
  reason?: PortalRequestReason;
}) {
  const { t } = useTranslation();
  const form = useForm<PortalLinkValues>({
    resolver: zodResolver(portalLinkSchema),
    defaultValues: { email: "" },
  });
  const { errors } = form.formState;
  const mutation = useMutation({
    mutationFn: (values: PortalLinkValues) =>
      requestPortalLink({ organization_slug: organizationSlug, email: values.email }),
  });
  const onSubmit = form.handleSubmit((values) => mutation.mutate(values));
  const sent = mutation.isSuccess;

  return (
    <AuthCard
      testId="page-privacy-request"
      title={t("privacy.request.title")}
      description={t("privacy.request.description")}
    >
      {reason === "invalid-link" && !sent ? (
        <div role="alert" aria-live="assertive">
          <AuthNotice testId="privacy-invalid-link" tone="error">
            <p className="font-medium">{t("privacy.request.invalidLinkTitle")}</p>
            <p>{t("privacy.request.invalidLinkDescription")}</p>
          </AuthNotice>
        </div>
      ) : null}
      {reason === "link-consumed" && !sent ? (
        <div role="alert" aria-live="assertive">
          <AuthNotice testId="privacy-link-consumed" tone="error">
            <p className="font-medium">{t("privacy.request.linkConsumedTitle")}</p>
            <p>{t("privacy.request.linkConsumedDescription")}</p>
          </AuthNotice>
        </div>
      ) : null}
      {reason === "signed-out" && !sent ? (
        <div role="status" aria-live="polite">
          <AuthNotice testId="privacy-signed-out">
            <p>{t("privacy.request.signedOut")}</p>
          </AuthNotice>
        </div>
      ) : null}
      {reason === "session-ended" && !sent ? (
        <div role="alert" aria-live="assertive">
          <AuthNotice testId="privacy-session-ended">
            <p>{t("privacy.request.sessionEnded")}</p>
          </AuthNotice>
        </div>
      ) : null}
      {reason === "organization-mismatch" && !sent ? (
        <div role="alert">
          <AuthNotice testId="privacy-organization-mismatch" tone="error">
            <p>{t("privacy.request.organizationMismatch")}</p>
          </AuthNotice>
        </div>
      ) : null}
      {/* Always in the DOM, so screen readers announce the confirmation when it appears. */}
      <div role="status" aria-live="polite">
        {sent ? (
          <AuthNotice testId="privacy-request-confirmation">
            <p className="font-medium">{t("privacy.request.sentTitle")}</p>
            <p>{t("privacy.request.sentDescription")}</p>
          </AuthNotice>
        ) : null}
      </div>
      {sent ? null : (
        <form noValidate onSubmit={onSubmit} data-testid="privacy-request-form" className="flex flex-col gap-4">
          <FormField
            testId="email"
            label={t("auth.fields.email")}
            hint={t("privacy.request.emailHint")}
            type="email"
            autoComplete="email"
            inputMode="email"
            error={errors.email}
            {...form.register("email")}
          />
          <Button type="submit" data-testid="privacy-request-submit" className="w-full" disabled={mutation.isPending}>
            {mutation.isPending ? t("privacy.request.submitting") : t("privacy.request.submit")}
          </Button>
        </form>
      )}
    </AuthCard>
  );
}
