import { useEffect, useState } from "react";

import { useTranslation } from "react-i18next";

import type { Attempt } from "./types";

/** Seconds left by the server's clock, plus the time elapsed here since its snapshot arrived. */
function secondsLeft(attempt: Attempt, receivedAt: number) {
  const atReceipt = Date.parse(attempt.deadline_at) - Date.parse(attempt.server_now);
  return Math.max(0, Math.ceil((atReceipt - (performance.now() - receivedAt)) / 1000));
}

export function Countdown({ attempt, receivedAt }: { attempt: Attempt; receivedAt: number }) {
  const { t } = useTranslation();
  const [ticks, tick] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => tick((count) => count + 1), 250);
    return () => window.clearInterval(timer);
  }, []);
  const left = secondsLeft(attempt, receivedAt);
  const clock = [Math.floor(left / 60), left % 60].map((part) => String(part).padStart(2, "0")).join(":");
  return (
    <div className="flex flex-col items-end">
      <span className="text-muted-foreground text-sm">{t("roomAttempt.timeLeft")}</span>
      <span role="timer" className="font-display text-4xl tabular-nums" data-testid="room-clock">
        {clock}
      </span>
      {/* Mounted empty: a screen reader announces a change, not a region that arrives with its text. */}
      <p role="status" className="text-sm" data-testid="room-time-over">
        {left === 0 && ticks > 0 ? t("roomAttempt.timeOver") : null}
      </p>
    </div>
  );
}
