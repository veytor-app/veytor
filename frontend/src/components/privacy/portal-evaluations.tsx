import { useTranslation } from "react-i18next";

import type { PortalAiEvaluation } from "@/lib/portal";

import { MONO_CLASSES, USER_CONTENT, useFormatDateTime } from "./portal-format";
import { PortalDetail, PortalSection } from "./portal-section";

/**
 * The AI evaluations of the candidate's data, newest first (spec §7.3 `ai_evaluations`, §9 S8
 * AC 1). An evaluation never decides anything by itself, so the portal offers no action on it.
 */
export function PortalEvaluations({ evaluations }: { evaluations: PortalAiEvaluation[] }) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();

  return (
    <PortalSection
      id="privacy-evaluations"
      title={t("privacy.evaluations.title")}
      description={t("privacy.evaluations.description")}
    >
      {evaluations.length === 0 ? (
        <p
          className="bg-card text-muted-foreground rounded-md border p-5 text-sm"
          data-testid="privacy-evaluations-empty"
        >
          {t("privacy.evaluations.empty")}
        </p>
      ) : (
        <ul className="bg-card text-card-foreground flex flex-col rounded-md border">
          {evaluations.map((evaluation) => (
            <li
              key={evaluation.id}
              data-testid={`privacy-evaluation-${evaluation.id}`}
              className="border-b p-4 last:border-b-0"
            >
              <dl className="grid min-w-0 gap-3 sm:grid-cols-3">
                <PortalDetail
                  label={t("privacy.evaluations.purpose")}
                  testId={`privacy-evaluation-purpose-${evaluation.id}`}
                >
                  {t(`privacy.purposes.${evaluation.purpose}.title`)}
                </PortalDetail>
                <PortalDetail
                  label={t("privacy.evaluations.occurredAt")}
                  testId={`privacy-evaluation-date-${evaluation.id}`}
                >
                  <span className={MONO_CLASSES} {...USER_CONTENT}>
                    {formatDateTime(evaluation.occurred_at)}
                  </span>
                </PortalDetail>
                <PortalDetail
                  label={t("privacy.evaluations.model")}
                  testId={`privacy-evaluation-model-${evaluation.id}`}
                >
                  <span className={`${MONO_CLASSES} break-all`} {...USER_CONTENT}>
                    {evaluation.feature} · {evaluation.provider} · {evaluation.model}
                  </span>
                </PortalDetail>
              </dl>
            </li>
          ))}
        </ul>
      )}
    </PortalSection>
  );
}
