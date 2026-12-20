import type { ReactNode } from "react";

import { useTranslation } from "react-i18next";

import { AuthCard } from "@/components/auth/auth-card";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { isSignedOutOfPortal, type PortalMe } from "@/lib/portal";
import { isRecordedForAddress } from "@/lib/portal-session";

import { usePortalMe } from "./portal-page";
import { PortalRequestCard } from "./portal-request-card";

/**
 * A portal sub-page that needs the signed-in candidate's overview. The order of the branches is the
 * contract: a signed-out session shows the link request form first (never earlier data), then the
 * overview a page may show (only when its session belongs to the organization of the page's
 * address), and only then any other error, so a failed refetch keeps a form's lock and key alive.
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
  const { current } = me;
  if (current) {
    return isRecordedForAddress(organizationSlug, current.controller) ? (
      children(current)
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
