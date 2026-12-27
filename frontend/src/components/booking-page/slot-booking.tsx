import { type FormEvent, useId, useRef, useState } from "react";

import { useInfiniteQuery, useMutation } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import {
  type BookSlot,
  isLostAnswer,
  isProblem,
  isRefusedLink,
  type ReminderOption,
  type SchedulingState,
  slotsByDay,
  timeZones,
  windowEnd,
} from "@/lib/booking-page";

import type { BookingActions } from "./booking-document";
import { formatDay, formatMoment, formatTime } from "./formats";

const SELECT_CLASS =
  "border-input bg-card shadow-control focus-visible:ring-ring/50 h-11 w-full rounded-md border px-3 text-sm outline-hidden focus-visible:ring-[3px]";

type Problem = "unavailable" | "rateLimited" | "failed";

/** The time zone, the days and their free slots, and the form that books the chosen one. */
export function SlotBooking({
  state,
  timeZone,
  onTimeZone,
  api,
  reload,
  show,
  notify,
}: BookingActions & {
  state: SchedulingState;
  timeZone: string;
  onTimeZone: (timeZone: string) => void;
}) {
  const { t, i18n } = useTranslation();
  const zoneId = useId();
  // The first window starts when the slots are first shown; the server cuts it to the notice.
  const [from] = useState(() => new Date().toISOString());
  const [day, setDay] = useState<string>();
  const [start, setStart] = useState<string>();
  const slots = useInfiniteQuery({
    // The zone is not in the key: a change of zone shows the same instants again.
    queryKey: ["booking-slots", from],
    queryFn: async ({ pageParam, signal }) => {
      const to = windowEnd(pageParam, state.horizon_end);
      try {
        const page = await api.slots(pageParam, to, signal);
        return { to, slots: page.slots };
      } catch (error) {
        if (isRefusedLink(error)) show({ kind: "invalid" });
        else if (isProblem(error, "link-already-booked")) {
          notify("alreadyBooked");
          await reload();
        }
        throw error;
      }
    },
    initialPageParam: from,
    getNextPageParam: (last) => (Date.parse(last.to) < Date.parse(state.horizon_end) ? last.to : undefined),
    staleTime: Number.POSITIVE_INFINITY,
    gcTime: 0,
    retry: false,
    networkMode: "always",
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });

  const starts = slots.data?.pages.flatMap((page) => page.slots.map((slot) => slot.starts_at)) ?? [];
  const days = slotsByDay(starts, timeZone);
  // The chosen slot keeps its day in view when the zone changes.
  const selected = start && starts.includes(start) ? start : undefined;
  const shownDay =
    days.find(([, list]) => selected && list.includes(selected)) ?? days.find(([key]) => key === day) ?? days[0];

  return (
    <div className="space-y-6">
      <div className="space-y-2">
        <Label htmlFor={zoneId}>{t("bookingPage.timeZone")}</Label>
        <select
          id={zoneId}
          data-testid="booking-time-zone"
          className={SELECT_CLASS}
          value={timeZone}
          onChange={(event) => onTimeZone(event.target.value)}
        >
          {timeZones(timeZone).map((zone) => (
            <option key={zone} value={zone}>
              {zone}
            </option>
          ))}
        </select>
      </div>

      {slots.isPending && <QueryLoading testId="booking-slots-loading" label={t("bookingPage.slots.loading")} />}
      {slots.isError && (
        <QueryError
          error={slots.error}
          testId="booking-slots-error"
          message={t("bookingPage.slots.failed")}
          retryLabel={t("bookingPage.retry")}
          // Only a later window that failed is asked for alone. A failed reload reads them all again.
          onRetry={() => void (slots.isFetchNextPageError ? slots.fetchNextPage() : slots.refetch())}
        />
      )}
      {slots.data && (
        <section aria-label={t("bookingPage.slots.title")} className="space-y-4">
          {days.length === 0 && (
            <p data-testid="booking-slots-empty" className="text-muted-foreground text-sm">
              {t(slots.hasNextPage ? "bookingPage.slots.noneYet" : "bookingPage.slots.none")}
            </p>
          )}
          {shownDay && (
            <>
              <ul aria-label={t("bookingPage.slots.days")} className="flex flex-wrap gap-2">
                {days.map(([key, list]) => (
                  <li key={key}>
                    <Button
                      type="button"
                      variant={key === shownDay[0] ? "default" : "outline"}
                      aria-pressed={key === shownDay[0]}
                      data-testid={`booking-day-${key}`}
                      className="tabular-nums"
                      onClick={() => {
                        setDay(key);
                        setStart(undefined);
                      }}
                    >
                      <span {...USER_CONTENT}>{formatDay(list[0] ?? "", timeZone, i18n.language)}</span>
                    </Button>
                  </li>
                ))}
              </ul>
              <ul aria-label={t("bookingPage.slots.times")} className="grid grid-cols-3 gap-2 sm:grid-cols-5">
                {shownDay[1].map((instant) => (
                  <li key={instant}>
                    <Button
                      type="button"
                      variant={instant === selected ? "default" : "outline"}
                      aria-pressed={instant === selected}
                      data-testid={`booking-slot-${instant}`}
                      className="w-full tabular-nums"
                      onClick={() => {
                        setStart(instant);
                        notify(null);
                      }}
                    >
                      <span {...USER_CONTENT}>{formatTime(instant, timeZone, i18n.language)}</span>
                    </Button>
                  </li>
                ))}
              </ul>
            </>
          )}
          {slots.hasNextPage && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              data-testid="booking-slots-more"
              disabled={slots.isFetchingNextPage}
              onClick={() => void slots.fetchNextPage()}
            >
              {t("bookingPage.slots.more")}
            </Button>
          )}
        </section>
      )}

      {selected && (
        <BookingForm
          channels={state.reminder_channels}
          start={selected}
          timeZone={timeZone}
          api={api}
          reload={reload}
          show={show}
          notify={notify}
          onTaken={() => {
            setStart(undefined);
            void slots.refetch();
          }}
        />
      )}
    </div>
  );
}

