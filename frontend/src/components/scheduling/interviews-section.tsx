import { useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { hasUnitPermission, useMe } from "@/lib/access";
import {
  cancelInterview,
  cancelSchedulingLink,
  invitationState,
  refreshScheduling,
  resendSchedulingLink,
  type ScheduledInterview,
  type SchedulingLink,
  schedulingErrorKey,
  schedulingLinksQuery,
  shareSchedulingLink,
} from "@/lib/scheduling/api";

import {
  CalendarSyncState,
  InterviewerName,
  InterviewStatus,
  InterviewTime,
  Reminders,
  VideoLink,
} from "./interview-details";
import { ScheduleDialog } from "./schedule-dialog";
import { ShareLinkDialog } from "./share-link";

/** The application drawer's Interviews section (spec S5 item 4). */
export function InterviewsSection({ unit, applicationId }: { unit: string; applicationId: string }) {
  const me = useMe();
  return hasUnitPermission(me, unit, "scheduling.read") ? (
    <Interviews
      key={applicationId}
      unit={unit}
      applicationId={applicationId}
      canManage={hasUnitPermission(me, unit, "scheduling.manage")}
    />
  ) : null;
}

type Confirm =
  | { kind: "share"; link: SchedulingLink }
  | { kind: "cancelLink"; link: SchedulingLink }
  | { kind: "cancelInterview"; interview: ScheduledInterview };

function Interviews({ unit, applicationId, canManage }: { unit: string; applicationId: string; canManage: boolean }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const links = useQuery(schedulingLinksQuery(unit, applicationId));
  const [scheduling, setScheduling] = useState(false);
  const [created, setCreated] = useState<SchedulingLink>();
  const [confirm, setConfirm] = useState<Confirm>();
  const [reopen, setReopen] = useState(true);
  const [untold, setUntold] = useState(false);
  // The booking link lives here and nowhere else: not in a query, a mutation, the URL or storage.
  const [url, setUrl] = useState<string>();
  const [sharing, setSharing] = useState(false);
  const [shareError, setShareError] = useState<unknown>();
  const scheduleButton = useRef<HTMLButtonElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const action = useMutation({
    mutationFn: async (
      request: { kind: "resend" | "cancelLink"; link: string } | { event: string; reopen: boolean },
    ) => {
      if ("event" in request) {
        const event = await cancelInterview(unit, request.event, request.reopen);
        setUntold(!event.candidate_notified);
      } else if (request.kind === "resend") await resendSchedulingLink(unit, request.link);
      else await cancelSchedulingLink(unit, request.link);
    },
    // Fail offline: a paused action would run on reconnect, after its confirmation was closed.
    networkMode: "always",
    onSettled: () => {
      setConfirm(undefined);
      return refreshScheduling(client);
    },
  });
  function start() {
    action.reset();
    setShareError(undefined);
    setUntold(false);
  }
  function ask(next: Confirm) {
    start();
    setReopen(true);
    opener.current = document.activeElement as HTMLElement | null;
    setConfirm(next);
  }
  async function share(link: SchedulingLink) {
    setSharing(true);
    try {
      setUrl((await shareSchedulingLink(unit, link.id)).url);
    } catch (error) {
      setShareError(error);
    } finally {
      setSharing(false);
      setConfirm(undefined);
      void refreshScheduling(client);
    }
  }
  function confirmed() {
    if (confirm?.kind === "share") void share(confirm.link);
    else if (confirm?.kind === "cancelLink") action.mutate({ kind: "cancelLink", link: confirm.link.id });
    else if (confirm) action.mutate({ event: confirm.interview.id, reopen });
  }
  const busy = action.isPending || sharing;
  const failed = action.error ?? shareError;
  const items = links.data?.items;
  return (
    <section aria-labelledby="interviews-section-heading" data-testid="interviews-section" className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 id="interviews-section-heading" className="font-display text-sm font-semibold">
          {t("interviews.scheduling.section.title")}
        </h3>
        {canManage && items ? (
          <Button
            ref={scheduleButton}
            variant="outline"
            size="sm"
            data-testid="scheduling-open"
            onClick={() => {
              start();
              setCreated(undefined);
              setScheduling(true);
            }}
          >
            {t("interviews.scheduling.section.schedule")}
          </Button>
        ) : null}
      </div>
      {links.isPending ? (
        <QueryLoading testId="interviews-section-loading" label={t("interviews.scheduling.loading")} />
      ) : null}
      {links.isError ? (
        <QueryError
          error={links.error}
          testId="interviews-section-error"
          message={t("interviews.scheduling.errors.load")}
          retryLabel={t("interviews.scheduling.retry")}
          onRetry={() => void links.refetch()}
        />
      ) : null}
      {untold ? (
        <p role="alert" className="text-destructive text-sm" data-testid="interview-not-told">
          {t("interviews.scheduling.interview.notTold")}
        </p>
      ) : null}
      {failed ? (
        <p role="alert" className="text-destructive text-sm" data-testid="scheduling-action-error">
          {t(schedulingErrorKey(failed))}
        </p>
      ) : null}
      {created && created.title_findings.length > 0 ? (
        <div role="status" className="bg-card rounded-md border p-3 text-sm" data-testid="scheduling-title-warnings">
          <p>{t("interviews.scheduling.section.titleWarnings")}</p>
          <ul className="text-muted-foreground">
            {created.title_findings.map((finding) => (
              <li key={`${finding.rule_id}-${finding.start}`}>
                <bdi {...USER_CONTENT}>{finding.excerpt ?? finding.code}</bdi> ({finding.legal_reference})
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {items?.length === 0 ? (
        <p className="text-muted-foreground text-sm" data-testid="interviews-section-empty">
          {t("interviews.scheduling.section.empty")}
        </p>
      ) : null}
      {items && items.length > 0 ? (
        <ul className="bg-card divide-y rounded-md border">
          {items.map((link) => (
            <LinkItem
              key={link.id}
              link={link}
              canManage={canManage}
              busy={busy}
              resend={() => {
                start();
                action.mutate({ kind: "resend", link: link.id });
              }}
              ask={ask}
            />
          ))}
        </ul>
      ) : null}
      <ScheduleDialog
        open={scheduling}
        returnFocus={scheduleButton}
        unit={unit}
        applicationId={applicationId}
        close={() => setScheduling(false)}
        created={setCreated}
      />
      <AlertDialog
        open={confirm !== undefined}
        onOpenChange={(open) => (open || busy ? undefined : setConfirm(undefined))}
      >
        <AlertDialogContent data-testid="scheduling-confirm">
          {confirm ? (
            <>
              <AlertDialogHeader>
                <AlertDialogTitle>{t(`interviews.scheduling.confirm.${confirm.kind}.title`)}</AlertDialogTitle>
                <AlertDialogDescription>
                  {t(`interviews.scheduling.confirm.${confirm.kind}.description`)}
                </AlertDialogDescription>
              </AlertDialogHeader>
              {confirm.kind === "cancelInterview" ? (
                <div className="flex items-center gap-2">
                  <Checkbox
                    id="scheduling-reopen"
                    checked={reopen}
                    data-testid="scheduling-reopen"
                    onCheckedChange={(checked) => setReopen(checked === true)}
                  />
                  <Label htmlFor="scheduling-reopen">{t("interviews.scheduling.confirm.cancelInterview.reopen")}</Label>
                </div>
              ) : null}
              <AlertDialogFooter>
                <AlertDialogCancel disabled={busy}>{t("interviews.scheduling.back")}</AlertDialogCancel>
                <Button
                  variant={confirm.kind === "share" ? "default" : "destructive"}
                  disabled={busy}
                  data-testid="scheduling-confirm-accept"
                  onClick={confirmed}
                >
                  {t(`interviews.scheduling.confirm.${confirm.kind}.accept`)}
                </Button>
              </AlertDialogFooter>
            </>
          ) : null}
        </AlertDialogContent>
      </AlertDialog>
      <ShareLinkDialog url={url} close={() => setUrl(undefined)} returnFocus={opener} />
    </section>
  );
}

function LinkItem({
  link,
  canManage,
  busy,
  resend,
  ask,
}: {
  link: SchedulingLink;
  canManage: boolean;
  busy: boolean;
  resend: () => void;
  ask: (confirm: Confirm) => void;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const live = link.status === "Open" || link.status === "Booked";
  const invitation = invitationState(link);
  const person = link.interviewer?.display_name ?? link.pool?.name;
  return (
    <li className="space-y-2 p-3 text-sm" data-testid={`scheduling-link-${link.id}`}>
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0">
          <p className="font-medium break-words">
            {link.title ? <bdi {...USER_CONTENT}>{link.title}</bdi> : t("interviews.scheduling.untitled")}
          </p>
          <p className="text-muted-foreground flex flex-wrap gap-x-3 break-words">
            {person ? <InterviewerName name={person} /> : null}
            <span>{t("interviews.scheduling.minutes", { count: link.duration_minutes })}</span>
          </p>
        </div>
        <Badge variant="outline" data-testid="scheduling-link-status">
          {t(`interviews.scheduling.link.status.${link.status}`)}
        </Badge>
      </div>
      {link.status === "Open" ? (
        <p className="text-muted-foreground text-xs">
          {t("interviews.scheduling.link.expires")}{" "}
          <time dateTime={link.expires_at} className="font-mono tabular-nums">
            {formatDate(link.expires_at)}
          </time>
        </p>
      ) : null}
      {live ? (
        <p
          className={invitation === "notSent" ? "text-destructive text-xs" : "text-muted-foreground text-xs"}
          data-testid="scheduling-invitation"
          data-invitation={invitation}
        >
          {t(`interviews.scheduling.link.invitation.${invitation}`)}
        </p>
      ) : null}
      {link.events.map((interview) => (
        <div key={interview.id} className="space-y-1 border-l pl-3" data-testid={`interview-${interview.id}`}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <InterviewTime interview={interview} />
            <InterviewStatus interview={interview} />
          </div>
          <p className="text-muted-foreground break-words">
            <InterviewerName name={interview.interviewer.display_name} />
          </p>
          <VideoLink interview={interview} />
          <CalendarSyncState interview={interview} />
          <Reminders interview={interview} />
          {interview.cancel_reason === "Staff" && !interview.candidate_notified ? (
            <p className="text-destructive text-xs" data-testid="interview-candidate-not-told">
              {t("interviews.scheduling.interview.notTold")}
            </p>
          ) : null}
          {canManage && interview.status === "Confirmed" ? (
            <Button
              variant="outline"
              size="sm"
              disabled={busy}
              data-testid="interview-cancel"
              onClick={() => ask({ kind: "cancelInterview", interview })}
            >
              {t("interviews.scheduling.interview.cancel")}
            </Button>
          ) : null}
        </div>
      ))}
      {canManage && live ? (
        <div className="flex flex-wrap gap-2">
          <Button variant="outline" size="sm" disabled={busy} data-testid="scheduling-resend" onClick={resend}>
            {t("interviews.scheduling.link.resend")}
          </Button>
          <Button
            variant="outline"
            size="sm"
            disabled={busy}
            data-testid="scheduling-share"
            onClick={() => ask({ kind: "share", link })}
          >
            {t("interviews.scheduling.link.share")}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            disabled={busy}
            data-testid="scheduling-cancel-link"
            onClick={() => ask({ kind: "cancelLink", link })}
          >
            {t("interviews.scheduling.link.cancel")}
          </Button>
        </div>
      ) : null}
    </li>
  );
}
