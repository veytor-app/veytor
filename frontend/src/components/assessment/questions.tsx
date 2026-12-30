import { useState } from "react";

import { useTranslation } from "react-i18next";

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import type { Answer, AnswerValue, Item, RunnerState } from "@/lib/assessment-api";
import type { Runner, View } from "@/lib/assessment-runner";
import { isTranslationKey } from "@/lib/i18n";

type Props = { state: RunnerState; view: View; runner: Runner; position: string };
export function Questions({ state, view, runner, position }: Props) {
  const { t } = useTranslation();
  const items = state.items ?? [];
  const [index, setIndex] = useState(() => {
    try {
      const saved = sessionStorage.getItem(position);
      return Math.max(
        0,
        items.findIndex((item) => item.id === saved),
      );
    } catch {
      return 0;
    }
  });
  const item = items[index];
  if (!item) return null;
  const answers = state.answers ?? {};
  const unanswered = items.flatMap((item, i) => (answers[item.id] ? [] : [i + 1]));
  const go = (i: number) => {
    const next = items[i];
    if (!next) return;
    setIndex(i);
    try {
      sessionStorage.setItem(position, next.id);
    } catch {
      // The position is optional. Navigation still works within this page.
    }
  };
  const save = view.saves?.[item.id] ?? (answers[item.id] ? "saved" : undefined);
  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span data-testid="assessment-progress">
          {t("assessments.runner.progress", { number: index + 1, total: items.length })}
        </span>
        <Select value={String(index)} onValueChange={(value) => go(Number(value))}>
          <SelectTrigger aria-label={t("assessments.runner.jump")} data-testid="assessment-jump">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {items.map((q, i) => (
              <SelectItem key={q.id} value={String(i)} data-testid={`assessment-jump-${i}`}>
                {t("assessments.runner.question", { number: i + 1 })}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      <fieldset
        disabled={view.unavailable}
        data-testid="assessment-question"
        key={item.id}
        className="min-w-0 space-y-4"
      >
        <legend className="font-semibold">{"prompt" in item ? item.prompt : t("assessments.runner.disc")}</legend>
        <Fields item={item} answer={answers[item.id]} edit={(value) => runner.edit(item.id, value)} />
      </fieldset>
      <div role="status" data-testid="assessment-save">
        {save ? t(`assessments.runner.${save}`) : null}
        {save === "failed" ? (
          <Button
            variant="outline"
            data-testid="assessment-retry"
            disabled={view.unavailable}
            onClick={() => runner.retry(item.id)}
          >
            {t("assessments.runner.retry")}
          </Button>
        ) : null}
      </div>
      <div className="flex flex-wrap justify-between gap-2">
        <Button
          variant="outline"
          data-testid="assessment-previous"
          disabled={index === 0}
          onClick={() => go(index - 1)}
        >
          {t("assessments.runner.previous")}
        </Button>
        {index < items.length - 1 ? (
          <Button data-testid="assessment-next" onClick={() => go(index + 1)}>
            {t("assessments.runner.next")}
          </Button>
        ) : null}
        <AlertDialog>
          <AlertDialogTrigger asChild>
            <Button
              variant={index === items.length - 1 ? "default" : "outline"}
              disabled={view.unavailable}
              data-testid="assessment-submit"
            >
              {t("assessments.runner.submit")}
            </Button>
          </AlertDialogTrigger>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>{t("assessments.runner.confirm")}</AlertDialogTitle>
              <AlertDialogDescription data-testid="assessment-unanswered">
                {unanswered.length
                  ? t("assessments.runner.unanswered", { numbers: unanswered.join(", ") })
                  : t("assessments.runner.complete")}
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel data-testid="assessment-cancel">{t("assessments.runner.cancel")}</AlertDialogCancel>
              <AlertDialogAction
                data-testid="assessment-confirm"
                disabled={view.unavailable}
                onClick={() => runner.submit()}
              >
                {t("assessments.runner.submit")}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      </div>
    </div>
  );
}

type FieldProps = { item: Item; answer?: Answer; edit: (value: AnswerValue) => void };
function Fields({ item, answer, edit }: FieldProps) {
  if ("statements" in item) return <DiscFields item={item} answer={answer} edit={edit} />;
  if (item.type === "free_text")
    return (
      <Textarea
        aria-label={item.prompt}
        data-testid="assessment-text"
        maxLength={5000}
        value={answer && "text" in answer ? answer.text : ""}
        onChange={(event) => edit({ text: event.target.value })}
      />
    );
  const selected = answer && "option_ids" in answer ? answer.option_ids : [];
  return (
    <div className="space-y-3">
      {item.options.map((option, i) => {
        const id = `assessment-option-${i}`;
        const checked = selected.includes(option.id);
        return (
          <Label
            key={option.id}
            htmlFor={id}
            className="has-checked:border-primary cursor-pointer rounded-md border p-4"
          >
            {item.type === "single_choice" ? (
              <input
                className="accent-primary"
                type="radio"
                name={item.id}
                id={id}
                data-testid={id}
                checked={answer && "option_id" in answer ? answer.option_id === option.id : false}
                onChange={() => edit({ option_id: option.id })}
              />
            ) : (
              <Checkbox
                id={id}
                data-testid={id}
                checked={checked}
                disabled={checked && selected.length === 1}
                onCheckedChange={(on) =>
                  edit({ option_ids: on ? [...selected, option.id] : selected.filter((value) => value !== option.id) })
                }
              />
            )}
            {option.label}
          </Label>
        );
      })}
    </div>
  );
}

function DiscFields({ item, answer, edit }: FieldProps & { item: Extract<Item, { statements: string[] }> }) {
  const { t, i18n } = useTranslation();
  const [first, setFirst] = useState<Partial<Record<"most" | "least", string>>>({});
  const pair = answer && "most" in answer ? answer : first;
  return (
    <div className="grid grid-cols-[2fr_1fr_1fr] items-center gap-3 sm:grid-cols-[1fr_auto_auto]">
      <span />
      <span className="text-center">{t("assessments.runner.most")}</span>
      <span className="text-center">{t("assessments.runner.least")}</span>
      {item.statements.map((id, i) => {
        const key = `assessments.disc.v1.${id}`;
        const statement = isTranslationKey(i18n, key) ? t(key) : id;
        return (
          <div key={id} className="contents">
            <span>{statement}</span>
            {(["most", "least"] as const).map((side) => {
              const other = side === "most" ? "least" : "most";
              return (
                <Label
                  key={side}
                  className="has-checked:border-primary cursor-pointer justify-center rounded-md border p-4"
                >
                  <input
                    className="accent-primary"
                    type="radio"
                    name={side}
                    aria-label={`${t(`assessments.runner.${side}`)} — ${statement}`}
                    data-testid={`assessment-${side}-${i}`}
                    checked={pair[side] === id}
                    disabled={pair[other] === id}
                    onChange={() => {
                      const next = { ...pair, [side]: id };
                      if (next.most && next.least) edit({ most: next.most, least: next.least });
                      else setFirst(next);
                    }}
                  />
                </Label>
              );
            })}
          </div>
        );
      })}
    </div>
  );
}
