import { useRef, useState } from "react";

import { useMutation } from "@tanstack/react-query";

import { CalendarPlus } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { isProblem, isRefusedLink, type SchedulingBooking, type SchedulingState } from "@/lib/booking-page";
import { saveFile } from "@/lib/download";

import type { BookingActions } from "./booking-document";
import { formatMoment } from "./formats";

type Change = "reschedule" | "cancel";

/** The booked interview: its time and link, the calendar file, and the two ways to change it. */
export function BookedView({
  state,
  booking,
  api,
  reload,
  show,
  notify,
}: BookingActions & { state: SchedulingState; booking: SchedulingBooking }) {
  const { t, i18n } = useTranslation();
  const [problem, setProblem] = useState<"file" | "rateLimited" | null>(null);
  const sending = useRef(false);
  const videoUrl = booking.video_url && /^https?:\/\//i.test(booking.video_url) ? booking.video_url : null;

  const change = useMutation({
    mutationFn: (kind: Change) => api[kind](booking.id),
    networkMode: "always",
    onSettled: () => {
      sending.current = false;
    },
    onSuccess: (next, kind) => {
      notify(kind === "reschedule" ? "rescheduling" : null);
      show({ kind: "state", state: next });
    },
    onError: async (error, kind) => {
      if (isRefusedLink(error)) {
        // A cancel that was stored ends the link, so its retry is refused: that is not an error.
        show({ kind: "invalid", cancelSent: kind === "cancel" });
      } else if (isProblem(error, "booking-changed")) {
        notify("bookingChanged");
        const current = error && "scheduling" in error ? (error.scheduling as SchedulingState | undefined) : undefined;
        if (current) show({ kind: "state", state: current });
        else await reload();
      } else if (isProblem(error, "scheduling-change-closed")) notify("changeClosed");
      else if (error && "status" in error && error.status === 429) setProblem("rateLimited");
      else {
        notify("unconfirmed");
        const view = await reload();
        if (view?.kind === "invalid" && kind === "cancel") show({ kind: "invalid", cancelSent: true });
      }
    },
  });

  const file = useMutation({
    mutationFn: () => api.calendarFile(),
    networkMode: "always",
    onSuccess: (blob) => saveFile(blob, "interview.ics"),
    onError: async (error) => {
      if (isRefusedLink(error)) show({ kind: "invalid" });
      else {
        setProblem("file");
        // `404`: the booking is gone, and the state says what there is now.
        if (error && "status" in error && error.status === 404) await reload();
      }
    },
  });

  function send(kind: Change) {
    if (sending.current) return;
    sending.current = true;
    setProblem(null);
    notify(null);
    change.mutate(kind);
  }

  return (
    <section data-testid="booking-booked" className="bg-card shadow-card space-y-4 rounded-xl border p-5">
      <h2 className="font-display text-xl font-bold tracking-tight">{t("bookingPage.booked.title")}</h2>
      <dl className="divide-y text-sm">
        <Row label={t("bookingPage.booked.when")}>
          <span {...USER_CONTENT}>
            <span data-testid="booking-when" className="tabular-nums">
              {formatMoment(booking.starts_at, booking.time_zone, i18n.language)}
            </span>
            <span className="text-muted-foreground"> ({booking.time_zone})</span>
          </span>
        </Row>
        <Row label={t("bookingPage.booked.interviewer")}>
          <span {...USER_CONTENT} data-testid="booking-interviewer">
            {booking.interviewer_display_name}
          </span>
        </Row>
        <Row label={t("bookingPage.booked.video")}>
          {videoUrl ? (
            <a
              {...USER_CONTENT}
              href={videoUrl}
              target="_blank"
              rel="noreferrer"
              data-testid="booking-video-link"
              className="break-all underline underline-offset-4"
            >
              {videoUrl}
            </a>
          ) : (
            <span data-testid="booking-video-pending" className="text-muted-foreground">
              {t("bookingPage.booked.videoPending")}
            </span>
          )}
        </Row>
      </dl>

      <Button
        type="button"
        data-testid="booking-add-to-calendar"
        disabled={file.isPending}
        onClick={() => {
          setProblem(null);
          file.mutate();
        }}
      >
        <CalendarPlus size={16} strokeWidth={1.75} aria-hidden="true" />
        {t("bookingPage.booked.addToCalendar")}
      </Button>

      <div role="alert">
        {problem && (
          <p data-testid={`booking-error-${problem}`} className="text-destructive text-sm">
            {t(`bookingPage.errors.${problem}`)}
          </p>
        )}
      </div>

      <div className="space-y-2 border-t pt-4">
        <p data-testid="booking-reschedules-left" className="text-muted-foreground text-sm">
          {t("bookingPage.booked.reschedulesLeft", { count: state.reschedules_left })}
        </p>
        <div className="flex flex-wrap gap-2">
          <ConfirmChange
            kind="reschedule"
            disabled={change.isPending || state.reschedules_left === 0}
            onConfirm={() => send("reschedule")}
          />
          <ConfirmChange kind="cancel" disabled={change.isPending} onConfirm={() => send("cancel")} />
        </div>
      </div>
    </section>
  );
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="grid gap-1 py-2 sm:grid-cols-[10rem_1fr]">
      <dt className="text-muted-foreground">{label}</dt>
      <dd>{children}</dd>
    </div>
  );
}

function ConfirmChange({ kind, disabled, onConfirm }: { kind: Change; disabled: boolean; onConfirm: () => void }) {
  const { t } = useTranslation();
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button type="button" variant="outline" disabled={disabled} data-testid={`booking-${kind}`}>
          {t(`bookingPage.${kind}.action`)}
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t(`bookingPage.${kind}.title`)}</AlertDialogTitle>
          <AlertDialogDescription>{t(`bookingPage.${kind}.body`)}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel data-testid={`booking-${kind}-back`}>{t("bookingPage.keep")}</AlertDialogCancel>
          <AlertDialogAction data-testid={`booking-${kind}-confirm`} onClick={onConfirm}>
            {t(`bookingPage.${kind}.confirm`)}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
