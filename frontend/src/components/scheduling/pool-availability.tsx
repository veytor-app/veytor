import { type RefObject, useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { CalendarSearch, ChevronLeft, ChevronRight } from "lucide-react";
import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { FieldShell } from "@/components/forms/field-shell";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { EmptyState } from "@/components/shell/empty-state";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { poolAvailabilityQuery, previewWindow, slotsByDay } from "@/lib/scheduling/availability";
import type { InterviewerPool } from "@/lib/scheduling/pools";

const DURATIONS = [15, 30, 45, 60, 90, 120, 180, 240];

/** When the members of a pool are free, a week at a time, in the viewer's time zone. */
export function PoolAvailabilitySheet({
  unit,
  pool,
  returnFocus,
  onClose,
}: {
  unit: string;
  pool: InterviewerPool;
  returnFocus: RefObject<HTMLElement | null>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Sheet open onOpenChange={(open) => (open ? undefined : onClose())}>
      <SheetContent
        data-testid="availability-sheet"
        className="w-full gap-0 overflow-y-auto sm:max-w-xl"
        closeLabel={t("settings.interviewerPools.preview.close")}
        closeTestId="availability-close"
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          returnFocus.current?.focus();
        }}
      >
        <SheetHeader>
          <SheetTitle className="pr-10 break-words">
            <bdi {...USER_CONTENT}>{pool.name}</bdi>
          </SheetTitle>
          <SheetDescription>
            {t("settings.interviewerPools.preview.description", {
              zone: Intl.DateTimeFormat().resolvedOptions().timeZone,
            })}
          </SheetDescription>
        </SheetHeader>
        <Preview unit={unit} pool={pool.id} />
      </SheetContent>
    </Sheet>
  );
}

function Preview({ unit, pool }: { unit: string; pool: string }) {
  const { t, i18n } = useTranslation();
  const [today] = useState(() => new Date());
  const [week, setWeek] = useState(0);
  const [duration, setDuration] = useState(60);
  const { from, to, lastDay } = previewWindow(today, week);
  const preview = useQuery(poolAvailabilityQuery(unit, pool, from, to, duration));
  const range = new Intl.DateTimeFormat(i18n.language, { day: "numeric", month: "short" });
  const dayName = new Intl.DateTimeFormat(i18n.language, { weekday: "long", day: "numeric", month: "long" });
  const time = new Intl.DateTimeFormat(i18n.language, { hour: "2-digit", minute: "2-digit" });
  const names = new Map(preview.data?.members.map(({ user }) => [user.id, user.display_name]));

  return (
    <div className="space-y-4 px-6 pb-6">
      <FieldShell testId="availability-duration" label={t("settings.interviewerPools.preview.duration")}>
        {(control) => (
          <Select value={String(duration)} onValueChange={(value) => setDuration(Number(value))}>
            <SelectTrigger {...control} className="w-full" data-testid="availability-duration">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {DURATIONS.map((minutes) => (
                <SelectItem key={minutes} value={String(minutes)}>
                  {t("interviews.scheduling.minutes", { count: minutes })}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      </FieldShell>
      <div className="flex items-center justify-between gap-2">
        <Button
          variant="outline"
          size="sm"
          aria-label={t("settings.interviewerPools.preview.previousWeek")}
          disabled={week === 0}
          data-testid="availability-previous"
          onClick={() => setWeek(week - 1)}
        >
          <ChevronLeft size={16} strokeWidth={1.75} aria-hidden="true" />
        </Button>
        <p
          {...USER_CONTENT}
          aria-live="polite"
          className="text-sm font-medium tabular-nums"
          data-testid="availability-week"
        >
          {range.formatRange(from, lastDay)}
        </p>
        <Button
          variant="outline"
          size="sm"
          aria-label={t("settings.interviewerPools.preview.nextWeek")}
          data-testid="availability-next"
          onClick={() => setWeek(week + 1)}
        >
          <ChevronRight size={16} strokeWidth={1.75} aria-hidden="true" />
        </Button>
      </div>
      {preview.isError ? (
        <QueryError
          error={preview.error}
          testId="availability-error"
          message={t("settings.interviewerPools.preview.loadError")}
          retryLabel={t("settings.interviewerPools.retry")}
          onRetry={() => void preview.refetch()}
        />
      ) : preview.data ? (
        <>
          <ul className="divide-y border-y">
            {preview.data.members.map(({ user, eligibility, slot_count }) => (
              <li
                key={user.id}
                className="flex flex-wrap items-center justify-between gap-2 py-2"
                data-testid="availability-member"
                data-user={user.id}
                data-eligibility={eligibility}
              >
                <div className="flex min-w-0 items-center gap-2">
                  <PersonAvatar id={user.id} name={user.display_name} size="sm" />
                  <bdi {...USER_CONTENT} className="min-w-0 text-sm break-words">
                    {user.display_name}
                  </bdi>
                </div>
                {eligibility === "eligible" ? (
                  <span className="text-muted-foreground text-sm tabular-nums">
                    {t("settings.interviewerPools.preview.slots", { count: slot_count })}
                  </span>
                ) : (
                  <Badge variant="secondary">{t(`settings.interviewerPools.eligibility.${eligibility}`)}</Badge>
                )}
              </li>
            ))}
          </ul>
          {preview.data.slots.length === 0 ? (
            <div data-testid="availability-empty">
              <EmptyState
                icon={CalendarSearch}
                title={t("settings.interviewerPools.preview.emptyTitle")}
                description={t("settings.interviewerPools.preview.emptyDescription")}
              />
            </div>
          ) : (
            slotsByDay(preview.data.slots).map(({ day, slots }) => (
              <section key={day.getTime()} data-testid="availability-day">
                <h3 {...USER_CONTENT} className="font-display mb-2 font-semibold first-letter:uppercase">
                  {dayName.format(day)}
                </h3>
                <ul className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  {slots.map((slot) => (
                    <li
                      key={slot.starts_at}
                      className="bg-card min-w-0 space-y-1 rounded-md border p-2"
                      data-testid="availability-slot"
                      data-start={slot.starts_at}
                    >
                      <time {...USER_CONTENT} dateTime={slot.starts_at} className="text-sm font-medium tabular-nums">
                        {time.format(new Date(slot.starts_at))}
                      </time>
                      <ul className="space-y-1">
                        {slot.user_ids.map((id) => (
                          <li key={id} className="flex min-w-0 items-center gap-2" data-testid="availability-free">
                            <PersonAvatar id={id} name={names.get(id)} size="sm" />
                            <bdi {...USER_CONTENT} className="min-w-0 text-sm break-words">
                              {names.get(id)}
                            </bdi>
                          </li>
                        ))}
                      </ul>
                    </li>
                  ))}
                </ul>
              </section>
            ))
          )}
        </>
      ) : (
        <QueryLoading testId="availability-loading" label={t("settings.interviewerPools.preview.loading")} />
      )}
    </div>
  );
}
