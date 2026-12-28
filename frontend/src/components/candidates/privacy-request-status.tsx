import { useTranslation } from "react-i18next";

import { IncompleteExport } from "@/components/privacy/incomplete-export";
import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "@/components/privacy/portal-format";
import { Badge } from "@/components/ui/badge";
import type { PrivacyRequest } from "@/lib/candidates";

import { useRequestLabels } from "./candidate-labels";

/**
 * A request's status, its outcome and the date it was completed once it is, and "Overdue" when an
 * open or scheduled request is past its deadline (spec §7.5). Overdue is a warning, not an error:
 * it uses the destructive text on a neutral badge.
 */
export function PrivacyRequestStatus({ request, testIdPrefix }: { request: PrivacyRequest; testIdPrefix: string }) {
  const { t } = useTranslation();
  const labels = useRequestLabels();
  const formatDate = useFormatDate();
  return (
    <span className="flex flex-wrap items-center gap-1.5">
      <Badge
        variant={request.status === "open" ? "secondary" : "outline"}
        className="font-normal"
        data-testid={`${testIdPrefix}-status`}
        data-status={request.status}
      >
        {labels.status(request.status)}
      </Badge>
      {request.resolution ? (
        <Badge variant="outline" className="font-normal" data-testid={`${testIdPrefix}-resolution`}>
          {labels.resolution(request.resolution)}
        </Badge>
      ) : null}
      {request.completed_at ? (
        <span className="text-muted-foreground text-xs">
          {t("candidates.requests.completedOn")}{" "}
          <span className={MONO_CLASSES} data-testid={`${testIdPrefix}-completed`} {...USER_CONTENT}>
            {formatDate(request.completed_at)}
          </span>
        </span>
      ) : null}
      {request.overdue ? (
        <Badge variant="outline" className="text-destructive font-medium" data-testid={`${testIdPrefix}-overdue`}>
          {t("candidates.requests.overdue")}
        </Badge>
      ) : null}
      {request.completeness === "partial" ? (
        <span className="basis-full text-xs">
          <IncompleteExport audience="staff" />
        </span>
      ) : null}
    </span>
  );
}
