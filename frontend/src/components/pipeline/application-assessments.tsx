import { useMemo } from "react";

import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import type { Submission } from "@/components/assessments/contract";
import { activeTemplates, staffRequests } from "@/components/assessments/staff-api";
import { StaffAssessments } from "@/components/assessments/staff-assessments";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import type { components } from "@/lib/api-types.gen";
import type { Stage } from "@/lib/pipeline/api";

import { stageName } from "./labels";

type Transition = Omit<components["schemas"]["PipelineTransition"], "moved_by"> & {
  moved_by: { kind: components["schemas"]["PipelinePrincipalKind"] | "assessment" | "automated"; id: string | null };
};
type HistoryProps = {
  history: Transition[];
  name: (id: string) => string;
  items?: readonly Submission[];
  focus?: (id: string) => void;
};

export function ApplicationHistory({ history, name, items, focus }: HistoryProps) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  return (
    <div>
      <h3 className="font-display mb-2 text-base font-semibold">{t("pipeline.history")}</h3>
      <ol className="bg-card shadow-card divide-y rounded-xl border">
        {history.map((entry) => {
          const { kind, id } = entry.moved_by;
          const item = kind === "assessment" && focus && items?.find((submission) => submission.id === id);
          return (
            <li key={entry.id} className="flex flex-col gap-1 p-3 text-sm" data-testid="pipeline-history-entry">
              <span>
                {entry.from_stage_id
                  ? t("pipeline.historyMove", { from: name(entry.from_stage_id), to: name(entry.to_stage_id) })
                  : t("pipeline.historyCreated", { to: name(entry.to_stage_id) })}
              </span>
              {item && focus ? (
                <Button
                  variant="link"
                  size="xs"
                  className="self-start wrap-anywhere whitespace-normal"
                  data-testid={`assessment-history-${entry.id}`}
                  onClick={() => focus(item.id)}
                >
                  <span>
                    {t("assessments.staff.assessmentMove")} · <bdi {...USER_CONTENT}>{item.template.title}</bdi>
                  </span>
                </Button>
              ) : kind === "assessment" && focus ? (
                <span>{t("assessments.staff.assessmentMove")}</span>
              ) : (
                (kind === "automated" || kind === "assessment" || (kind === "api_key" && !focus)) && (
                  <span data-testid="automated-move">{t("assessments.staff.automatedMove")}</span>
                )
              )}
              <time dateTime={entry.moved_at} className="text-muted-foreground text-xs tabular-nums">
                {formatDate(entry.moved_at)}
              </time>
            </li>
          );
        })}
      </ol>
    </div>
  );
}

export function ApplicationAssessments({
  unit,
  application,
  viewer,
  stages,
  currentStageId,
  canManage,
  history,
  name,
}: Omit<HistoryProps, "history" | "items" | "focus"> & {
  /** Absent while the application is loaded again. */
  history: Transition[] | undefined;
  unit: string;
  application: string;
  viewer: string;
  stages: Stage[];
  currentStageId: string;
  canManage: boolean;
}) {
  const { t } = useTranslation();
  const { reads, actions } = useMemo(() => staffRequests(unit, application), [unit, application]);
  const templates = useQuery({ ...activeTemplates(unit, viewer), enabled: canManage });
  // Only a new send needs the templates. A failed background refresh keeps the last list, so an
  // open dialog stays open.
  const manage = canManage
    ? {
        ...actions,
        templates: templates.data ?? [],
        stages: stages.map((stage) => ({ ...stage, label: stageName(t, stage) })),
        currentStageId,
        sendStatus: templates.data ? undefined : templates.isError ? (
          <QueryError
            error={templates.error}
            testId="assessment-templates-error"
            message={t("assessments.staff.templatesError")}
            retryLabel={t("assessments.staff.retry")}
            onRetry={() => void templates.refetch()}
          />
        ) : (
          <QueryLoading testId="assessment-templates-loading" label={t("assessments.staff.loading")} />
        ),
      }
    : undefined;
  return (
    <StaffAssessments
      {...reads}
      manage={manage}
      history={(items, focus) =>
        history && <ApplicationHistory history={history} name={name} items={items} focus={focus} />
      }
    />
  );
}
