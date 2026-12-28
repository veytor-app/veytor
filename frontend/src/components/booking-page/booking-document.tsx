import { useEffect, useRef, useState } from "react";

import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { type BookingPageApi, type BookingPageView, browserTimeZone, type SchedulingState } from "@/lib/booking-page";

import { BookedView } from "./booked-view";
import { SlotBooking } from "./slot-booking";

/** What the page says above its content after something happened. */
export type BookingNotice =
  | "slotTaken"
  | "bookingFailed"
  | "destinationChanged"
  | "alreadyBooked"
  | "bookingChanged"
  | "rescheduling"
  | "changeClosed"
  | "unconfirmed";

const ERRORS: BookingNotice[] = ["slotTaken", "bookingFailed", "changeClosed", "unconfirmed"];

export type BookingActions = {
  api: BookingPageApi;
  reload: () => Promise<BookingPageView | null>;
  show: (view: BookingPageView) => void;
  notify: (notice: BookingNotice | null) => void;
};

export function BookingDocument({
  state,
  api,
  reload,
  show,
}: { state: SchedulingState } & Omit<BookingActions, "notify">) {
  const { t } = useTranslation();
  const [notice, setNotice] = useState<BookingNotice | null>(null);
  const [timeZone, setTimeZone] = useState(browserTimeZone);
  const heading = useRef<HTMLHeadingElement>(null);
  const [openedStatus] = useState(state.status);
  const previous = useRef(openedStatus);
  // A booking, reschedule or cancel done here replaces the page's content: the focus follows it.
  useEffect(() => {
    if (previous.current !== state.status) heading.current?.focus();
    previous.current = state.status;
  }, [state.status]);
  const actions = { api, reload, show, notify: setNotice };
  const title = state.interview.title ?? t("bookingPage.interview");

  return (
    <article data-testid="booking-page" data-status={state.status} className="w-full max-w-2xl space-y-6">
      <header className="space-y-1">
        <p {...USER_CONTENT} data-testid="booking-organization" className="text-muted-foreground text-sm">
          {state.organization_name}
        </p>
        <h1 ref={heading} tabIndex={-1} className="font-display text-2xl font-semibold tracking-tight outline-hidden">
          <span {...USER_CONTENT} data-testid="booking-title">
            {title}
          </span>
        </h1>
        <p className="text-muted-foreground flex flex-wrap gap-x-4 text-sm">
          <span {...USER_CONTENT} data-testid="booking-job">
            {state.job_title}
          </span>
          <span data-testid="booking-duration">
            {t("bookingPage.duration", { count: state.interview.duration_minutes })}
          </span>
        </p>
      </header>

      <div role="status">
        {notice && !ERRORS.includes(notice) && (
          <AuthNotice testId={`booking-notice-${notice}`}>{t(`bookingPage.notices.${notice}`)}</AuthNotice>
        )}
      </div>
      <div role="alert">
        {notice && ERRORS.includes(notice) && (
          <AuthNotice testId={`booking-notice-${notice}`} tone="error">
            {t(`bookingPage.notices.${notice}`)}
          </AuthNotice>
        )}
      </div>

      {state.status === "open" && (
        <SlotBooking state={state} timeZone={timeZone} onTimeZone={setTimeZone} {...actions} />
      )}
      {state.status === "booked" && state.booking && <BookedView state={state} booking={state.booking} {...actions} />}
      {state.status === "cancelled" && (
        <section data-testid="booking-cancelled" className="bg-card shadow-card space-y-1 rounded-xl border p-5">
          <h2 className="font-display text-xl font-bold tracking-tight">{t("bookingPage.cancelled.title")}</h2>
          <p className="text-muted-foreground text-sm">{t("bookingPage.cancelled.body")}</p>
        </section>
      )}

      <footer>
        <a
          href={state.notice.privacy_portal_url}
          rel="noreferrer"
          data-testid="booking-privacy-link"
          className="text-sm underline underline-offset-4"
        >
          {t("bookingPage.privacy")}
        </a>
      </footer>
    </article>
  );
}
