import { useTranslation } from "react-i18next";

import type { Manage } from "@/components/assessments/contract";
import { Choice, ExpiryField, ProgressionFields } from "@/components/assessments/fields";
import { USER_CONTENT } from "@/components/jobs/user-content";
import type { components } from "@/lib/api-types.gen";

type AssessmentAutomation = Extract<components["schemas"]["StageEntryAutomationInput"], { type: "send_assessment" }>;
type Options = Pick<Manage, "templates" | "stages" | "currentStageId">;

export function validAssessmentAutomation(value: AssessmentAutomation, options: Options) {
  const template = options.templates.find(({ id }) => id === value.template_id);
  if (!template) return false;
  const days = value.expires_in_days ?? 7;
  if (!Number.isInteger(days) || days < 1 || days > 30) return false;
  const { passing_score: score, advance_to_stage_id: target } = value;
  if (score === undefined) return target === undefined;
  if (!template.scored || template.kind === "disc" || !Number.isInteger(score) || score < 0 || score > 100)
    return false;
  const current = options.stages.findIndex(({ id }) => id === options.currentStageId);
  return (
    current >= 0 &&
    options.stages
      .slice(current + 1)
      .some(({ id, category, archived_at }) => id === target && category === "active" && !archived_at)
  );
}

export function AssessmentAutomationFields({
  value,
  options,
  change,
}: {
  value: AssessmentAutomation;
  options: Options;
  change: (value: AssessmentAutomation) => void;
}) {
  const { t } = useTranslation();
  function update(draft: AssessmentAutomation) {
    const { id, template_id, expires_in_days, passing_score, advance_to_stage_id } = draft;
    change({
      type: "send_assessment",
      template_id,
      ...(id ? { id } : {}),
      ...(expires_in_days !== undefined ? { expires_in_days } : {}),
      ...(passing_score !== undefined ? { passing_score } : {}),
      ...(advance_to_stage_id ? { advance_to_stage_id } : {}),
    });
  }
  const template = options.templates.find(({ id }) => id === value.template_id);
  return (
    <>
      <Choice
        id="assessment-template"
        label={t("assessments.staff.template")}
        placeholder={t("assessments.staff.choose")}
        options={options.templates.map(({ id, title }) => ({
          id,
          label: <bdi {...USER_CONTENT}>{title}</bdi>,
        }))}
        value={value.template_id}
        onChange={(template_id) =>
          change({
            type: "send_assessment",
            ...(value.id ? { id: value.id } : {}),
            template_id,
            ...(value.expires_in_days !== undefined ? { expires_in_days: value.expires_in_days } : {}),
          })
        }
      />
      {value.template_id && !template && (
        <p className="text-destructive text-sm" data-testid="assessment-template-unavailable">
          {t("assessments.staff.templateUnavailable")}
        </p>
      )}
      <ProgressionFields
        stages={options.stages}
        currentStageId={options.currentStageId}
        template={template}
        input={value}
        update={update}
      />
      <ExpiryField days={value.expires_in_days} change={(expires_in_days) => update({ ...value, expires_in_days })} />
    </>
  );
}
