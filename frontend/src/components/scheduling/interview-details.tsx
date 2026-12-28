import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { Badge } from "@/components/ui/badge";
import { type ScheduledInterview, webUrl } from "@/lib/scheduling/api";

/** The time, in the viewer's zone, that leads every interview row. */
export function InterviewTime({ interview }: { interview: ScheduledInterview }) {
  const formatDate = useFormatDateTime();
  return (
    <time dateTime={interview.starts_at} className="text-sm font-semibold tabular-nums" data-testid="interview-time">
      {formatDate(interview.starts_at)}
    </time>
  );
}

export function VideoLink({ interview }: { interview: ScheduledInterview }) {
  const { t } = useTranslation();
  const url = webUrl(interview.video_url);
  return url && interview.status === "confirmed" ? (
    <a
      href={url}
      target="_blank"
      rel="noreferrer"
      className="text-primary text-sm underline underline-offset-4"
      data-testid="interview-video"
    >
      {t("interviews.scheduling.interview.video")}
    </a>
  ) : null;
}

export function InterviewStatus({ interview }: { interview: ScheduledInterview }) {
  const { t } = useTranslation();
  return (
    <Badge variant="outline" data-testid="interview-status">
      {t(`interviews.scheduling.interview.status.${interview.status}`)}
    </Badge>
  );
}

export function CalendarSyncState({ interview }: { interview: ScheduledInterview }) {
  const { t } = useTranslation();
  const { calendar_sync: sync, calendar_sync_reason: reason } = interview;
  // A conflict and an unverified delete arrive as `synced` (spec §5.6): the reason replaces "up to date".
  return (
    <p
      className={sync === "failed" || reason ? "text-destructive text-xs" : "text-muted-foreground text-xs"}
      data-testid="interview-sync"
      data-sync={sync}
    >
      {sync === "synced" && reason ? null : t(`interviews.scheduling.interview.sync.${sync}`)}
      {reason ? ` ${t(`interviews.scheduling.interview.syncReason.${reason}`)}` : null}
    </p>
  );
}

export function Reminders({ interview }: { interview: ScheduledInterview }) {
  const { t } = useTranslation();
  if (interview.reminders.length === 0) return null;
  return (
    <ul className="text-muted-foreground space-y-0.5 text-xs" data-testid="interview-reminders">
      {interview.reminders.map((reminder) => (
        <li key={`${reminder.recipient}-${reminder.offset_kind}`} data-testid="interview-reminder">
          {t("interviews.scheduling.reminders.line", {
            offset: t(`interviews.scheduling.reminders.offset.${reminder.offset_kind}`),
            recipient: t(`interviews.scheduling.reminders.recipient.${reminder.recipient}`),
            channel: t(`interviews.scheduling.reminders.channel.${reminder.channel}`),
            status: t(`interviews.scheduling.reminders.status.${reminder.status}`),
          })}
          {reminder.outcome_code ? ` ${t(`interviews.scheduling.reminders.outcome.${reminder.outcome_code}`)}` : null}
        </li>
      ))}
    </ul>
  );
}

export function Interviewer({ person }: { person: ScheduledInterview["interviewer"] }) {
  return (
    <span className="flex min-w-0 items-center gap-2">
      <PersonAvatar id={person.id} name={person.display_name} size="sm" />
      <bdi {...USER_CONTENT} className="min-w-0 break-words">
        {person.display_name}
      </bdi>
    </span>
  );
}
