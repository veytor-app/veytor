import { useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

import { type Preview, preview, type Scope, type Sequence, sourcingKey, useProspects } from "./api";
import { occurrences, tokenPattern } from "./templates";

// The server gives ordered sources, not offsets. Only highlight a span when its
// literal boundaries are unambiguous. Keep the ordered sources visible either way.
function spans(template: string, text: string, uses: Preview["facts_used"]) {
  const tokens = [...template.matchAll(tokenPattern())];
  const parts = template.split(/\{[^{}]+\}/g);
  const result: { start: number; end: number; source: string }[] = [];
  let offset = 0;
  for (const [index, token] of tokens.entries()) {
    const before = parts[index] ?? "";
    if (!text.startsWith(before, offset)) return [];
    const start = offset + before.length;
    const after = parts[index + 1] ?? "";
    const end = after ? text.indexOf(after, start) : index === tokens.length - 1 ? text.length : -1;
    const use = uses[index];
    if (!use || use.placeholder !== token[1] || end < start || (after && text.indexOf(after, end + 1) >= 0)) return [];
    result.push({ start, end, source: use.fact });
    offset = end;
  }
  return result;
}
function Rendered({ text, template, uses }: { text: string | null; template: string; uses: Preview["facts_used"] }) {
  const { t } = useTranslation();
  if (text === null) return null;
  const marks = spans(template, text, uses);
  return (
    <p className="wrap-anywhere whitespace-pre-wrap">
      {marks.map(({ start, end, source }, index) => (
        <span key={start}>
          {text.slice(marks[index - 1]?.end ?? 0, start)}
          <mark
            className="bg-accent text-accent-foreground"
            title={t(`sourcing.${source}`, { defaultValue: t("sourcing.unknown") })}
          >
            {text.slice(start, end)}
          </mark>
        </span>
      ))}
      {text.slice(marks.at(-1)?.end ?? 0)}
    </p>
  );
}
function PreviewStep({ step, sequence, index }: { step: Preview; sequence: Sequence; index: number }) {
  const { t } = useTranslation();
  const template = sequence.steps.find((item) => item.id === step.step_id);
  if (!template) return null;
  const subject = template.subject ?? "";
  const body = template.body ?? "";
  const count = [...subject.matchAll(tokenPattern())].length;
  const bodyCount = [...body.matchAll(tokenPattern())].length;
  const bodySources = step.facts_used.slice(step.subject === null ? step.facts_used.length - bodyCount : count);
  const missing = step.missing_facts;
  let cursor = 0;
  return (
    <div className="grid gap-2 border-t pt-3 wrap-anywhere" data-testid={`sourcing-preview-${index}`}>
      <h3 className="font-semibold">
        {t("sourcing.step", { number: index + 1 })} · {t(`sourcing.${step.channel}`)}
      </h3>
      <Rendered text={step.subject} template={subject} uses={step.facts_used} />
      <Rendered text={step.body} template={body + (step.footer_included ? "\n\n" : "")} uses={bodySources} />
      {occurrences(step.whatsapp_parameters, (value) => value ?? "").map(({ value, key }, i) => {
        const source = value === null ? undefined : step.facts_used[cursor++];
        const missingName = template.whatsapp_template?.parameters[i]
          ?.match(tokenPattern())?.[0]
          ?.slice(1, -1)
          .split("|")[0];
        return (
          <p key={key} data-testid={`sourcing-value-${index}-${i}`}>
            {t("sourcing.parameter", { number: i + 1 })} ·{" "}
            {value === null ? (
              <span className="text-destructive">
                {t("sourcing.missing")} {t(`sourcing.${missingName}`, { defaultValue: t("sourcing.unknown") })}
              </span>
            ) : (
              <mark className="bg-accent text-accent-foreground">
                {value} · {t(`sourcing.${source?.fact}`, { defaultValue: t("sourcing.unknown") })}
              </mark>
            )}
          </p>
        );
      })}
      {occurrences(step.facts_used, (item) => `${item.placeholder}:${item.fact}`).map(
        ({ value: { placeholder, fact }, key }) => (
          <p key={key} className="text-muted-foreground" data-testid={`sourcing-source-${index}`}>
            {t(`sourcing.${placeholder}`, { defaultValue: t("sourcing.unknown") })} →{" "}
            {t(`sourcing.${fact}`, { defaultValue: t("sourcing.unknown") })}
          </p>
        ),
      )}
      {missing.length > 0 && (
        <p className="text-destructive" data-testid={`sourcing-missing-${index}`}>
          {t("sourcing.missing")}{" "}
          {missing.map((item) => t(`sourcing.${item}`, { defaultValue: t("sourcing.unknown") })).join(", ")}
        </p>
      )}
    </div>
  );
}
export function SequencePreview({
  sequence,
  scope,
  selected,
  select,
}: {
  sequence: Sequence;
  scope: Scope;
  selected: string;
  select: (id: string) => void;
}) {
  const { t } = useTranslation();
  const [requested, setRequested] = useState(false);
  const choices = useProspects(scope, undefined);
  const items = choices.data?.pages.flatMap((page) => page.items) ?? [];
  const result = useQuery({
    queryKey: [...sourcingKey(scope), "preview", sequence.id, sequence.updated_at, selected],
    queryFn: ({ signal }) => preview(scope, sequence.id, selected, signal),
    enabled: requested && !!selected,
    gcTime: 0,
  });
  return (
    <section className="grid gap-3">
      {choices.error && (
        <QueryError
          error={choices.error}
          testId="sourcing-choices-error"
          message={t("sourcing.loadFailed")}
          retryLabel={t("jobs.retry")}
          onRetry={() => void choices.refetch()}
        />
      )}
      <FieldShell label={t("sourcing.prospect")} testId="sourcing-prospect">
        {(control) => (
          <Select
            value={selected}
            onValueChange={(id) => {
              select(id);
              setRequested(false);
            }}
          >
            <SelectTrigger {...control} className="w-full" data-testid="sourcing-prospect">
              <SelectValue placeholder={t("sourcing.prospect")} />
            </SelectTrigger>
            <SelectContent>
              {items.map((item) => (
                <SelectItem key={item.id} value={item.id} data-testid={`sourcing-option-${item.id}`}>
                  {item.candidate.full_name ?? t("sourcing.hidden")}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      </FieldShell>
      {choices.hasNextPage && (
        <Button
          type="button"
          variant="outline"
          data-testid="sourcing-more-choices"
          disabled={choices.isFetching}
          onClick={() => void choices.fetchNextPage()}
        >
          {t("sourcing.more")}
        </Button>
      )}
      <Button
        type="button"
        variant="outline"
        disabled={!selected || result.isFetching || !items.some((item) => item.id === selected)}
        onClick={() => {
          setRequested(true);
          if (requested) void result.refetch();
        }}
        data-testid="sourcing-preview"
      >
        {t("sourcing.preview")}
      </Button>
      {requested && result.isPending && (
        <QueryLoading testId="sourcing-preview-loading" label={t("sourcing.loading")} />
      )}
      {requested && result.error && (
        <QueryError
          error={result.error}
          message={t("sourcing.loadFailed")}
          retryLabel={t("jobs.retry")}
          testId="sourcing-preview-error"
          onRetry={() => void result.refetch()}
        />
      )}
      {requested &&
        result.data?.steps.map((step, index) => (
          <PreviewStep key={step.step_id} step={step} index={index} sequence={sequence} />
        ))}
    </section>
  );
}
