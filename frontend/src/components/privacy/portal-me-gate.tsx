import type { ReactNode } from "react";

import { useTranslation } from "react-i18next";

import { AuthCard } from "@/components/auth/auth-card";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { currentPortalMe, isSignedOutOfPortal, type PortalMe } from "@/lib/portal";
import { isRecordedForAddress } from "@/lib/portal-session";

import { usePortalMe } from "./portal-page";
import { PortalRequestCard } from "./portal-request-card";

/**
 * A portal sub-page that needs the signed-in candidate's overview. It renders the page only with
 * an overview read for the current session after the page opened, and only when that session
 * belongs to the organization of the page's address. A failed read comes first and hides earlier
 * data; without a portal session the link request form shows.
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
  const current = currentPortalMe(me);
  if (current) {
    return isRecordedForAddress(organizationSlug, current.controller) ? (
      children(current)
    ) : (
      <PortalRequestCard organizationSlug={organizationSlug} reason="organization-mismatch" />
    );
  }
  return (
    <AuthCard testId={testId} title={title} description={t("privacy.home.loading")}>
      <QueryLoading testId={`${testId}-loading`} label={t("privacy.home.loading")} />
    </AuthCard>
  );
}
