import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import type { SpamCluster } from "@/lib/spam/api";

export function SpamReasons({ reasons }: { reasons: SpamCluster["reasons"] }) {
  const { t } = useTranslation();
  return (
    <ul className="flex flex-wrap gap-1">
      {reasons.map((reason) => (
        <li key={reason}>
          <Badge variant="outline">{t(`spam.reasons.${reason}`)}</Badge>
        </li>
      ))}
    </ul>
  );
}

export function SpamStatusBadge({ status, testId }: { status: SpamCluster["status"]; testId: string }) {
  const { t } = useTranslation();
  return (
    <Badge variant={status === "open" ? "default" : "secondary"} data-testid={testId}>
      {t(`spam.statuses.${status}`)}
    </Badge>
  );
}
