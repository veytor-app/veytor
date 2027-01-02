import { type ComponentProps, useEffect, useRef } from "react";

import { ArrowDown, ArrowUp, Plus, Trash2, TriangleAlert } from "lucide-react";
import { useFieldArray, useFormContext, useWatch } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import type { Job } from "@/lib/jobs/api";
import {
  findingKey,
  MAX_CRITERIA,
  MAX_CRITERION_CHARS,
  MAX_FOLLOW_UP_CHARS,
  MAX_QUESTION_CHARS,
  type ScreeningFormValues,
  type StoredFinding,
} from "@/lib/screening-questions";

import { ListError, useErrorText } from "../form-controls";
import { complianceFindingLabel } from "../job-compliance";

export type Findings = ReadonlyMap<string, StoredFinding[]>;

const required = (value: string | null) => (value?.trim() ? true : "jobs.screening.errors.required");

/** The stored warnings on one text, while it still reads as it was checked. */
function FieldFindings({ findings, value, testId }: { findings: StoredFinding[]; value: string; testId: string }) {
  const { t } = useTranslation();
  const current = findings.filter((item) => item.savedText === value);
  if (current.length === 0) return null;
  return (
    <ul className="flex flex-col gap-1" data-testid={testId}>
      {current.map(({ finding }) => (
        <li
          key={`${finding.rule_id}:${finding.start ?? ""}`}
          className="bg-warning-subtle text-warning flex items-start gap-2 rounded-md px-3 py-2 text-sm"
        >
          <TriangleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
          {complianceFindingLabel(t, finding)}
        </li>
      ))}
    </ul>
  );
}

function RowActions({
  testId,
  index,
  count,
  canRemove,
  labels,
  onMove,
  onRemove,
}: {
  testId: string;
  index: number;
  count: number;
  canRemove: boolean;
  labels: { up: string; down: string; remove: string };
  onMove: (to: number) => void;
  onRemove: () => void;
}) {
  const action = (name: "up" | "down" | "remove", props: ComponentProps<typeof Button>) => (
    <Button
      type="button"
      variant="ghost"
      size="icon-xs"
      aria-label={labels[name]}
      data-testid={`${testId}-${name}`}
      {...props}
    />
  );
  return (
    <div className="flex shrink-0 items-center gap-1">
      {action("up", {
        disabled: index === 0,
        onClick: () => onMove(index - 1),
        children: <ArrowUp size={16} strokeWidth={1.75} aria-hidden="true" />,
      })}
      {action("down", {
        disabled: index === count - 1,
        onClick: () => onMove(index + 1),
        children: <ArrowDown size={16} strokeWidth={1.75} aria-hidden="true" />,
      })}
      {action("remove", {
        disabled: !canRemove,
        onClick: onRemove,
        children: <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />,
      })}
    </div>
  );
}

/** Keeps the keyboard on the row that moved: its button, or the opposite one at an end of the list. */
export function useMoveFocus(prefix: string) {
  const ref = useRef<HTMLDivElement>(null);
  const pending = useRef<[string, string] | null>(null);
  useEffect(() => {
    const ids = pending.current;
    if (!ids) return;
    pending.current = null;
    for (const id of ids) {
      const button = ref.current?.querySelector<HTMLButtonElement>(`[data-testid="${id}"]`);
      if (button && !button.disabled) {
        button.focus();
        return;
      }
    }
  });
  const moved = (from: number, to: number) => {
    const [same, other] = to < from ? ["up", "down"] : ["down", "up"];
    pending.current = [`${prefix}-${to}-${same}`, `${prefix}-${to}-${other}`];
  };
  return { ref, moved };
}

