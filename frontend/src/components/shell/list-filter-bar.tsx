/**
 * The Deel "Filtering People" bar shared by the Jobs and Candidates lists: a search input, a
 * filter chip that opens a popover multi-select, the live result count, and a clear action.
 * Selections apply at once (the count updates with them); the popover keeps Reset and a
 * "Show results" close for the filter itself.
 */
import { useState } from "react";

import { ChevronDown, Search, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";

export type FilterOption<Value extends string> = { value: Value; label: string };

type ListFilterBarProps<Value extends string> = {
  query: string;
  onQueryChange: (query: string) => void;
  searchLabel: string;
  searchPlaceholder: string;
  testIdPrefix: string;
  filterLabel: string;
  options: readonly FilterOption<Value>[];
  selected: readonly Value[];
  onSelectedChange: (selected: Value[]) => void;
  resultCount: number;
  hasFilters: boolean;
  onClear: () => void;
};

/** Search input, one multi-select filter chip, the live count, and Clear filters when set. */
export function ListFilterBar<Value extends string>(props: ListFilterBarProps<Value>) {
  const { t } = useTranslation();
  const {
    query,
    onQueryChange,
    searchLabel,
    searchPlaceholder,
    testIdPrefix,
    filterLabel,
    options,
    selected,
    onSelectedChange,
    resultCount,
    hasFilters,
    onClear,
  } = props;
  const [open, setOpen] = useState(false);

  const toggle = (value: Value, checked: boolean) => {
    onSelectedChange(
      checked ? [...selected.filter((item) => item !== value), value] : selected.filter((item) => item !== value),
    );
  };

  return (
    <div className="flex flex-wrap items-center gap-2" data-testid={`${testIdPrefix}-filters`}>
      <div className="relative w-full max-w-xs">
        <Search
          size={16}
          strokeWidth={1.75}
          aria-hidden="true"
          className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2"
        />
        <label htmlFor={`${testIdPrefix}-search`} className="sr-only">
          {searchLabel}
        </label>
        <Input
          id={`${testIdPrefix}-search`}
          type="search"
          value={query}
          placeholder={searchPlaceholder}
          data-testid={`${testIdPrefix}-search`}
          className="pl-8"
          onChange={(event) => onQueryChange(event.target.value)}
        />
      </div>

      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button
            variant="outline"
            size="sm"
            className="rounded-full"
            data-testid={`${testIdPrefix}-filter`}
            aria-expanded={open}
          >
            {filterLabel}
            {selected.length > 0 ? (
              <span
                className="bg-secondary text-secondary-foreground flex size-5 items-center justify-center rounded-full font-mono text-xs tabular-nums"
                data-testid={`${testIdPrefix}-filter-count`}
              >
                {selected.length}
              </span>
            ) : null}
            <ChevronDown size={16} strokeWidth={1.75} aria-hidden="true" />
          </Button>
        </PopoverTrigger>
        <PopoverContent data-testid={`${testIdPrefix}-filter-popover`} className="w-64 p-2">
          <fieldset className="flex flex-col">
            <legend className="sr-only">{filterLabel}</legend>
            {options.map((option) => {
              const id = `${testIdPrefix}-option-${option.value}`;
              return (
                <div key={option.value} className="hover:bg-secondary flex items-center gap-2 rounded-md px-2 py-2">
                  <Checkbox
                    id={id}
                    checked={selected.includes(option.value)}
                    data-testid={`${testIdPrefix}-option-${option.value}`}
                    onCheckedChange={(checked) => toggle(option.value, checked === true)}
                  />
                  <Label htmlFor={id} className="flex-1 cursor-pointer text-sm font-normal">
                    {option.label}
                  </Label>
                </div>
              );
            })}
          </fieldset>
          <div className="mt-2 flex items-center justify-between border-t px-2 pt-2">
            <Button
              variant="ghost"
              size="sm"
              data-testid={`${testIdPrefix}-filter-reset`}
              disabled={selected.length === 0}
              onClick={() => onSelectedChange([])}
            >
              {t("common.filters.reset")}
            </Button>
            <Button size="sm" data-testid={`${testIdPrefix}-filter-apply`} onClick={() => setOpen(false)}>
              {t("common.filters.showResults", { count: resultCount })}
            </Button>
          </div>
        </PopoverContent>
      </Popover>

      <span className="text-muted-foreground text-sm" aria-live="polite" data-testid={`${testIdPrefix}-result-count`}>
        {t("common.filters.results", { count: resultCount })}
      </span>

      {hasFilters ? (
        <Button variant="ghost" size="sm" className="ml-auto" data-testid={`${testIdPrefix}-clear`} onClick={onClear}>
          <X size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("common.filters.clear")}
        </Button>
      ) : null}
    </div>
  );
}
