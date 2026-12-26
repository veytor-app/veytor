import type { KeyboardEvent } from "react";

import { useTranslation } from "react-i18next";

import { ConsentStatusBadge } from "@/components/privacy/consent-status-badge";
import type { FitSummary } from "@/lib/matching-fit";

import { FitBadge } from "./fit-badge";

/**
 * The fit on one row of a board card. A scored card also says that the candidate's AI consent is
 * active: the API sends a score only then (spec §7.6).
 */
export function CardFit({
  fit,
  id,
  onReasonKeyDown,
}: {
  fit: FitSummary;
  id: string;
  onReasonKeyDown: (event: KeyboardEvent) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex min-w-0 items-center gap-2 overflow-hidden whitespace-nowrap">
      <FitBadge
        fit={fit}
        testId={`pipeline-fit-${id}`}
        className="min-w-0 flex-nowrap"
        onReasonKeyDown={onReasonKeyDown}
      />
      {fit.status === "scored" ? (
        <span className="text-muted-foreground flex items-center gap-1 text-xs">
          {t("jobs.matching.consentShort")}
          <ConsentStatusBadge status="active" testId={`pipeline-fit-consent-${id}`} />
        </span>
      ) : null}
    </div>
  );
}
