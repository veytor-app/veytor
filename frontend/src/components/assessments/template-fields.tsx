import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import type { FieldError } from "@/lib/api-client";
import type { components } from "@/lib/api-types.gen";

export type Question = components["schemas"]["AssessmentQuestionBody"];
export type Issue = FieldError & { legal_reference?: string; severity?: string };
export type Issues = Record<string, Issue[]>;
export const newOption = () => ({ id: crypto.randomUUID(), label: "", correct: false });
export const newQuestion = (): Question => ({
  id: crypto.randomUUID(),
  type: "single_choice",
  prompt: "",
  options: [newOption(), newOption()],
  points: 0,
  knockout: null,
});

export function Feedback({ issues, value }: { issues?: Issue[]; value?: string }) {
  const { t } = useTranslation();
  return issues?.map((issue) => {
    const { start, end, legal_reference: reference } = issue;
    // The server checks trimmed text and returns UTF-16 offsets in that text.
    // Rust trims Unicode White_Space, which includes NEL but excludes U+FEFF.
    const leadingTrimmed = value?.replace(/^\p{White_Space}+/u, "");
    const checked = leadingTrimmed?.replace(/\p{White_Space}+$/u, "");
    const offset = value && leadingTrimmed ? value.length - leadingTrimmed.length : 0;
    const warning = issue.severity === "warn";
    const key = issue.code?.startsWith("assessment.compliance.") ? "compliance" : issue.code?.split(".")[1];
    return (
      <div
        key={`${issue.code}-${start}-${end}`}
        role={warning ? "status" : "alert"}
        className={warning ? "text-warning" : "text-destructive"}
      >
        <p>
          {t(`assessments.errors.${key}`, { defaultValue: t("assessments.errors.invalid") })} {reference}
        </p>
        {value &&
          checked &&
          start !== undefined &&
          end !== undefined &&
          start >= 0 &&
          end > start &&
          end <= checked.length && (
            <p className="text-foreground break-words whitespace-pre-wrap">
              {value.slice(0, offset + start)}
              <mark className="bg-warning-subtle text-foreground underline">
                {value.slice(offset + start, offset + end)}
              </mark>
              {value.slice(offset + end)}
            </p>
          )}
      </div>
    );
  });
}

export function TextField({
  name,
  label,
  value,
  change,
  issues,
  multiline,
}: {
  name: string;
  label: string;
  value: string;
  change: (value: string) => void;
  issues: Issue[] | undefined;
  multiline?: boolean;
}) {
  const Control = multiline ? Textarea : Input;
  return (
    <div className="grid gap-2">
      <Label htmlFor={name}>{label}</Label>
      <Control
        id={name}
        data-testid={name}
        value={value}
        onChange={(event) => change(event.target.value)}
        aria-invalid={issues?.some((issue) => issue.severity !== "warn")}
        aria-describedby={issues?.length ? `${name}-feedback` : undefined}
      />
      <div id={`${name}-feedback`}>
        <Feedback issues={issues} value={value} />
      </div>
    </div>
  );
}