export function QuestionFields({
  index,
  count,
  canRemove,
  findings,
  language,
  onMove,
  onRemove,
}: {
  index: number;
  count: number;
  canRemove: boolean;
  findings: Findings;
  language: Job["language"];
  onMove: (to: number) => void;
  onRemove: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { control, register, setValue, formState } = useFormContext<ScreeningFormValues>();
  const question = useWatch({ control, name: `questions.${index}` });
  const criteria = useFieldArray({ control, name: `questions.${index}.criteria`, keyName: "rowKey" });
  const errors = formState.errors.questions?.[index];
  const testId = `screening-question-${index}`;
  const number = String(index + 1);
  const { ref, moved } = useMoveFocus(`${testId}-criterion`);
  const found = (kind: "question" | "follow_up" | "criterion", id: string | undefined) =>
    findings.get(findingKey(kind, id ?? "")) ?? [];

  return (
    <li className="flex flex-col gap-4 border-b pb-4 last:border-b-0 last:pb-0" data-testid={testId}>
      <div className="flex items-center justify-between gap-3">
        <h3 className="text-sm font-semibold">{t("jobs.screening.question", { number })}</h3>
        <RowActions
          testId={testId}
          index={index}
          count={count}
          canRemove={canRemove}
          labels={{
            up: t("jobs.screening.moveQuestionUp", { number }),
            down: t("jobs.screening.moveQuestionDown", { number }),
            remove: t("jobs.screening.removeQuestion", { number }),
          }}
          onMove={onMove}
          onRemove={onRemove}
        />
      </div>
      <FieldShell testId={`${testId}-text`} label={t("jobs.screening.text")} error={errorText(errors?.text?.message)}>
        {(field) => (
          <Textarea
            {...field}
            lang={language}
            maxLength={MAX_QUESTION_CHARS}
            data-testid={`field-${testId}-text`}
            {...register(`questions.${index}.text`, { validate: required })}
          />
        )}
      </FieldShell>
      <FieldFindings
        findings={found("question", question?.id)}
        value={question?.text ?? ""}
        testId={`${testId}-findings`}
      />

      <div ref={ref} className="flex flex-col gap-3 border-s-2 ps-4">
        <ol className="flex flex-col gap-3">
          {criteria.fields.map((row, position) => {
            const id = `${testId}-criterion-${position}`;
            const values = { number: String(position + 1), question: number };
            return (
              <li key={row.rowKey} className="flex flex-col gap-2" data-testid={id}>
                <div className="flex items-end gap-2">
                  <div className="min-w-0 flex-1">
                    <FieldShell
                      testId={id}
                      label={t("jobs.screening.criterion", values)}
                      error={errorText(errors?.criteria?.[position]?.text?.message)}
                    >
                      {(field) => (
                        <Input
                          {...field}
                          lang={language}
                          maxLength={MAX_CRITERION_CHARS}
                          data-testid={`field-${id}`}
                          {...register(`questions.${index}.criteria.${position}.text`, { validate: required })}
                        />
                      )}
                    </FieldShell>
                  </div>
                  <RowActions
                    testId={id}
                    index={position}
                    count={criteria.fields.length}
                    canRemove={criteria.fields.length > 1}
                    labels={{
                      up: t("jobs.screening.moveCriterionUp", values),
                      down: t("jobs.screening.moveCriterionDown", values),
                      remove: t("jobs.screening.removeCriterion", values),
                    }}
                    onMove={(to) => {
                      moved(position, to);
                      criteria.move(position, to);
                    }}
                    onRemove={() => criteria.remove(position)}
                  />
                </div>
                <FieldFindings
                  findings={found("criterion", question?.criteria[position]?.id)}
                  value={question?.criteria[position]?.text ?? ""}
                  testId={`${id}-findings`}
                />
              </li>
            );
          })}
        </ol>
        <ListError testId={`${testId}-criteria-error`} error={errorText(errors?.criteria?.root?.message)} />
        {question?.follow_up == null ? null : (
          <>
            <div className="flex items-end gap-2">
              <div className="min-w-0 flex-1">
                <FieldShell
                  testId={`${testId}-follow-up`}
                  label={t("jobs.screening.followUp")}
                  hint={t("jobs.screening.followUpHint")}
                  error={errorText(errors?.follow_up?.message)}
                >
                  {(field) => (
                    <Input
                      {...field}
                      lang={language}
                      maxLength={MAX_FOLLOW_UP_CHARS}
                      data-testid={`field-${testId}-follow-up`}
                      {...register(`questions.${index}.follow_up`)}
                    />
                  )}
                </FieldShell>
              </div>
              <Button
                type="button"
                variant="ghost"
                size="icon-xs"
                className="mb-7"
                aria-label={t("jobs.screening.removeFollowUp", { number })}
                data-testid={`${testId}-follow-up-remove`}
                onClick={() => setValue(`questions.${index}.follow_up`, null, { shouldDirty: true })}
              >
                <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
              </Button>
            </div>
            <FieldFindings
              findings={found("follow_up", question.id)}
              value={question.follow_up}
              testId={`${testId}-follow-up-findings`}
            />
          </>
        )}
        <div className="flex flex-wrap gap-2">
          <Button
            type="button"
            variant="ghost"
            size="xs"
            disabled={criteria.fields.length >= MAX_CRITERIA}
            onClick={() => criteria.append({ text: "" })}
            data-testid={`${testId}-criterion-add`}
          >
            <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("jobs.screening.addCriterion")}
          </Button>
          {question?.follow_up == null ? (
            <Button
              type="button"
              variant="ghost"
              size="xs"
              onClick={() => setValue(`questions.${index}.follow_up`, "", { shouldDirty: true })}
              data-testid={`${testId}-follow-up-add`}
            >
              <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("jobs.screening.addFollowUp")}
            </Button>
          ) : null}
        </div>
      </div>
    </li>
  );
}
