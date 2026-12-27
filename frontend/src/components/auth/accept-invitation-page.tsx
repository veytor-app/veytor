import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { zodResolver } from "@hookform/resolvers/zod";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { acceptInvitation, isInvalidLink, lookUpInvitation } from "@/lib/account-links";
import { isApiError } from "@/lib/api-client";
import { CONFLICT_TYPE } from "@/lib/business-units";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { useLinkToken } from "@/lib/link-token";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { STORAGE_KEYS, writePreference } from "@/lib/preferences";
import { serverFieldErrors } from "@/lib/server-errors";

import { AuthCard, AuthNotice } from "./auth-card";
import { AuthLink } from "./auth-link";
import { type AcceptInvitationValues, acceptInvitationSchema, PASSWORD_MIN_LENGTH } from "./auth-schemas";
import { FormField } from "./form-field";
import { InvalidLinkCard } from "./invalid-link-card";

/** The organization's name and the invited email: the organization's data, not app copy. */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

/**
 * The lookup is the only query of this page. Its key does not hold the token, and the answer is
 * dropped as soon as the page closes, so the token stays in this component only.
 */
const LOOKUP_QUERY_KEY = ["invitation-lookup"] as const;

/**
 * `/auth/accept-invitation#token=…` (spec §7.5, §11 S7 AC 2): reads the token from the fragment,
 * looks the invitation up with the token in the request body, shows the organization and the
 * email, and takes a display name and a password. Accepting signs the new user in and opens the
 * Overview. An invalid link shows a translated message with a link to sign-in.
 */
export function AcceptInvitationPage() {
  const token = useLinkToken("/auth/accept-invitation");
  const { t } = useTranslation();
  const lookup = useQuery({
    queryKey: LOOKUP_QUERY_KEY,
    queryFn: ({ signal }) => lookUpInvitation(token ?? "", signal),
    enabled: token !== null,
    gcTime: 0,
    staleTime: Number.POSITIVE_INFINITY,
    refetchOnWindowFocus: false,
  });

  if (!token) {
    return <InvalidLinkCard kind="invitation" missing />;
  }
  if (lookup.isError && isInvalidLink(lookup.error)) {
    return <InvalidLinkCard kind="invitation" />;
  }
  if (lookup.isError) {
    return (
      <AuthCard
        testId="page-auth-accept-invitation"
        title={t("auth.acceptInvitation.title")}
        description={t("auth.acceptInvitation.lookupFailedDescription")}
      >
        <div role="alert" aria-live="assertive">
          <AuthNotice testId="auth-error" tone="error">
            <p>{t("auth.acceptInvitation.lookupFailed")}</p>
          </AuthNotice>
        </div>
        <Button
          variant="outline"
          onClick={() => void lookup.refetch()}
          data-testid="invitation-lookup-retry"
          className="w-full"
        >
          {t("auth.acceptInvitation.retry")}
        </Button>
      </AuthCard>
    );
  }
  if (!lookup.data) {
    return (
      <AuthCard
        testId="page-auth-accept-invitation"
        title={t("auth.acceptInvitation.title")}
        description={t("auth.acceptInvitation.checking")}
      >
        <QueryLoading testId="invitation-lookup-loading" label={t("auth.acceptInvitation.checking")} />
      </AuthCard>
    );
  }
  return (
    <AcceptInvitationForm
      token={token}
      organizationName={lookup.data.organization_name}
      organizationSlug={lookup.data.organization_slug}
      email={lookup.data.email}
    />
  );
}