export function QuestionFields({
  question,
  index,
  count,
  disabled,
  questionnaire,
  issues,
  change,
  move,
  remove,
}: {
  question: Question;
  index: number;
  count: number;
  disabled: boolean;
  questionnaire: boolean;
  issues: Issues;
  change: (question: Question) => void;
  move: (step: number) => void;
  remove: () => void;
}) {
  const { t } = useTranslation();
  const prefix = `question-${index}`;
  const path = `/questions/${index}`;
  const { options, type, knockout, points } = question;
  const update = (patch: Partial<Question>) => change({ ...question, ...patch });
  const reset = (next: Question["type"], isKnockout: boolean) =>
    update({
      type: next,
      points: 0,
      knockout: isKnockout ? { disqualifying_option_ids: [] } : null,
      options:
        next === "free_text"
          ? []
          : options.length
            ? options.map((option) => ({ ...option, correct: false }))
            : [newOption(), newOption()],
    });
  const disqualifying = knockout?.disqualifying_option_ids ?? [];
  const changeOptions = (next: Question["options"]) =>
    update({
      options: next,
      knockout: knockout && {
        disqualifying_option_ids: disqualifying.filter((id) => next.some((option) => option.id === id)),
      },
    });
  return (
    <fieldset className="grid min-w-0 gap-3 border-t pt-4">
      <legend className="font-medium">{t("assessments.question", { number: index + 1 })}</legend>
      <div className="flex flex-wrap gap-2">
        {([-1, 1] as const).map((step) => {
          const action = step === -1 ? "up" : "down";
          return (
            <Button
              key={step}
              type="button"
              variant="outline"
              size="sm"
              data-testid={`${prefix}-${action}`}
              disabled={index + step < 0 || index + step >= count}
              onClick={() => move(step)}
            >
              {t(`assessments.${action}`)}
            </Button>
          );
        })}
        <Button type="button" variant="ghost" size="sm" data-testid={`${prefix}-remove`} onClick={remove}>
          {t("assessments.remove")}
        </Button>
      </div>
      <Feedback issues={issues[`${path}/id`]} />
      <Select
        disabled={disabled}
        value={type}
        onValueChange={(next) => {
          if (next === "single_choice" || next === "multiple_choice" || next === "free_text") reset(next, false);
        }}
      >
        <SelectTrigger data-testid={`${prefix}-type`} aria-label={t("assessments.type")}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {(["single_choice", "multiple_choice", "free_text"] as const).map((item) => (
            <SelectItem key={item} value={item} data-testid={`${prefix}-type-${item}`}>
              {t(`assessments.types.${item}`)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Feedback issues={issues[`${path}/type`]} />
      <TextField
        multiline
        name={`${prefix}-prompt`}
        label={t("assessments.prompt")}
        value={question.prompt}
        change={(prompt) => update({ prompt })}
        issues={issues[`${path}/prompt`]}
      />
      {questionnaire && type === "single_choice" && (
        <Label>
          <Checkbox
            disabled={disabled}
            data-testid={`${prefix}-knockout`}
            checked={!!knockout}
            onCheckedChange={(checked) => reset(type, checked === true)}
          />
          {t("assessments.knockout")}
        </Label>
      )}
      {!knockout && type !== "free_text" && (
        <div className="grid gap-2">
          <Label htmlFor={`${prefix}-points`}>{t("assessments.points")}</Label>
          <Input
            data-testid={`${prefix}-points`}
            id={`${prefix}-points`}
            type="number"
            min={0}
            max={100}
            value={points}
            onChange={(event) => {
              const next = Number(event.target.value);
              update({
                points: next,
                options: next ? options : options.map((option) => ({ ...option, correct: false })),
              });
            }}
          />
        </div>
      )}
      <Feedback issues={issues[`${path}/points`]} />
      {options.map((option, position) => {
        const name = `${prefix}-option-${position}`;
        return (
          <div key={option.id} className="grid gap-2">
            <TextField
              name={name}
              label={t("assessments.option", { number: position + 1 })}
              value={option.label}
              change={(label) => changeOptions(options.map((item) => (item === option ? { ...item, label } : item)))}
              issues={issues[`${path}/options/${position}/label`]}
            />
            <Feedback issues={issues[`${path}/options/${position}/id`]} />
            <div className="flex flex-wrap items-center gap-2">
              {(knockout || points > 0) && (
                <Label>
                  <Checkbox
                    disabled={disabled}
                    data-testid={`${name}-answer`}
                    checked={knockout ? disqualifying.includes(option.id) : option.correct}
                    onCheckedChange={(checked) => {
                      if (knockout) {
                        update({
                          knockout: {
                            disqualifying_option_ids: checked
                              ? [...disqualifying, option.id]
                              : disqualifying.filter((id) => id !== option.id),
                          },
                        });
                      } else {
                        update({
                          options: options.map((item) => ({
                            ...item,
                            correct: item === option ? checked === true : type === "multiple_choice" && item.correct,
                          })),
                        });
                      }
                    }}
                  />
                  {t(knockout ? "assessments.disqualify" : "assessments.correct")}
                </Label>
              )}
              {options.length > 2 && (
                <Button
                  type="button"
                  variant="ghost"
                  size="xs"
                  data-testid={`${name}-remove`}
                  onClick={() => changeOptions(options.filter((item) => item !== option))}
                >
                  {t("assessments.remove")}
                </Button>
              )}
            </div>
          </div>
        );
      })}
      {options.length > 0 && options.length < 10 && (
        <Button
          type="button"
          variant="outline"
          data-testid={`${prefix}-add-option`}
          onClick={() => changeOptions([...options, newOption()])}
        >
          {t("assessments.addOption")}
        </Button>
      )}
      <Feedback issues={issues[`${path}/options`]} />
      <Feedback issues={issues[`${path}/knockout`]} />
      <Feedback issues={issues[`${path}/knockout/disqualifying_option_ids`]} />
    </fieldset>
  );
}
