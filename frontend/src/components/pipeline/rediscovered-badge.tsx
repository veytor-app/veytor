import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";

/** Marks a suggestion, or an application whose source is `talent_rediscovery`. */
export function RediscoveredBadge({ testId }: { testId: string }) {
  const { t } = useTranslation();
  return (
    <Badge variant="outline" data-testid={testId}>
      {t("pipeline.rediscovery.badge")}
    </Badge>
  );
}
