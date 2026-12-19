import type { ReactNode } from "react";

import { useTranslation } from "react-i18next";

import { AuthCard } from "@/components/auth/auth-card";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { isSignedOutOfPortal, type PortalMe } from "@/lib/portal";

import { usePortalMe } from "./portal-page";
import { PortalRequestCard } from "./portal-request-card";

/**
 * A portal sub-page that needs the signed-in candidate's overview: renders it once loaded, the link
 * request form without a portal session (checked first, so a signed-out candidate never sees stale data), the loaded overview kept through a failed refetch (so a form's lock and key survive), and a loading or retry card otherwise.
 */
export function PortalMeGate({
  organizationSlug,
  testId,
  title,
  children,
}: {
  organizationSlug: string;
  /** The page's `data-testid` while it loads or fails. */
  testId: string;
  title: string;
  children: (me: PortalMe) => ReactNode;
}) {
  const { t } = useTranslation();
  const me = usePortalMe();

  if (me.isError && isSignedOutOfPortal(me.error)) {
    return <PortalRequestCard organizationSlug={organizationSlug} reason="session-ended" />;
  }
  if (me.data) {
    return children(me.data);
  }
  if (me.isError) {
    return (
      <AuthCard testId={testId} title={title} description={t("privacy.home.loadFailed")}>
        <QueryError
          error={me.error}
          testId={`${testId}-error`}
          message={t("privacy.home.loadFailed")}
          retryLabel={t("privacy.home.retry")}
          onRetry={() => void me.refetch()}
        />
      </AuthCard>
    );
  }
  return (
    <AuthCard testId={testId} title={title} description={t("privacy.home.loading")}>
      <QueryLoading testId={`${testId}-loading`} label={t("privacy.home.loading")} />
    </AuthCard>
  );
}
