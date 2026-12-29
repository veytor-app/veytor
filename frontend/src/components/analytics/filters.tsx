import { type FormEvent, useState } from "react";

import { ChevronDown } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { useMe } from "@/lib/access";
import {
  type AnalyticsSearch,
  analyticsUnitIds,
  DEFAULT_FEEDBACK_SLA_HOURS,
  DEFAULT_PERIOD,
  feedbackSlaSchema,
  hasCustomRange,
  MAX_FEEDBACK_SLA_HOURS,
  PERIOD_PRESETS,
  periodProblem,
  periodRange,
} from "@/lib/analytics";

type Change = (next: AnalyticsSearch) => void;

export function PeriodPicker({ search, change }: { search: AnalyticsSearch; change: Change }) {
  const { t } = useTranslation();
  const custom = hasCustomRange(search);
  const [editing, setEditing] = useState(false);
  const range = periodRange(search);
  // Once the URL carries a custom range, the URL alone says that it is selected.
  if (editing && custom) setEditing(false);
  return (
    <div className="flex flex-col gap-2">
      <fieldset className="flex flex-wrap gap-1">
        <legend className="sr-only">{t("analytics.period")}</legend>
        {PERIOD_PRESETS.map((days) => {
          const active = !custom && !editing && (search.period ?? DEFAULT_PERIOD) === days;
          return (
            <Button
              key={days}
              size="sm"
              variant={active ? "secondary" : "ghost"}
              aria-pressed={active}
              onClick={() => {
                setEditing(false);
                change({ ...search, period: days, from: undefined, to: undefined });
              }}
              data-testid={`analytics-period-${days}`}
            >
              {t("analytics.days", { days })}
            </Button>
          );
        })}
        <Button
          size="sm"
          variant={custom || editing ? "secondary" : "ghost"}
          aria-pressed={custom || editing}
          aria-expanded={custom || editing}
          onClick={() => setEditing(true)}
          data-testid="analytics-period-custom"
        >
          {t("analytics.custom")}
        </Button>
      </fieldset>
      {custom || editing ? (
        // `editing` outlives Apply: the URL changes later, and the form must not unmount in between.
        <CustomRange range={range} apply={(from, to) => change({ ...search, period: undefined, from, to })} />
      ) : null}
    </div>
  );
}

function CustomRange({
  range,
  apply,
}: {
  range: { from: string; to: string };
  apply: (from: string, to: string) => void;
}) {
  const { t } = useTranslation();
  const [from, setFrom] = useState(range.from);
  const [to, setTo] = useState(range.to);
  const [submitted, setSubmitted] = useState(false);
  // A new range from the URL resets the fields. A remount would drop the focus.
  const [shownRange, setShownRange] = useState(range);
  if (range.from !== shownRange.from || range.to !== shownRange.to) {
    setShownRange(range);
    setFrom(range.from);
    setTo(range.to);
    setSubmitted(false);
  }
  const problem = periodProblem(from, to);
  function submit(event: FormEvent) {
    event.preventDefault();
    setSubmitted(true);
    if (!problem) apply(from, to);
  }
  return (
    <form onSubmit={submit} className="flex flex-wrap items-end gap-2" noValidate>
      <div className="flex flex-col gap-1">
        <Label htmlFor="analytics-from">{t("analytics.from")}</Label>
        <Input
          id="analytics-from"
          type="date"
          value={from}
          onChange={(event) => setFrom(event.target.value)}
          className="w-40 font-mono"
          data-testid="analytics-from"
        />
      </div>
      <div className="flex flex-col gap-1">
        <Label htmlFor="analytics-to">{t("analytics.to")}</Label>
        <Input
          id="analytics-to"
          type="date"
          value={to}
          onChange={(event) => setTo(event.target.value)}
          className="w-40 font-mono"
          data-testid="analytics-to"
        />
      </div>
      <Button type="submit" variant="outline" data-testid="analytics-apply">
        {t("analytics.apply")}
      </Button>
      {submitted && problem ? (
        <p role="alert" data-testid="analytics-period-error" className="text-destructive w-full text-sm">
          {t(`analytics.periodProblem.${problem}`)}
        </p>
      ) : null}
    </form>
  );
}

