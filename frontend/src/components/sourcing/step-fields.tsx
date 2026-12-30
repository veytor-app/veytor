import { useRef, useState } from "react";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { complianceFindingLabel } from "@/components/jobs/job-compliance";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";

import type { Sequence, Step } from "./api";
import { Choice } from "./fields";
import { type Fact, facts, newStep, occurrences, smsLength } from "./templates";

type Props = {
  step: Step;
  index: number;
  total: number;
  change: (step: Step) => void;
  move: (delta: number) => void;
  remove: () => void;
  error: (path: string) => string | undefined;
  findings: Sequence["findings"];
};
export function StepFields({ step, index, total, change, move, remove, error, findings }: Props) {
  const { t } = useTranslation();
  const [fact, setFact] = useState<Fact>("first_name");
  const [fallback, setFallback] = useState("");
  const subject = useRef<HTMLInputElement>(null);
  const body = useRef<HTMLTextAreaElement>(null);
  const [target, setTarget] = useState<"subject" | "body">("body");
  const template = step.whatsapp_template;
  const path = `/steps/${index}/`;
  const id = (key: string) => `sourcing-${key}-${index}`;
  const token = (key: Fact) => `{${key}${fallback.trim() ? `|${fallback.trim()}` : ""}}`;
  const invalidFallback = /[{}|]/.test(fallback) || [...fallback].length > 60;
  function insert() {
    const input = target === "subject" ? subject.current : body.current;
    if (!input) return;
    const start = input.selectionStart ?? input.value.length;
    const value = token(fact);
    change({ ...step, [target]: input.value.slice(0, start) + value + input.value.slice(input.selectionEnd ?? start) });
    input.focus();
    requestAnimationFrame(() => input.setSelectionRange(start + value.length, start + value.length));
  }
  function updateTemplate(patch: Partial<NonNullable<Step["whatsapp_template"]>>) {
    if (template) change({ ...step, whatsapp_template: { ...template, ...patch } });
  }
  function parameter(position: number, value: string) {
    updateTemplate({ parameters: template?.parameters.map((item, i) => (position === i ? value : item)) ?? [] });
  }
  const count = step.channel === "sms" ? smsLength(step.body ?? "", window.location.origin) : 0;
  return (
    <fieldset className="bg-card shadow-card grid min-w-0 gap-4 rounded-xl border p-4" data-testid={id("step")}>
      <legend className="font-display font-semibold">{t("sourcing.step", { number: index + 1 })}</legend>
      <div className="flex flex-wrap gap-2">
        <Button
          size="xs"
          type="button"
          variant="outline"
          disabled={index === 0}
          onClick={() => move(-1)}
          data-testid={id("up")}
        >
          {t("sourcing.up")}
        </Button>
        <Button
          size="xs"
          type="button"
          variant="outline"
          disabled={index === total - 1}
          onClick={() => move(1)}
          data-testid={id("down")}
        >
          {t("sourcing.down")}
        </Button>
        <Button
          size="xs"
          type="button"
          variant="ghost"
          disabled={total === 1}
          onClick={remove}
          data-testid={id("remove")}
        >
          {t("sourcing.remove")}
        </Button>
      </div>
      <div className="grid gap-3 sm:grid-cols-2">
        <Choice
          id={`channel-${index}`}
          label={t("sourcing.channel")}
          value={step.channel}
          options={["email", "sms", "whatsapp"] as const}
          display={(item) => t(`sourcing.${item}`)}
          change={(item) => {
            change(newStep(item, step.wait_days, step.id));
            setTarget("body");
          }}
        />
        <FieldShell testId={id("days")} label={t("sourcing.days")} error={error(`${path}wait_days`)}>
          {(control) => (
            <Input
              {...control}
              type="number"
              min={1}
              max={30}
              disabled={index === 0}
              value={step.wait_days}
              data-testid={id("days")}
              onChange={(event) => change({ ...step, wait_days: Number(event.target.value) })}
            />
          )}
        </FieldShell>
      </div>
      {template ? (
        <>
          {(["name", "language"] as const).map((key) => (
            <FieldShell
              key={key}
              testId={id(key)}
              label={t(`sourcing.template_${key}`)}
              error={error(`${path}whatsapp_template/${key}`)}
            >
              {(control) => (
                <Input
                  {...control}
                  required
                  value={template[key]}
                  data-testid={id(key === "name" ? "template" : key)}
                  onChange={(event) => updateTemplate({ [key]: event.target.value })}
                />
              )}
            </FieldShell>
          ))}
          {occurrences(template.parameters, (item) => item).map(({ value, key }, i) => (
            <div key={key} className="grid gap-2">
              <Choice
                id={`mapping-${index}-${i}`}
                label={t("sourcing.parameter", { number: i + 1 })}
                value={
                  facts.find((item) => value.startsWith(`{${item}}`) || value.startsWith(`{${item}|`)) ?? "first_name"
                }
                options={facts}
                display={(item) => t(`sourcing.${item}`)}
                error={error(`${path}whatsapp_template/parameters/${i}`)}
                change={(item) => parameter(i, token(item))}
              />
              <div className="flex items-center justify-between gap-2">
                <span className="wrap-anywhere">{value}</span>
                <Button
                  size="xs"
                  variant="ghost"
                  type="button"
                  data-testid={`${id("drop")}-${i}`}
                  onClick={() =>
                    updateTemplate({ parameters: template.parameters.filter((_, position) => i !== position) })
                  }
                >
                  {t("sourcing.remove")}
                </Button>
              </div>
            </div>
          ))}
        </>
      ) : (
        <>
          {step.channel === "email" && (
            <FieldShell testId={id("subject")} label={t("sourcing.subject")} error={error(`${path}subject`)}>
              {(control) => (
                <Input
                  {...control}
                  ref={subject}
                  required
                  data-testid={id("subject")}
                  value={step.subject ?? ""}
                  onFocus={() => setTarget("subject")}
                  onChange={(event) => change({ ...step, subject: event.target.value })}
                />
              )}
            </FieldShell>
          )}
          <FieldShell testId={id("body")} label={t("sourcing.body")} error={error(`${path}body`)}>
            {(control) => (
              <Textarea
                {...control}
                ref={body}
                required
                data-testid={id("body")}
                value={step.body ?? ""}
                onFocus={() => setTarget("body")}
                onChange={(event) => change({ ...step, body: event.target.value })}
              />
            )}
          </FieldShell>
          {count > 0 && (
            <output
              data-testid={id("count")}
              className={count > 1600 ? "text-destructive tabular-nums" : "text-muted-foreground tabular-nums"}
            >
              {t("sourcing.count", { count })}
            </output>
          )}
        </>
      )}
      <p data-testid={id("warning")} className="text-muted-foreground">
        {t("sourcing.warning")}
      </p>
      {!template && (
        <Choice
          id={`fact-${index}`}
          label={t("sourcing.fact")}
          options={facts}
          display={(item) => t(`sourcing.${item}`)}
          value={fact}
          change={setFact}
        />
      )}
      <FieldShell
        label={t("sourcing.fallback")}
        testId={id("fallback")}
        error={invalidFallback ? t("sourcing.badFallback") : undefined}
      >
        {(control) => (
          <Input
            {...control}
            value={fallback}
            data-testid={id("fallback")}
            onChange={(event) => setFallback(event.target.value)}
          />
        )}
      </FieldShell>
      {template ? (
        <Button
          type="button"
          variant="outline"
          data-testid={id("parameter")}
          disabled={invalidFallback}
          onClick={() => updateTemplate({ parameters: [...template.parameters, token("first_name")] })}
        >
          {t("sourcing.addParameter")}
        </Button>
      ) : (
        <Button type="button" variant="outline" data-testid={id("insert")} disabled={invalidFallback} onClick={insert}>
          {t("sourcing.insert", { field: t(`sourcing.${target}`) })}
        </Button>
      )}
      {findings
        .filter((item) => item.pointer.startsWith(path))
        .map((item) => (
          <p key={item.pointer + item.rule_id + item.start} className="text-warning" data-testid={id("finding")}>
            {complianceFindingLabel(t, item)} {item.excerpt}
          </p>
        ))}
    </fieldset>
  );
}
