import { useEffect, useRef } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useParams } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthCard, AuthNotice } from "@/components/auth/auth-card";
import { QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { useLinkToken } from "@/lib/link-token";
import { isInvalidPortalLink, isPortalLinkConsumed, openPortalSession } from "@/lib/portal";

import { PortalRequestCard } from "./portal-request-card";

/**
 * `/privacy/{organization_slug}/open#token=…` (spec §7.3, §9 S4 AC 1): reads the token from the
 * fragment, redeems it with the token in the request body, and opens the portal home. A missing,
 * unknown, expired, or used link, and a link that sign-in spent before it could finish
 * (`portal-link-consumed`), show a translated message with the request form. A retryable `503`
 * leaves the link usable and offers to try again.
 */
export function PortalOpenPage() {
  const { organizationSlug } = useParams({ from: "/privacy/$organizationSlug/open" });
  const token = useLinkToken("/privacy/$organizationSlug/open");
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const mutation = useMutation({
    mutationFn: (linkToken: string) => openPortalSession(queryClient, linkToken, organizationSlug),
    onSuccess: () => {
      void navigate({ to: "/privacy/$organizationSlug", params: { organizationSlug }, replace: true });
    },
  });
  const { mutate } = mutation;
  const redeemed = useRef(false);

  // A link works once: it is redeemed once per page load, never again on a re-render or when
  // React runs the effect twice.
  useEffect(() => {
    if (token && !redeemed.current) {
      redeemed.current = true;
      mutate(token);
    }
  }, [token, mutate]);

  if (!token || (mutation.isError && isInvalidPortalLink(mutation.error))) {
    return <PortalRequestCard organizationSlug={organizationSlug} reason="invalid-link" />;
  }
  if (mutation.isError && isPortalLinkConsumed(mutation.error)) {
    return <PortalRequestCard organizationSlug={organizationSlug} reason="link-consumed" />;
  }
  if (mutation.isError) {
    return (
      <AuthCard
        testId="page-privacy-open"
        title={t("privacy.open.title")}
        description={t("privacy.open.failedDescription")}
      >
        <div role="alert" aria-live="assertive">
          <AuthNotice testId="privacy-open-error" tone="error">
            <p>{t("privacy.open.failed")}</p>
          </AuthNotice>
        </div>
        <Button variant="outline" onClick={() => mutate(token)} data-testid="privacy-open-retry" className="w-full">
          {t("privacy.open.retry")}
        </Button>
      </AuthCard>
    );
  }
  return (
    <AuthCard testId="page-privacy-open" title={t("privacy.open.title")} description={t("privacy.open.checking")}>
      <QueryLoading testId="privacy-open-loading" label={t("privacy.open.checking")} />
    </AuthCard>
  );
}
