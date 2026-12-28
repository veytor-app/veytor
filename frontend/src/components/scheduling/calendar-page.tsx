import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { CircleAlert, CircleCheck } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/privacy/portal-format";
import { WorkingHoursEditor } from "@/components/scheduling/working-hours-editor";
import { PageHeader } from "@/components/shell/page-header";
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
import { useMe } from "@/lib/access";
import {
  authorizeCalendar,
  type CalendarConnection,
  type CalendarProvider,
  type CalendarResult,
  calendarConnectionQuery,
  disconnectCalendar,
  refreshScheduling,
  schedulingErrorKey,
  webUrl,
} from "@/lib/scheduling/api";

/** `/settings/calendar`: the signed-in user's own calendar connection and working hours (spec S5 item 1). */
export function CalendarPage({ result }: { result: CalendarResult | undefined }) {
  const { t } = useTranslation();
  const user = useMe()?.user?.id;
  return (
    <div data-testid="page-calendar">
      <PageHeader
        title={t("interviews.scheduling.calendar.title")}
        description={t("interviews.scheduling.calendar.description")}
      />
      {result ? <ResultMessage result={result} /> : null}
      <div className="space-y-6">
        {user ? <Connection user={user} /> : null}
        <WorkingHoursEditor />
      </div>
    </div>
  );
}

function ResultMessage({ result }: { result: CalendarResult }) {
  const { t } = useTranslation();
  const ok = result === "connected";
  const Icon = ok ? CircleCheck : CircleAlert;
  return (
    <div
      role={ok ? "status" : "alert"}
      className="bg-card shadow-card mb-4 flex max-w-xl items-start gap-3 rounded-xl border p-4 text-sm"
      data-testid="calendar-result"
      data-result={result}
    >
      <Icon
        size={16}
        strokeWidth={1.75}
        aria-hidden="true"
        className={ok ? "text-muted-foreground mt-0.5 shrink-0" : "text-destructive mt-0.5 shrink-0"}
      />
      <p>{t(`interviews.scheduling.calendar.results.${result}`)}</p>
    </div>
  );
}

function Connection({ user }: { user: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const navigate = useNavigate();
  const connection = useQuery(calendarConnectionQuery(user));
  const [confirm, setConfirm] = useState(false);
  // The message of an earlier redirect no longer describes the page after another action.
  const clearResult = () => void navigate({ to: "/settings/calendar", search: {}, replace: true });
  const connect = useMutation({
    mutationFn: async (provider: CalendarProvider) => {
      const { authorization_url } = await authorizeCalendar(provider);
      const url = webUrl(authorization_url);
      if (!url) throw new Error("The authorization address is not a web address");
      window.location.assign(url);
    },
    // Fail offline: a paused action would run on reconnect, unasked.
    networkMode: "always",
    onMutate: () => {
      disconnect.reset();
      clearResult();
    },
    onError: () => refreshScheduling(client),
  });
  const disconnect = useMutation({
    mutationFn: disconnectCalendar,
    networkMode: "always",
    onMutate: () => {
      connect.reset();
      clearResult();
    },
    onSettled: () => {
      setConfirm(false);
      return refreshScheduling(client);
    },
  });
  if (connection.isPending) {
    return <QueryLoading testId="calendar-loading" label={t("interviews.scheduling.calendar.loading")} />;
  }
  const data = connection.data;
  if (!data) {
    return (
      <QueryError
        error={connection.error}
        testId="calendar-error"
        message={t("interviews.scheduling.errors.load")}
        retryLabel={t("interviews.scheduling.retry")}
        onRetry={() => void connection.refetch()}
      />
    );
  }
  const failed = connect.error ?? disconnect.error;
  const busy = connect.isPending || disconnect.isPending;
  return (
    <div className="max-w-xl space-y-3">
      {data.connection ? (
        <Connected
          connection={data.connection}
          canReconnect={data.available_providers.includes(data.connection.provider)}
          busy={busy}
          reconnect={(provider) => connect.mutate(provider)}
          disconnect={() => setConfirm(true)}
        />
      ) : (
        <div className="bg-card shadow-card space-y-3 rounded-xl border p-5" data-testid="calendar-empty">
          <p className="text-sm">
            {data.available_providers.length > 0
              ? t("interviews.scheduling.calendar.none")
              : t("interviews.scheduling.calendar.noProviders")}
          </p>
          <div className="flex flex-wrap gap-2">
            {data.available_providers.map((provider) => (
              <Button
                key={provider}
                disabled={busy}
                data-testid={`calendar-connect-${provider}`}
                onClick={() => connect.mutate(provider)}
              >
                {t(`interviews.scheduling.calendar.connect.${provider}`)}
              </Button>
            ))}
          </div>
        </div>
      )}
      {failed ? (
        <p role="alert" className="text-destructive text-sm" data-testid="calendar-action-error">
          {t(schedulingErrorKey(failed))}
        </p>
      ) : null}
      <AlertDialog open={confirm} onOpenChange={setConfirm}>
        <AlertDialogContent data-testid="calendar-disconnect-dialog">
          <AlertDialogHeader>
            <AlertDialogTitle>{t("interviews.scheduling.calendar.disconnectTitle")}</AlertDialogTitle>
            <AlertDialogDescription>{t("interviews.scheduling.calendar.disconnectDescription")}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("interviews.scheduling.back")}</AlertDialogCancel>
            <Button
              variant="destructive"
              disabled={disconnect.isPending}
              data-testid="calendar-disconnect-confirm"
              onClick={() => disconnect.mutate()}
            >
              {t("interviews.scheduling.calendar.disconnect")}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}

function Connected({
  connection,
  canReconnect,
  busy,
  reconnect,
  disconnect,
}: {
  connection: CalendarConnection;
  canReconnect: boolean;
  busy: boolean;
  reconnect: (provider: CalendarProvider) => void;
  disconnect: () => void;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDateTime();
  const broken = connection.status === "needs_reconnect";
  return (
    <div className="bg-card shadow-card space-y-3 rounded-xl border p-5" data-testid="calendar-connection">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="font-display text-xl font-bold tracking-tight">
          {t(`interviews.scheduling.calendar.provider.${connection.provider}`)}
        </h2>
        <Badge variant={broken ? "destructive" : "outline"} data-testid="calendar-status">
          {t(`interviews.scheduling.calendar.status.${connection.status}`)}
        </Badge>
      </div>
      {connection.account_email ? (
        <p className="text-sm break-all" data-testid="calendar-account">
          <bdi {...USER_CONTENT}>{connection.account_email}</bdi>
        </p>
      ) : null}
      <p className="text-muted-foreground text-xs">
        {t("interviews.scheduling.calendar.connectedOn")}{" "}
        <time dateTime={connection.created_at} className="tabular-nums">
          {formatDate(connection.created_at)}
        </time>
      </p>
      {broken ? (
        <p className="text-sm" data-testid="calendar-reason">
          {t(`interviews.scheduling.calendar.reason.${connection.status_reason ?? "token_revoked"}`)}
        </p>
      ) : null}
      <div className="flex flex-wrap gap-2">
        {broken && canReconnect ? (
          <Button disabled={busy} data-testid="calendar-reconnect" onClick={() => reconnect(connection.provider)}>
            {t("interviews.scheduling.calendar.reconnect")}
          </Button>
        ) : null}
        <Button variant="outline" disabled={busy} data-testid="calendar-disconnect" onClick={disconnect}>
          {t("interviews.scheduling.calendar.disconnect")}
        </Button>
      </div>
    </div>
  );
}
