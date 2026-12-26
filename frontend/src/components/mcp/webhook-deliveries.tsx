import { useState } from "react";

import { useInfiniteQuery, useMutation, useQueryClient } from "@tanstack/react-query";

import { RefreshCw, RotateCcw } from "lucide-react";
import { useTranslation } from "react-i18next";

import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { onlineWrites } from "@/lib/not-sent";
import {
  DELIVERY_ERRORS,
  DELIVERY_STATUSES,
  type DeliveryStatus,
  known,
  redeliverWebhook,
  type WebhookDelivery,
  webhookDeliveriesQueryOptions,
} from "@/lib/webhooks";

import { ErrorText } from "./shared";
import { CODE_CLASSES, USER_CONTENT } from "./user-content";
import { webhookErrorMessage } from "./webhook-errors";

/** The delivery log of one endpoint, newest first. */
export function DeliveryLog({ endpointId }: { endpointId: string }) {
  const { t } = useTranslation();
  const [status, setStatus] = useState<DeliveryStatus | undefined>(undefined);
  const log = useInfiniteQuery(webhookDeliveriesQueryOptions(endpointId, status));
  const items = log.data?.pages.flatMap((page) => page.items) ?? [];

  return (
    <div data-testid="webhook-deliveries" className="flex min-w-0 flex-col gap-3 border-t pt-3">
      <div className="flex flex-wrap gap-2">
        <Select value={status ?? "all"} onValueChange={(value) => setStatus(known(DELIVERY_STATUSES, value))}>
          <SelectTrigger
            className="w-48"
            aria-label={t("settings.webhooks.deliveries.filter")}
            data-testid="webhook-status-filter"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper">
            <SelectItem value="all" data-testid="webhook-status-all">
              {t("settings.webhooks.deliveries.all")}
            </SelectItem>
            {DELIVERY_STATUSES.map((value) => (
              <SelectItem key={value} value={value} data-testid={`webhook-status-${value}`}>
                {t(`settings.webhooks.deliveries.status.${value}`)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Button
          variant="outline"
          disabled={log.isFetching}
          onClick={() => void log.refetch()}
          data-testid="webhook-log-refresh"
        >
          <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.webhooks.deliveries.refresh")}
        </Button>
      </div>
      {log.isPending ? <QueryLoading testId="webhook-log-loading" label={t("settings.webhooks.loading")} /> : null}
      {log.isError ? (
        <QueryError
          error={log.error}
          testId="webhook-log-error"
          message={t("settings.webhooks.deliveries.loadFailed")}
          retryLabel={t("settings.webhooks.retry")}
          onRetry={() => void log.refetch()}
        />
      ) : null}
      {log.isSuccess && items.length === 0 ? (
        <p className="text-muted-foreground text-sm" data-testid="webhook-log-empty">
          {t("settings.webhooks.deliveries.empty")}
        </p>
      ) : null}
      {items.length > 0 ? (
        <ul className="flex flex-col divide-y rounded-md border">
          {items.map((delivery) => (
            <DeliveryRow key={delivery.id} endpointId={endpointId} delivery={delivery} />
          ))}
        </ul>
      ) : null}
      {log.hasNextPage ? (
        <Button
          variant="outline"
          size="sm"
          className="self-start"
          disabled={log.isFetchingNextPage}
          onClick={() => void log.fetchNextPage()}
          data-testid="webhook-log-more"
        >
          {t("settings.webhooks.deliveries.more")}
        </Button>
      ) : null}
    </div>
  );
}

function DeliveryRow({ endpointId, delivery }: { endpointId: string; delivery: WebhookDelivery }) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  const redeliver = useMutation({
    mutationFn: () => write(() => redeliverWebhook(queryClient, endpointId, delivery.id)),
    // Offline, fail at once: a paused send would go out on reconnect, even after the page was left.
    networkMode: "always",
  });
  const status = known(DELIVERY_STATUSES, delivery.status);
  const failure = known(DELIVERY_ERRORS, delivery.last_error);
  const format = new Intl.DateTimeFormat(i18n.language, { dateStyle: "short", timeStyle: "medium" });
  const times = [
    ["created", delivery.event.created_at],
    ["lastAttempt", delivery.last_attempt_at],
    ["nextAttempt", delivery.next_attempt_at],
    ["succeeded", delivery.succeeded_at],
  ] as const;

  return (
    <li data-testid="webhook-delivery" data-status={delivery.status} className="flex flex-col gap-2 p-3">
      <div className="flex flex-wrap items-center gap-2">
        <Badge
          variant={status === "failed" ? "destructive" : status === "succeeded" ? "outline" : "secondary"}
          className="font-normal"
          data-testid="webhook-delivery-status"
        >
          {status ? t(`settings.webhooks.deliveries.status.${status}`) : delivery.status}
        </Badge>
        <span className={CODE_CLASSES} data-testid="webhook-delivery-type" {...USER_CONTENT}>
          {delivery.event.type}
        </span>
        {status !== "pending" ? (
          <Button
            variant="outline"
            size="sm"
            className="ml-auto"
            disabled={redeliver.isPending}
            onClick={() => redeliver.mutate()}
            data-testid="webhook-redeliver"
          >
            <RotateCcw size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("settings.webhooks.deliveries.redeliver")}
          </Button>
        ) : null}
      </div>
      <dl className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
        <Fact label={t("settings.webhooks.deliveries.attempts")} testId="webhook-delivery-attempts">
          {delivery.attempts}
        </Fact>
        {delivery.last_status_code == null ? null : (
          <Fact label={t("settings.webhooks.deliveries.responseCode")} testId="webhook-delivery-code">
            {delivery.last_status_code}
          </Fact>
        )}
        {delivery.last_error ? (
          <Fact label={t("settings.webhooks.deliveries.lastError")} testId="webhook-delivery-error">
            {failure ? t(`settings.webhooks.deliveries.errors.${failure}`) : delivery.last_error}
          </Fact>
        ) : null}
        {times.map(([name, value]) =>
          value ? (
            <Fact key={name} label={t(`settings.webhooks.deliveries.${name}`)} testId={`webhook-delivery-${name}`}>
              {format.format(new Date(value))}
            </Fact>
          ) : null,
        )}
      </dl>
      {redeliver.isError ? (
        <ErrorText testId="webhook-redeliver-error">{webhookErrorMessage(t, redeliver.error)}</ErrorText>
      ) : null}
    </li>
  );
}

function Fact({ label, testId, children }: { label: string; testId: string; children: string | number }) {
  return (
    <div className="flex flex-wrap gap-x-1">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="font-mono tabular-nums" data-testid={testId} {...USER_CONTENT}>
        {children}
      </dd>
    </div>
  );
}