export function UnitFilter({ search, change }: { search: AnalyticsSearch; change: Change }) {
  const { t } = useTranslation();
  const me = useMe();
  const readable = analyticsUnitIds(me);
  const units = (me?.business_units ?? []).filter(({ id }) => readable.includes(id));
  const selected = search.unit ?? [];
  const only = selected.length === 1 ? units.find(({ id }) => id === selected[0]) : undefined;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="outline" size="sm" data-testid="analytics-units">
          {only ? (
            <bdi {...USER_CONTENT}>{only.name}</bdi>
          ) : selected.length === 0 ? (
            t("analytics.allUnits")
          ) : (
            t("analytics.unitCount", { count: selected.length })
          )}
          <ChevronDown size={16} strokeWidth={1.75} aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start">
        {units.map((unit) => (
          <DropdownMenuCheckboxItem
            key={unit.id}
            checked={selected.includes(unit.id)}
            onSelect={(event) => event.preventDefault()}
            onCheckedChange={(checked) => {
              const next = checked ? [...selected, unit.id] : selected.filter((id) => id !== unit.id);
              // A job belongs to one unit, so a new unit choice shows every job again.
              change({ ...search, unit: next.length ? next : undefined, job: undefined });
            }}
            data-testid={`analytics-unit-${unit.id}`}
          >
            <bdi {...USER_CONTENT}>{unit.name}</bdi>
          </DropdownMenuCheckboxItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

const ALL_JOBS = "all";

export function JobFilter({
  search,
  change,
  jobs,
}: {
  search: AnalyticsSearch;
  change: Change;
  jobs: { key: string; label?: string | null }[];
}) {
  const { t } = useTranslation();
  return (
    <Select
      value={search.job ?? ALL_JOBS}
      onValueChange={(job) => change({ ...search, job: job === ALL_JOBS ? undefined : job })}
    >
      <SelectTrigger
        size="sm"
        className="max-w-full sm:w-64"
        aria-label={t("analytics.job")}
        data-testid="analytics-job-filter"
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={ALL_JOBS} data-testid="analytics-job-option-all">
          {t("analytics.allJobs")}
        </SelectItem>
        {search.job && !jobs.some((job) => job.key === search.job) ? (
          <SelectItem value={search.job} data-testid="analytics-job-option-unlisted">
            {t("analytics.unlistedJob")}
          </SelectItem>
        ) : null}
        {jobs.map((job) => (
          <SelectItem key={job.key} value={job.key} data-testid={`analytics-job-option-${job.key}`}>
            <bdi {...USER_CONTENT}>{job.label}</bdi>
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/** The hours within which feedback counts as on time, on Interviews & SLA only (spec §7.6). */
export function FeedbackSlaFilter({ search, change }: { search: AnalyticsSearch; change: Change }) {
  const { t } = useTranslation();
  const applied = String(search.feedback_sla_hours ?? DEFAULT_FEEDBACK_SLA_HOURS);
  const [hours, setHours] = useState(applied);
  const [invalid, setInvalid] = useState(false);
  // A new value from the URL resets the field. A remount would drop the focus.
  const [shown, setShown] = useState(applied);
  if (applied !== shown) {
    setShown(applied);
    setHours(applied);
    setInvalid(false);
  }
  function submit(event: FormEvent) {
    event.preventDefault();
    const parsed = feedbackSlaSchema.safeParse(Number(hours));
    setInvalid(!parsed.success);
    if (parsed.success) change({ ...search, feedback_sla_hours: parsed.data });
  }
  return (
    <form onSubmit={submit} className="flex flex-wrap items-center gap-2" noValidate>
      <Label htmlFor="analytics-sla">{t("analytics.feedbackSla")}</Label>
      <Input
        id="analytics-sla"
        type="number"
        inputMode="numeric"
        min={1}
        max={MAX_FEEDBACK_SLA_HOURS}
        value={hours}
        onChange={(event) => setHours(event.target.value)}
        aria-invalid={invalid}
        aria-describedby={invalid ? "analytics-sla-error" : undefined}
        className="w-24 tabular-nums"
        data-testid="analytics-sla"
      />
      <Button type="submit" variant="outline" size="sm" data-testid="analytics-sla-apply">
        {t("analytics.apply")}
      </Button>
      {invalid ? (
        <p
          id="analytics-sla-error"
          role="alert"
          data-testid="analytics-sla-error"
          className="text-destructive w-full text-sm"
        >
          {t("analytics.feedbackSlaProblem", { max: MAX_FEEDBACK_SLA_HOURS })}
        </p>
      ) : null}
    </form>
  );
}
