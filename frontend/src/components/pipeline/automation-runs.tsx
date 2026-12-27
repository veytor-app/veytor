import { useTranslation } from "react-i18next";

import { useFormatDateTime } from "@/components/privacy/portal-format";
import { Badge } from "@/components/ui/badge";
import type { components } from "@/lib/api-types.gen";

type Run = components["schemas"]["PipelineAutomationRun"];
type Transition = components["schemas"]["PipelineTransition"];

/** The automation runs of an application's moves, each with its status and outcome. */
export function AutomationRuns({
  runs,
  history,
  stageName,
}: {
  runs: Run[];
  history: Transition[];
  stageName: (stage: string) => string;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  if (runs.length === 0) return null;
  return (
    <div>
      <h3 className="font-display mb-2 text-base font-semibold">{t("pipeline.runs.title")}</h3>
      <ul className="bg-card divide-y shadow-card rounded-xl border" data-testid="pipeline-automation-runs">
        {runs.map((run) => {
          const stage = history.find(({ id }) => id === run.transition_id)?.to_stage_id;
          return (
            <li
              key={run.id}
              className="flex flex-col gap-1 p-3 text-sm"
              data-testid={`pipeline-automation-run-${run.id}`}
              data-status={run.status}
              data-outcome={run.outcome_code ?? ""}
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="min-w-0 break-words">
                  {t(`pipeline.runs.type.${run.type}`)}
                  {stage ? ` · ${stageName(stage)}` : ""}
                </span>
                <Badge
                  variant={run.status === "failed" ? "destructive" : run.status === "sent" ? "default" : "outline"}
                >
                  {t(`pipeline.runs.status.${run.status}`)}
                </Badge>
              </div>
              {run.outcome_code && (
                <p className="text-muted-foreground text-xs">{t(`pipeline.runs.outcome.${run.outcome_code}`)}</p>
              )}
              {run.completed_at && (
                <time dateTime={run.completed_at} className="text-muted-foreground text-xs tabular-nums">
                  {formatDate(run.completed_at)}
                </time>
              )}
            </li>
          );
        })}
      </ul>
    </div>
  );
}
