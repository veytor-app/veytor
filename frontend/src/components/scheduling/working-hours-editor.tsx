import { type FormEvent, useId, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { Plus, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useMe } from "@/lib/access";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import {
  copyToWeekdays,
  DAYS,
  type Day,
  draftInterval,
  draftOf,
  MAX_INTERVALS,
  NEW_INTERVAL,
  type PreferencesDraft,
  type PreferencesErrors,
  preferencesErrors,
  preferencesQuery,
  requestOf,
  type SchedulingPreferences,
  savePreferences,
  WEEKDAYS,
} from "@/lib/scheduling/preferences";
import { fieldErrorKey } from "@/lib/server-errors";

/** The signed-in user's own working hours (spec S5 item 1). Its route only mounts it. */
export function WorkingHoursEditor() {
  const user = useMe()?.user?.id;
  return user ? <Stored key={user} user={user} /> : null;
}

function Stored({ user }: { user: string }) {
  const { t } = useTranslation();
  const query = useQuery(preferencesQuery(user));
  // Latch the first good read: a later failed refetch must not unmount the form and its draft.
  const [stored, setStored] = useState<SchedulingPreferences>();
  if (!stored && query.data && query.isFetchedAfterMount && !query.isError) setStored(query.data);
  if (stored) return <Form user={user} stored={stored} />;
  if (query.isError && !query.isFetching) {
    return (
      <QueryError
        error={query.error}
        testId="hours-load-error"
        message={t("settings.workingHours.loadError")}
        retryLabel={t("settings.workingHours.retry")}
        onRetry={() => void query.refetch()}
      />
    );
  }
  return <QueryLoading testId="hours-loading" label={t("settings.workingHours.loading")} />;
}

// The form keeps itself once it is shown: a later read never replaces what the user is typing.
function Form({ user, stored }: { user: string; stored: SchedulingPreferences }) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const zonesId = useId();
  const [draft, setDraft] = useState(() => draftOf(stored));
  const [errors, setErrors] = useState<PreferencesErrors>({});
  // An edit made while a save is in flight is not part of what was saved.
  const [edited, setEdited] = useState(false);
  const save = useMutation({
    mutationFn: savePreferences,
    // Fail offline: a paused save would run on reconnect, unasked.
    networkMode: "always",
    onSuccess: (saved) => client.setQueryData(preferencesQuery(user).queryKey, saved),
    onError: (error) => setErrors(preferencesErrors(error)),
  });
  const change = (next: PreferencesDraft) => {
    setDraft(next);
    setEdited(true);
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    const request = requestOf(draft);
    save.reset();
    setEdited(false);
    setErrors("errors" in request ? request.errors : {});
    if ("body" in request) save.mutate(request.body);
  };
  const message = (code: string | undefined) => (code === undefined ? undefined : t(fieldErrorKey(i18n, code)));
  const general = save.isError && Object.keys(errors).length === 0;

  return (
    <form
      noValidate
      onSubmit={submit}
      className="bg-card shadow-card max-w-xl space-y-5 rounded-xl border p-5"
      data-testid="hours-form"
    >
      <div>
        <h2 className="font-display text-xl font-bold tracking-tight">{t("settings.workingHours.title")}</h2>
        <p className="text-muted-foreground text-sm">{t("settings.workingHours.description")}</p>
      </div>
      <FieldShell testId="time-zone" label={t("settings.workingHours.timeZone")} error={message(errors.time_zone)}>
        {(field) => (
          <Input
            {...field}
            list={zonesId}
            autoComplete="off"
            value={draft.timeZone}
            data-testid="hours-time-zone"
            onChange={(event) => change({ ...draft, timeZone: event.target.value })}
          />
        )}
      </FieldShell>
      <datalist id={zonesId}>
        {Intl.supportedValuesOf("timeZone").map((zone) => (
          <option key={zone} value={zone} />
        ))}
      </datalist>
      <div className="space-y-3">
        <p className="text-muted-foreground text-sm">{t("settings.workingHours.timeHint")}</p>
        {errors.weekly_hours !== undefined ? (
          <p role="alert" className="text-destructive text-sm" data-testid="field-weekly-hours-error">
            {message(errors.weekly_hours)}
          </p>
        ) : null}
        {DAYS.map((day) => (
          <DayRows key={day} day={day} draft={draft} change={change} error={message(errors[day])} />
        ))}
      </div>
      <FieldShell
        testId="buffer"
        label={t("settings.workingHours.buffer")}
        hint={t("settings.workingHours.bufferHint")}
        error={message(errors.buffer_minutes)}
      >
        {(field) => (
          <Input
            {...field}
            type="number"
            min={0}
            max={120}
            step={5}
            className="font-mono tabular-nums"
            value={draft.buffer}
            data-testid="hours-buffer"
            onChange={(event) => change({ ...draft, buffer: event.target.value })}
          />
        )}
      </FieldShell>
      <FieldShell testId="daily-cap" label={t("settings.workingHours.dailyCap")} error={message(errors.daily_cap)}>
        {(field) => (
          <Input
            {...field}
            type="number"
            min={1}
            max={20}
            className="font-mono tabular-nums"
            value={draft.dailyCap}
            data-testid="hours-daily-cap"
            onChange={(event) => change({ ...draft, dailyCap: event.target.value })}
          />
        )}
      </FieldShell>
      {general ? (
        <p role="alert" className="text-destructive text-sm" data-testid="hours-save-error">
          {t(
            isWriteOutcomeUnknown(save.error) ? "settings.workingHours.unconfirmed" : "settings.workingHours.saveError",
          )}
        </p>
      ) : null}
      <div className="flex flex-wrap items-center gap-3">
        <Button type="submit" disabled={save.isPending} data-testid="hours-save">
          {t("settings.workingHours.save")}
        </Button>
        <p role="status" className="text-muted-foreground text-sm" data-testid="hours-saved">
          {save.isSuccess && !edited ? t("settings.workingHours.saved") : null}
        </p>
      </div>
    </form>
  );
}

