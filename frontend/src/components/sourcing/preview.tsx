import { useEffect, useState } from "react";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

import {
  type Preview,
  preview,
  readSequence,
  type Scope,
  type Sequence,
  sequencesKey,
  sourcingKey,
  useProspects,
} from "./api";
import { occurrences } from "./templates";

function Rendered({ text, marks }: { text: string | null; marks: Preview["subject_spans"] }) {
  const { t } = useTranslation();
  if (text === null) return null;
  return (
    <p className="wrap-anywhere whitespace-pre-wrap">
      {marks.map(({ start, end, fact }, index) => (
        <span key={start}>
          {text.slice(marks[index - 1]?.end ?? 0, start)}
          <mark
            className="bg-accent text-accent-foreground"
            title={t(`sourcing.${fact}`, { defaultValue: t("sourcing.unknown") })}
          >
            {text.slice(start, end)}
          </mark>
        </span>
      ))}
      {text.slice(marks.at(-1)?.end ?? 0)}
    </p>
  );
}
function PreviewStep({ step, index }: { step: Preview; index: number }) {
  const { t } = useTranslation();
  const missing = step.missing_facts;
  let cursor = 0;
  return (
    <div className="grid gap-2 border-t pt-3 wrap-anywhere" data-testid={`sourcing-preview-${index}`}>
      <h3 className="font-semibold">
        {t("sourcing.step", { number: index + 1 })} · {t(`sourcing.${step.channel}`)}
      </h3>
      <Rendered text={step.subject} marks={step.subject_spans} />
      <Rendered text={step.body} marks={step.body_spans} />
      {occurrences(step.whatsapp_parameters, (value) => value ?? "").map(({ value, key }, i) => {
        const source = value === null ? undefined : step.facts_used[cursor++];
        const missingName = step.whatsapp_placeholders[i];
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
  refresh,
}: {
  sequence: Sequence;
  scope: Scope;
  selected: string;
  select: (id: string) => void;
  refresh: (sequence: Sequence) => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [requested, setRequested] = useState(false);
  const choices = useProspects(scope, undefined);
  const items = choices.data?.pages.flatMap((page) => page.items) ?? [];
  const result = useQuery({
    queryKey: [...sourcingKey(scope), "preview", sequence.id, sequence.updated_at, selected],
    queryFn: async ({ signal }) => {
      const response = await preview(scope, sequence.id, selected, signal);
      if (response.sequence_updated_at === sequence.updated_at) return { steps: response.steps };
      const latest = await readSequence(scope, sequence.id, signal);
      return { latest };
    },
    enabled: requested && !!selected,
    gcTime: 0,
  });
  const latest = result.data?.latest;
  useEffect(() => {
    if (!requested || !latest || result.isFetching || result.error) return;
    refresh(latest);
    void client.invalidateQueries({ queryKey: sequencesKey(scope) });
  }, [requested, latest, result.isFetching, result.error, refresh, client, scope]);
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
        !result.isFetching &&
        !result.error &&
        result.data?.steps?.map((step, index) => <PreviewStep key={step.step_id} step={step} index={index} />)}
    </section>
  );
}
