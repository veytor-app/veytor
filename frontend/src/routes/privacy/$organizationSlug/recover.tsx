import { createFileRoute } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthCard } from "@/components/auth/auth-card";
import { PortalPhone } from "@/components/privacy/portal-phone";
import { PortalRequestCard } from "@/components/privacy/portal-request-card";
import { useLinkToken } from "@/lib/link-token";

export const Route = createFileRoute("/privacy/$organizationSlug/recover")({
  ssr: false,
  staticData: { page: { titleKey: "privacy.phone.recoveryTitle" } },
  component: RecoveryPage,
});

function RecoveryPage() {
  const { organizationSlug } = Route.useParams();
  const navigate = Route.useNavigate();
  const { t } = useTranslation();
  const handle = useLinkToken("/privacy/$organizationSlug/recover");
  if (!handle) return <PortalRequestCard organizationSlug={organizationSlug} reason="invalid-link" />;
  return (
    <AuthCard
      testId="page-privacy-recover"
      title={t("privacy.phone.recoveryTitle")}
      description={t("privacy.phone.recoveryDescription")}
    >
      <PortalPhone
        organizationSlug={organizationSlug}
        recoveryHandle={handle}
        onBack={() => void navigate({ to: "/privacy/$organizationSlug", params: { organizationSlug }, replace: true })}
      />
    </AuthCard>
  );
}
