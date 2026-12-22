import { useEffect, useRef } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthCard, AuthNotice } from "@/components/auth/auth-card";
import { QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { redeemConfirmationLink, unconfirmedSubmissionsQueryOptions } from "@/lib/fast-apply";
import { useLinkToken } from "@/lib/link-token";
import { isInvalidPortalLink, isSignedOutOfPortal, signOutOfPortal } from "@/lib/portal";

import { ApplicationsToConfirm } from "./applications-to-confirm";
import { PortalPageHeader } from "./portal-section";

const SESSION_KEY = "confirmation";

/**
 * `/privacy/{organization_slug}/confirm#token=…`: redeems the emailed link, which confirms nothing,
 * and lists what may be confirmed. Without a token, after a reload, the session's cookie still lists.
 */
export function ConfirmApplicationsPage() {
  const { organizationSlug } = useParams({ from: "/privacy/$organizationSlug/confirm" });
  const token = useLinkToken("/privacy/$organizationSlug/confirm");
  const { t } = useTranslation();
  const redeem = useMutation({ gcTime: 0, mutationFn: (value: string) => redeemConfirmationLink(value) });
  const { mutate } = redeem;
  const redeemed = useRef(false);

  // A link works once: redeemed once per page load, also when React runs the effect twice.
  useEffect(() => {
    if (token && !redeemed.current) {
      redeemed.current = true;
      mutate(token);
    }
  }, [token, mutate]);

  if (redeem.isError && isInvalidPortalLink(redeem.error)) {
    return <CannotConfirm organizationSlug={organizationSlug} />;
  }
  if (token && redeem.isError) {
    return (
      <AuthCard testId="page-privacy-confirm" title={t("jobs.fastApply.toConfirm.title")} description="">
        <div role="alert">
          <AuthNotice testId="to-confirm-open-error" tone="error">
            <p>{t("jobs.fastApply.toConfirm.openFailed")}</p>
          </AuthNotice>
        </div>
        <Button variant="outline" data-testid="to-confirm-open-retry" onClick={() => mutate(token)}>
          {t("jobs.fastApply.toConfirm.retry")}
        </Button>
      </AuthCard>
    );
  }
  if (token && !redeem.isSuccess) {
    return <QueryLoading testId="to-confirm-opening" label={t("jobs.fastApply.toConfirm.opening")} />;
  }
  return <ConfirmationSession organizationSlug={organizationSlug} />;
}

function CannotConfirm({ organizationSlug }: { organizationSlug: string }) {
  const { t } = useTranslation();
  return (
    <AuthCard
      testId="page-privacy-confirm-invalid"
      title={t("jobs.fastApply.toConfirm.invalidTitle")}
      description={t("jobs.fastApply.toConfirm.invalid")}
    >
      <Button asChild variant="outline" className="w-full">
        <Link to="/privacy/$organizationSlug" params={{ organizationSlug }} data-testid="to-confirm-to-portal">
          {t("jobs.fastApply.toConfirm.toPortal")}
        </Link>
      </Button>
    </AuthCard>
  );
}

function ConfirmationSession({ organizationSlug }: { organizationSlug: string }) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const list = useQuery(unconfirmedSubmissionsQueryOptions(SESSION_KEY));
  const signOut = useMutation({
    mutationFn: () => signOutOfPortal(queryClient),
    onSuccess: () =>
      void navigate({
        to: "/privacy/$organizationSlug",
        params: { organizationSlug },
        search: { notice: "signed-out" },
        replace: true,
      }),
  });

  if (list.isError && isSignedOutOfPortal(list.error)) {
    return <CannotConfirm organizationSlug={organizationSlug} />;
  }
  return (
    <section className="flex w-full max-w-2xl flex-col gap-6" data-testid="page-privacy-confirm">
      <PortalPageHeader
        id="to-confirm-title"
        title={t("jobs.fastApply.toConfirm.title")}
        description={t("jobs.fastApply.toConfirm.description")}
      />
      <ApplicationsToConfirm
        sessionKey={SESSION_KEY}
        whenEmpty={
          <p className="text-muted-foreground text-sm" data-testid="to-confirm-done">
            {t("jobs.fastApply.toConfirm.empty")}
          </p>
        }
      />
      {list.isSuccess ? (
        <Button
          variant="outline"
          className="w-fit"
          data-testid="to-confirm-sign-out"
          disabled={signOut.isPending}
          onClick={() => signOut.mutate()}
        >
          {t("jobs.fastApply.toConfirm.signOut")}
        </Button>
      ) : null}
      {signOut.isError ? (
        <p role="alert" className="text-destructive text-sm">
          {t("jobs.fastApply.toConfirm.signOutFailed")}
        </p>
      ) : null}
    </section>
  );
}
