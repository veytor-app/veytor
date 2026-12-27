import { useEffect, useRef, useState } from "react";

import { Search, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import type { Stage } from "@/lib/pipeline/api";
import { ENTERED_PRESETS, isFiltered, type PipelineView, SCORECARD_STATUSES, searchable } from "@/lib/pipeline/filters";

import { stageName } from "./labels";

const ANY = "any";
const DEBOUNCE_MS = 350;

export function BoardFilters({
  view,
  stages,
  canSearch,
  change,
}: {
  view: PipelineView;
  stages: Stage[];
  canSearch: boolean;
  change: (view: PipelineView) => void;
}) {
  const { t } = useTranslation();
  const [text, setText] = useState(view.q ?? "");
  const committed = useRef(view.q);
  const latest = useRef(view);
  latest.current = view;

  // A reload, a shared link, or "Clear all" changes the URL without touching the field.
  useEffect(() => {
    if (view.q !== committed.current) {
      committed.current = view.q;
      setText(view.q ?? "");
    }
  }, [view.q]);

  function commit(value: string) {
    const term = value.trim();
    const q = searchable(term) ? term : undefined;
    if (q === committed.current) return;
    committed.current = q;
    change({ ...latest.current, q });
  }

  // biome-ignore lint/correctness/useExhaustiveDependencies: only typing starts the debounce.
  useEffect(() => {
    const timer = setTimeout(() => commit(text), DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [text]);

  const tooShort = text.trim().length > 0 && !searchable(text.trim());
  const set = <K extends keyof PipelineView>(key: K, value: string) =>
    change({ ...view, [key]: value === ANY ? undefined : value });

  return (
    <search data-testid="pipeline-filters" className="mb-4 flex flex-wrap items-end gap-2">
      {canSearch && (
        <div className="grid min-w-0 flex-1 basis-64 gap-1.5">
          <Label htmlFor="pipeline-search" className="text-muted-foreground text-xs leading-4 font-medium">
            {t("pipeline.search.label")}
          </Label>
          <div className="relative">
            <Search
              size={16}
              strokeWidth={1.75}
              aria-hidden
              className="text-muted-foreground pointer-events-none absolute start-4 top-3"
            />
            <Input
              id="pipeline-search"
              type="search"
              autoComplete="off"
              maxLength={100}
              className="h-10 ps-11 [&::-webkit-search-cancel-button]:hidden"
              value={text}
              placeholder={t("pipeline.search.placeholder")}
              aria-describedby={tooShort ? "pipeline-search-hint" : undefined}
              data-testid="pipeline-search"
              onChange={(event) => setText(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") commit(text);
              }}
            />
          </div>
          {tooShort && (
            <p id="pipeline-search-hint" data-testid="pipeline-search-hint" className="text-muted-foreground text-xs">
              {t("pipeline.search.tooShort")}
            </p>
          )}
        </div>
      )}
      <FilterSelect
        label={t("pipeline.filters.column")}
        testId="pipeline-filter-column"
        value={view.stage}
        onChange={(value) => set("stage", value)}
        anyLabel={t("pipeline.filters.allColumns")}
        options={stages.map((stage) => ({ value: stage.id, label: stageName(t, stage) }))}
      />
      <FilterSelect
        label={t("pipeline.filters.entered")}
        testId="pipeline-filter-entered"
        value={view.entered}
        onChange={(value) => set("entered", value)}
        anyLabel={t("pipeline.filters.anyTime")}
        options={ENTERED_PRESETS.map((value) => ({ value, label: t(`pipeline.filters.enteredOptions.${value}`) }))}
      />
      <FilterSelect
        label={t("pipeline.filters.scorecards")}
        testId="pipeline-filter-scorecards"
        value={view.scorecards}
        onChange={(value) => set("scorecards", value)}
        anyLabel={t("pipeline.filters.anyScorecards")}
        options={SCORECARD_STATUSES.map((value) => ({ value, label: t(`pipeline.filters.scorecardOptions.${value}`) }))}
      />
      <Button
        type="button"
        variant="ghost"
        size="sm"
        disabled={!isFiltered(view) && text === ""}
        data-testid="pipeline-clear-all"
        onClick={() => {
          committed.current = undefined;
          setText("");
          change({});
        }}
      >
        <X size={16} strokeWidth={1.75} aria-hidden />
        {t("pipeline.filters.clearAll")}
      </Button>
    </search>
  );
}

function FilterSelect({
  label,
  testId,
  value,
  onChange,
  anyLabel,
  options,
}: {
  label: string;
  testId: string;
  value: string | undefined;
  onChange: (value: string) => void;
  anyLabel: string;
  options: { value: string; label: string }[];
}) {
  return (
    <div className="grid min-w-0 gap-1.5 max-sm:flex-1 max-sm:basis-[40%]">
      <span className="text-muted-foreground text-xs font-medium">{label}</span>
      <Select value={value ?? ANY} onValueChange={onChange}>
        <SelectTrigger size="sm" className="w-48 max-w-full max-sm:w-full" aria-label={label} data-testid={testId}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent position="popper">
          <SelectItem value={ANY} data-testid={`${testId}-any`}>
            {anyLabel}
          </SelectItem>
          {options.map((option) => (
            <SelectItem key={option.value} value={option.value} data-testid={`${testId}-${option.value}`}>
              {option.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}
