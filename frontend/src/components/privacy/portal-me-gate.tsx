import type { ReactNode } from "react";

import { Navigate } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthCard } from "@/components/auth/auth-card";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { isSignedOutOfPortal, linkSession, type PortalMe } from "@/lib/portal";
import { isRecordedForAddress } from "@/lib/portal-session";

import { usePortalMe } from "./portal-page";
import { PortalRequestCard } from "./portal-request-card";

/**
 * A portal sub-page that needs the signed-in candidate's overview. The order of the branches is the
 * contract: a signed-out session shows the link request form first (never earlier data), then the
 * overview a page may show (only when its session belongs to the organization of the page's
 * address), and only then any other error.
 *
 * A refetch that failed for any reason but a signed-out session keeps the overview this page's
 * mount already read (`last`): the form below then keeps its draft, its lock and the key of the
 * submission it may have sent. Data from before the mount never shows, and a `401` still ends the
 * session.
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
  const shown = me.current ?? (me.isError ? me.last : undefined);
  if (shown && shown.signed_in_with !== "email_link") {
    return <Navigate to="/privacy/$organizationSlug" params={{ organizationSlug }} search={{}} replace />;
  }
  if (shown) {
    return isRecordedForAddress(organizationSlug, shown.controller) ? (
      children(linkSession(shown))
    ) : (
      <PortalRequestCard organizationSlug={organizationSlug} reason="organization-mismatch" />
    );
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