/** `email`, or `none` for a candidate without an email: the choice that needs no consent. */
function defaultChannel(channels: ReminderOption[]): ReminderOption | undefined {
  return channels.find((option) => option.channel === "email" || option.channel === "none") ?? channels[0];
}

function BookingForm({
  channels,
  start,
  timeZone,
  api,
  reload,
  show,
  notify,
  onTaken,
}: BookingActions & {
  channels: ReminderOption[];
  start: string;
  timeZone: string;
  onTaken: () => void;
}) {
  const { t, i18n } = useTranslation();
  const name = useId();
  const [chosen, setChosen] = useState<ReminderOption["channel"]>();
  const [problem, setProblem] = useState<Problem | null>(null);
  // `isPending` is reported a tick late, so a double click needs a guard of its own.
  const sending = useRef(false);
  const option = channels.find((entry) => entry.channel === chosen) ?? defaultChannel(channels);

  const mutation = useMutation({
    mutationFn: (body: BookSlot) => api.book(body),
    // Offline, fail at once: a paused booking would be sent by itself on reconnect.
    networkMode: "always",
    onSettled: () => {
      sending.current = false;
    },
    onSuccess: (state) => {
      notify(null);
      show({ kind: "state", state });
    },
    onError: async (error) => {
      if (isRefusedLink(error)) show({ kind: "invalid" });
      else if (isProblem(error, "slot-unavailable")) {
        notify("slotTaken");
        onTaken();
      } else if (isProblem(error, "link-already-booked")) {
        notify("alreadyBooked");
        await reload();
      } else if (isProblem(error, "reminder-destination-changed")) {
        notify("destinationChanged");
        setChosen(undefined);
        const state = error && "scheduling" in error ? (error.scheduling as SchedulingState | undefined) : undefined;
        if (state) show({ kind: "state", state });
        else await reload();
      } else if (isProblem(error, "calendar-unavailable")) setProblem("unavailable");
      else if (error && "status" in error && error.status === 429) setProblem("rateLimited");
      else if (isLostAnswer(error)) {
        // The booking may be stored: the state says whether it is.
        const view = await reload();
        if (view?.kind !== "state" || view.state.status === "open") setProblem("failed");
      } else {
        // A slot the server no longer takes, such as one inside the minimum notice by now. The
        // form closes with the slot, so the page says it.
        notify("bookingFailed");
        onTaken();
      }
    },
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    if (sending.current || !option) return;
    sending.current = true;
    setProblem(null);
    notify(null);
    mutation.mutate({
      starts_at: start,
      time_zone: timeZone,
      reminder_channel: option.channel,
      reminder_offer: option.reminder_offer,
    });
  }

  return (
    <form data-testid="booking-form" onSubmit={submit} className="bg-card shadow-card space-y-4 rounded-xl border p-5">
      <p className="text-sm">
        <span className="text-muted-foreground">{t("bookingPage.form.chosen")} </span>
        <span {...USER_CONTENT}>
          <span data-testid="booking-chosen" className="font-semibold tabular-nums">
            {formatMoment(start, timeZone, i18n.language)}
          </span>
          <span className="text-muted-foreground"> ({timeZone})</span>
        </span>
      </p>
      <fieldset className="space-y-2">
        <legend className="text-sm font-medium">{t("bookingPage.form.reminder")}</legend>
        {channels.map((entry) => (
          <label key={entry.channel} className="flex items-start gap-2 text-sm">
            <input
              type="radio"
              name={name}
              value={entry.channel}
              checked={entry.channel === option?.channel}
              onChange={() => setChosen(entry.channel)}
              data-testid={`booking-channel-${entry.channel}`}
              className="accent-primary mt-0.5"
            />
            <span className="space-y-1">
              <span className="block">{t(`bookingPage.channels.${entry.channel}`)}</span>
              {entry.consent_text && (
                <span
                  data-testid={`booking-consent-${entry.channel}`}
                  {...USER_CONTENT}
                  className="text-muted-foreground block whitespace-pre-line"
                >
                  {entry.consent_text}
                </span>
              )}
            </span>
          </label>
        ))}
      </fieldset>
      <div role="alert">
        {problem && (
          <p data-testid={`booking-error-${problem}`} className="text-destructive text-sm">
            {t(`bookingPage.errors.${problem}`)}
          </p>
        )}
      </div>
      <Button type="submit" data-testid="booking-confirm" disabled={mutation.isPending}>
        {t(problem === "unavailable" ? "bookingPage.retry" : "bookingPage.form.confirm")}
      </Button>
    </form>
  );
}
