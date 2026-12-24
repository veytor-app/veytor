import { ShieldCheck } from "lucide-react";
import { useTranslation } from "react-i18next";

import type { FitSummary } from "@/lib/matching-fit";

import { FitBadge } from "./fit-badge";

/**
 * The fit on one row of a board card. A scored card also says that the candidate's AI consent is
 * active: the API sends a score only then (spec §7.6).
 */
export function CardFit({ fit, id }: { fit: FitSummary; id: string }) {
  const { t } = useTranslation();
  const consent = `${t("jobs.matching.consent")}: ${t("privacy.consents.status.active")}`;
  return (
    <div className="flex min-w-0 items-center gap-2 overflow-hidden whitespace-nowrap">
      <FitBadge fit={fit} testId={`pipeline-fit-${id}`} className="min-w-0 flex-nowrap" />
      {fit.status === "scored" ? (
        <span title={consent} className="text-muted-foreground" data-testid={`pipeline-fit-consent-${id}`}>
          <ShieldCheck size={16} strokeWidth={1.75} aria-hidden />
          <span className="sr-only">{consent}</span>
        </span>
      ) : null}
    </div>
  );
}