function AcceptInvitationForm({
  token,
  organizationName,
  organizationSlug,
  email,
}: {
  token: string;
  organizationName: string;
  organizationSlug: string;
  email: string;
}) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const form = useForm<AcceptInvitationValues>({
    resolver: zodResolver(acceptInvitationSchema),
    defaultValues: { displayName: "", password: "" },
  });
  const { errors } = form.formState;

  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  // An answer was lost: whatever a later attempt is told, the account may already exist.
  const [unconfirmed, setUnconfirmed] = useState(false);
  const mutation = useMutation({
    mutationFn: (values: AcceptInvitationValues) =>
      write(() =>
        acceptInvitation(queryClient, { token, display_name: values.displayName, password: values.password }),
      ),
    onSuccess: (me) => {
      writePreference(STORAGE_KEYS.organization, me.organization.slug);
      void navigate({ to: "/", replace: true });
    },
    onError: (error) => {
      form.resetField("password");
      if (isCandidateWriteOutcomeUnknown(error)) setUnconfirmed(true);
      if (!isApiError(error)) {
        return;
      }
      const fieldErrors = serverFieldErrors(error, ["password"], { "/display_name": "displayName" });
      for (const { field, code } of fieldErrors) {
        form.setError(field, { type: "server", message: `errors.fields.${code ?? "invalid"}` });
      }
      form.setFocus(fieldErrors[0]?.field ?? "password");
    },
  });

  if (mutation.isError && isInvalidLink(mutation.error)) {
    return <InvalidLinkCard kind="invitation" unconfirmed={unconfirmed} />;
  }

  const onSubmit = form.handleSubmit((values) => mutation.mutate(values));
  const failure = (() => {
    if (!mutation.isError) {
      return null;
    }
    const error = mutation.error;
    if (isApiError(error) && serverFieldErrors(error, ["password"], { "/display_name": "displayName" }).length > 0) {
      return null;
    }
    if (unconfirmed) {
      return t("auth.acceptInvitation.unconfirmed");
    }
    if (isNotSent(error)) {
      return t("errors.notSent");
    }
    if (isApiError(error) && error.type === CONFLICT_TYPE) {
      return t("auth.acceptInvitation.emailTaken");
    }
    return t("auth.acceptInvitation.failed");
  })();

  return (
    <AuthCard
      testId="page-auth-accept-invitation"
      title={t("auth.acceptInvitation.title")}
      description={t("auth.acceptInvitation.description")}
      footer={
        // Only while the notice below carries its own sign-in link.
        failure && unconfirmed ? null : (
          <AuthLink to="/auth/sign-in" testId="auth-link-sign-in">
            {t("auth.acceptInvitation.haveAccount")}
          </AuthLink>
        )
      }
    >
      <dl data-testid="invitation-details" className="bg-muted/40 grid gap-3 rounded-md border p-3 text-sm">
        <div className="flex flex-col gap-0.5">
          <dt className="text-muted-foreground text-xs">{t("auth.acceptInvitation.organization")}</dt>
          <dd className="flex min-w-0 flex-wrap items-baseline gap-x-2">
            <span className="font-medium break-words" data-testid="invitation-organization-name" {...USER_CONTENT}>
              {organizationName}
            </span>
            <span
              className="text-muted-foreground font-mono text-xs"
              data-testid="invitation-organization-slug"
              {...USER_CONTENT}
            >
              {organizationSlug}
            </span>
          </dd>
        </div>
        <div className="flex flex-col gap-0.5">
          <dt className="text-muted-foreground text-xs">{t("auth.fields.email")}</dt>
          <dd className="break-all" data-testid="invitation-email" {...USER_CONTENT}>
            {email}
          </dd>
        </div>
      </dl>
      <form noValidate onSubmit={onSubmit} data-testid="auth-form" className="flex flex-col gap-4">
        {/* Lets a password manager store the new password with the right account. */}
        <input type="email" value={email} autoComplete="username" readOnly hidden />
        <FormField
          testId="display-name"
          label={t("auth.fields.displayName")}
          type="text"
          autoComplete="name"
          maxLength={120}
          error={errors.displayName}
          {...form.register("displayName")}
        />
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
          {failure ? (
            <AuthNotice testId="auth-error" tone="error">
              <p>{failure}</p>
              {unconfirmed ? (
                <AuthLink to="/auth/sign-in" testId="auth-link-sign-in">
                  {t("auth.invalidLink.signIn")}
                </AuthLink>
              ) : null}
            </AuthNotice>
          ) : null}
        </div>
        <Button type="submit" data-testid="auth-submit" className="w-full" disabled={mutation.isPending}>
          {mutation.isPending ? t("auth.acceptInvitation.submitting") : t("auth.acceptInvitation.submit")}
        </Button>
      </form>
    </AuthCard>
  );
}
