import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useParams, useSearch } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthCard, AuthNotice } from "@/components/auth/auth-card";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { fetchPortalMe, isSignedOutOfPortal, PORTAL_ME_QUERY_KEY } from "@/lib/portal";

import { PortalHome } from "./portal-home";
import { PortalRequestCard } from "./portal-request-card";

/** The portal home's query. A `401` is an answer (no session), not a failure to retry. */
export function usePortalMe(enabled = true) {
  return useQuery({
    queryKey: PORTAL_ME_QUERY_KEY,
    queryFn: ({ signal }) => fetchPortalMe(signal),
    refetchOnWindowFocus: false,
    enabled,
  });
}

/**
 * `/privacy/{organization_slug}` (spec §7.3, §9 S4 AC 1 and AC 2): the portal home with a portal
 * session, the magic link request form without one.
 */
export function PortalPage() {
  const { organizationSlug } = useParams({ from: "/privacy/$organizationSlug/" });
  const { notice } = useSearch({ from: "/privacy/$organizationSlug/" });
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const sessionChanged = notice === "session-changed";
  const me = usePortalMe(!sessionChanged);

  if (sessionChanged) {
    return (
      <AuthCard
        testId="page-privacy-session-changed"
        title={t("privacy.home.title")}
        description={t("privacy.home.description")}
      >
        <div role="alert" aria-live="assertive">
          <AuthNotice testId="privacy-session-changed" tone="error">
            <p>{t("privacy.request.sessionChanged")}</p>
          </AuthNotice>
        </div>
        <Button
          data-testid="privacy-refresh-overview"
          onClick={() => {
            void queryClient.resetQueries({ queryKey: PORTAL_ME_QUERY_KEY });
            void navigate({
              to: "/privacy/$organizationSlug",
              params: { organizationSlug },
              search: {},
              replace: true,
            });
          }}
        >
          {t("privacy.request.refreshOverview")}
        </Button>
      </AuthCard>
    );
  }

  if (me.data) {
    return <PortalHome organizationSlug={organizationSlug} me={me.data} />;
  }
  if (me.isError && isSignedOutOfPortal(me.error)) {
    return <PortalRequestCard organizationSlug={organizationSlug} reason={notice ?? "visit"} />;
  }
  if (me.isError) {
    return (
      <AuthCard testId="page-privacy-error" title={t("privacy.home.title")} description={t("privacy.home.loadFailed")}>
        <QueryError
          error={me.error}
          testId="privacy-portal-error"
          message={t("privacy.home.loadFailed")}
          retryLabel={t("privacy.home.retry")}
          onRetry={() => void me.refetch()}
        />
      </AuthCard>
    );
  }
  return (
    <AuthCard testId="page-privacy-loading" title={t("privacy.home.title")} description={t("privacy.home.loading")}>
      <QueryLoading testId="privacy-portal-loading" label={t("privacy.home.loading")} />
    </AuthCard>
  );
}
