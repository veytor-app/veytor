import { useEffect, useRef, useState } from "react";

import { useTranslation } from "react-i18next";

import type { PortalAiEvaluation } from "@/lib/portal";

import { OlderEvaluationsControl, useOlderEvaluations } from "./older-evaluations";
import { MONO_CLASSES, USER_CONTENT, useFormatDateTime } from "./portal-format";
import { PortalDetail, PortalSection } from "./portal-section";

/**
 * The AI evaluations of the candidate's data, newest first (spec §7.3 `ai_evaluations`, §9 S8
 * AC 1). An evaluation never decides anything by itself, so the portal offers no action on it. The
 * overview holds the latest ones; the older ones are added at the end on request.
 */
export function PortalEvaluations({
  sessionReference,
  latest,
  olderCursor,
}: {
  sessionReference: string;
  latest: PortalAiEvaluation[];
  olderCursor: string | null;
}) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const featureLabel = (feature: string) =>
    feature === "screening.transcription" ? t("privacy.evaluations.screeningTranscription") : feature;
  const older = useOlderEvaluations(sessionReference, olderCursor);
  const evaluations = [...latest, ...older.items];
  // The first row of a new page takes the focus: the reader goes on where the list grew.
  const [focusId, setFocusId] = useState<string | null>(null);
  const focusRow = useRef<HTMLLIElement>(null);
  useEffect(() => {
    if (focusId) focusRow.current?.focus();
  }, [focusId]);

  return (
    <PortalSection
      id="privacy-evaluations"
      title={t("privacy.evaluations.title")}
      description={t("privacy.evaluations.description")}
    >
      {evaluations.length === 0 ? (
        <p
          className="bg-card text-muted-foreground shadow-card rounded-xl border p-5 text-sm"
          data-testid="privacy-evaluations-empty"
        >
          {t("privacy.evaluations.empty")}
        </p>
      ) : (
        <ul className="bg-card text-card-foreground flex flex-col shadow-card rounded-xl border">
          {evaluations.map((evaluation) => (
            <li
              key={evaluation.id}
              data-testid={`privacy-evaluation-${evaluation.id}`}
              ref={evaluation.id === focusId ? focusRow : undefined}
              tabIndex={evaluation.id === focusId ? -1 : undefined}
              className="focus-visible:ring-ring/50 border-b p-4 outline-hidden last:border-b-0 focus-visible:ring-[3px]"
            >
              <dl className="grid min-w-0 gap-3 sm:grid-cols-3">
                {"recipient_unverified" in evaluation ? (
                  <PortalDetail
                    label={featureLabel(evaluation.feature)}
                    testId={`privacy-evaluation-warning-${evaluation.id}`}
                  >
                    {t("privacy.evaluations.recipientUnverified")}
                  </PortalDetail>
                ) : (
                  <PortalDetail
                    label={t("privacy.evaluations.purpose")}
                    testId={`privacy-evaluation-purpose-${evaluation.id}`}
                  >
                    {t(`privacy.purposes.${evaluation.purpose}.title`)}
                  </PortalDetail>
                )}
                <PortalDetail
                  label={t("privacy.evaluations.occurredAt")}
                  testId={`privacy-evaluation-date-${evaluation.id}`}
                >
                  <span className={MONO_CLASSES} {...USER_CONTENT}>
                    {formatDateTime(evaluation.occurred_at)}
                  </span>
                </PortalDetail>
                {"model" in evaluation && (
                  <PortalDetail
                    label={t("privacy.evaluations.model")}
                    testId={`privacy-evaluation-model-${evaluation.id}`}
                  >
                    <span className={`${MONO_CLASSES} break-all`} {...USER_CONTENT}>
                      {featureLabel(evaluation.feature)} · {evaluation.provider} · {evaluation.model}
                    </span>
                  </PortalDetail>
                )}
              </dl>
            </li>
          ))}
        </ul>
      )}
      {olderCursor ? (
        <OlderEvaluationsControl older={older} onLoaded={(items) => setFocusId(items[0]?.id ?? null)} />
      ) : null}
    </PortalSection>
  );
}