function DayRows({
  day,
  draft,
  change,
  error,
}: {
  day: Day;
  draft: PreferencesDraft;
  change: (next: PreferencesDraft) => void;
  error: string | undefined;
}) {
  const { t } = useTranslation();
  const errorId = useId();
  const rows = draft.hours[day];
  const name = t(`settings.workingHours.days.${day}`);
  const set = (next: PreferencesDraft["hours"][Day]) => change({ ...draft, hours: { ...draft.hours, [day]: next } });
  const invalid = error === undefined ? {} : { "aria-invalid": true as const, "aria-describedby": errorId };

  return (
    <fieldset className="space-y-2 border-t pt-3" data-testid={`hours-day-${day}`}>
      <legend className="sr-only">{name}</legend>
      <div className="flex flex-wrap items-center gap-2">
        <span aria-hidden="true" className="mr-auto text-sm font-medium">
          {name}
        </span>
        {WEEKDAYS.includes(day) && rows.length > 0 ? (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            data-testid={`hours-copy-${day}`}
            onClick={() => change(copyToWeekdays(draft, day))}
          >
            {t("settings.workingHours.copy")}
          </Button>
        ) : null}
        {rows.length < MAX_INTERVALS ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            data-testid={`hours-add-${day}`}
            onClick={() => set([...rows, draftInterval(rows.length === 0 ? NEW_INTERVAL : { start: "", end: "" })])}
          >
            <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("settings.workingHours.add")}
          </Button>
        ) : null}
      </div>
      {rows.length === 0 ? <p className="text-muted-foreground text-sm">{t("settings.workingHours.off")}</p> : null}
      {rows.map((row, index) => (
        <div key={row.key} className="flex items-center gap-2">
          {(["start", "end"] as const).map((side) => (
            <Input
              key={side}
              {...invalid}
              aria-label={t(`settings.workingHours.${side}`, { day: name, number: index + 1 })}
              inputMode="numeric"
              className="min-w-0 flex-1 font-mono tabular-nums"
              value={row[side]}
              data-testid={`hours-${side}-${day}-${index}`}
              onChange={(event) =>
                set(rows.map((other) => (other.key === row.key ? { ...other, [side]: event.target.value } : other)))
              }
            />
          ))}
          <Button
            type="button"
            variant="ghost"
            size="icon"
            aria-label={t("settings.workingHours.remove", { day: name, number: index + 1 })}
            data-testid={`hours-remove-${day}-${index}`}
            onClick={() => set(rows.filter((other) => other.key !== row.key))}
          >
            <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
          </Button>
        </div>
      ))}
      {error !== undefined ? (
        <p
          id={errorId}
          role="alert"
          className="text-destructive text-xs font-medium"
          data-testid={`field-${day}-error`}
        >
          {error}
        </p>
      ) : null}
    </fieldset>
  );
}
