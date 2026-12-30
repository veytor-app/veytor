import { useEffect, useMemo } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { PersonAvatar } from "@/components/brand/person-avatar";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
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
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { backgroundHeaders, liveReads, pollActive, refreshActive } from "@/lib/background-reads";

import { type Enrollment, messageText, type Schema } from "./enrollment";
import type { OutreachAccess } from "./enrollment-dialog";

type Props = {
  access: OutreachAccess;
  enrollmentId: string;
  read: (id: string, options: { signal: AbortSignal; headers?: Record<string, string> }) => Promise<Enrollment>;
  cancel: (id: string) => Promise<Enrollment>;
};

export function EnrollmentTimeline(props: Props) {
  if (!props.access.read) return null;
  const scope = JSON.stringify([props.access.identity, props.enrollmentId, props.access.manage]);
  return <Timeline key={scope} {...props} scope={scope} />;
}

function Timeline({ scope, access, enrollmentId, read, cancel }: Props & { scope: string }) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const queryKey = useMemo(() => ["outreach-timeline", scope], [scope]);
  const result = useQuery({
    queryKey,
    ...liveReads,
    retry: false,
    gcTime: 0,
    queryFn: async (context) => {
      const value = await read(enrollmentId, { signal: context.signal, ...backgroundHeaders(context) });
      if (value.id !== enrollmentId) throw new Error("Unexpected enrollment");
      return value;
    },
  });
  const active = result.data?.status === "active" && !result.isError;
  useEffect(() => (active ? pollActive(client, queryKey, 15_000) : undefined), [active, client, queryKey]);
  const write = useMutation({
    mutationFn: () => cancel(enrollmentId),
    retry: false,
    onMutate: () => client.cancelQueries({ queryKey, exact: true }),
    onSuccess: async (value) => {
      await client.cancelQueries({ queryKey, exact: true });
      if (value.id === enrollmentId && client.getQueryState(queryKey)) client.setQueryData(queryKey, value);
    },
    onError: async () => {
      await client.cancelQueries({ queryKey, exact: true });
      const query = client.getQueryCache().find<Enrollment>({ queryKey, exact: true, type: "active" });
      if (query?.state.data?.status === "active") {
        await refreshActive(client, queryKey).catch(() => undefined);
      }
    },
  });
  if (result.isPending) return <QueryLoading testId="timeline-loading" label={t("enrollment.loading")} />;
  if (result.isError)
    return (
      <QueryError
        error={result.error}
        testId="timeline-error"
        message={t("enrollment.timelineError")}
        retryLabel={t("enrollment.retry")}
        onRetry={() => void result.refetch()}
      />
    );
  const item = result.data;
  const format = new Intl.DateTimeFormat(i18n.language, {
    dateStyle: "medium",
    timeStyle: "short",
    timeZone: item.recipient_timezone,
  });
  return (
    <section data-testid="enrollment-timeline" className="grid min-w-0 gap-4 break-words">
      <header className="grid gap-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="font-display font-bold">{item.sequence.name}</h2>
          <Badge variant="secondary">{t(`enrollment.status.${item.status}`)}</Badge>
        </div>
        <div className="flex items-center gap-2">
          <PersonAvatar id={item.sender.user_id} name={item.sender.display_name} size="sm" />
          <span>{item.sender.display_name}</span>
        </div>
        <p className="text-muted-foreground tabular-nums">
          {format.format(new Date(item.enrolled_at))} · {item.recipient_timezone}
        </p>
        {item.end_reason && <p data-testid="timeline-end-reason">{t(`enrollment.reason.${item.end_reason}`)}</p>}
        {item.reply_channel && (
          <p role="status" className="bg-accent text-accent-foreground rounded-md p-3" data-testid="timeline-stop">
            {t("enrollment.stopped", { channel: t(`enrollment.channel.${item.reply_channel}`) })}
            {item.replied_at && (
              <time className="block tabular-nums" dateTime={item.replied_at}>
                {format.format(new Date(item.replied_at))}
              </time>
            )}
          </p>
        )}
      </header>
      {active && access.manage && (
        <AlertDialog>
          <AlertDialogTrigger asChild>
            <Button variant="outline" data-testid="timeline-cancel" disabled={write.isPending}>
              {t("enrollment.cancel")}
            </Button>
          </AlertDialogTrigger>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>{t("enrollment.confirm")}</AlertDialogTitle>
              <AlertDialogDescription>
                {t("enrollment.confirmDetail", { name: item.sequence.name })}
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel data-testid="timeline-keep">{t("enrollment.keep")}</AlertDialogCancel>
              <AlertDialogAction variant="destructive" data-testid="timeline-confirm" onClick={() => write.mutate()}>
                {t("enrollment.cancel")}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      )}
      {write.isError && active && <p role="alert">{t("enrollment.cancelError")}</p>}
      <ol className="grid gap-3">
        {item.timeline.map((entry) => (
          <Message key={entry.id} entry={entry} format={format} />
        ))}
      </ol>
    </section>
  );
}

function Message({ entry, format }: { entry: Schema["OutreachTimelineEntry"]; format: Intl.DateTimeFormat }) {
  const { t } = useTranslation();
  const labels = { link: t("enrollment.link"), optOut: t("enrollment.optOut"), notice: t("enrollment.notice") };
  const dates = [
    ["earliest", entry.earliest_at],
    ["planned", entry.send_at],
    ["sent", entry.sent_at],
    ["received", entry.received_at],
  ] as const;
  return (
    <li
      data-testid={`timeline-entry-${entry.id}`}
      className="bg-card shadow-card grid min-w-0 gap-2 rounded-xl border p-4"
    >
      <div className="flex flex-wrap items-center gap-2">
        <strong>
          {entry.step_index === null ? t("enrollment.reply") : t("enrollment.step", { number: entry.step_index + 1 })} ·{" "}
          {t(`enrollment.channel.${entry.channel}`)}
        </strong>
        <Badge variant="outline">{t(`enrollment.status.${entry.status}`)}</Badge>
      </div>
      <dl className="text-muted-foreground grid gap-1 tabular-nums">
        {dates.map(
          ([key, value]) =>
            value && (
              <div className="flex flex-wrap justify-between gap-2" key={key}>
                <dt>{t(`enrollment.time.${key}`)}</dt>
                <dd>
                  <time dateTime={value}>{format.format(new Date(value))}</time>
                </dd>
              </div>
            ),
        )}
      </dl>
      {entry.outcome_code && <p data-testid="timeline-reason">{t(`enrollment.reason.${entry.outcome_code}`)}</p>}
      {entry.sender_differs && (
        <p data-testid="timeline-sender-differs" className="text-warning">
          {t("enrollment.senderDiffers")}
        </p>
      )}
      {entry.subject && <strong>{messageText(entry.subject, labels)}</strong>}
      {entry.body && (
        <p className="whitespace-pre-wrap" data-testid="timeline-body">
          {messageText(entry.body, labels)}
        </p>
      )}
      {!!entry.facts_used?.length && (
        <dl className="text-muted-foreground border-t pt-2" data-testid="timeline-facts">
          <dt className="font-semibold">{t("enrollment.facts")}</dt>
          {entry.facts_used.map(({ placeholder, fact }, index) => (
            <dd key={JSON.stringify([placeholder, index])}>
              {placeholder} · {messageText(fact, labels)}
            </dd>
          ))}
        </dl>
      )}
    </li>
  );
}
