import { useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { History, KeyRound, Pencil, Plus, Send, Trash2, Webhook, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/shell/empty-state";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { onlineWrites } from "@/lib/not-sent";
import { getIdentityEpoch } from "@/lib/session";
import {
  deleteWebhookEndpoint,
  rotateWebhookSecret,
  sendWebhookTest,
  updateWebhookEndpoint,
  type WebhookEndpoint,
  webhookEndpointsQueryOptions,
} from "@/lib/webhooks";

import { ConfirmAction, type ConfirmRequest } from "./confirm-action";
import { ErrorText, Section } from "./shared";
import { CODE_CLASSES, USER_CONTENT } from "./user-content";
import { DeliveryLog } from "./webhook-deliveries";
import { type RotatedSecret, WebhookDialog, WebhookSecretDialog } from "./webhook-dialog";
import { webhookErrorMessage } from "./webhook-errors";

/** The organization's webhook endpoints, for `webhooks.manage`. */
export function WebhooksSection() {
  const { t } = useTranslation();
  const endpoints = useQuery(webhookEndpointsQueryOptions());
  // `null` creates; an endpoint edits it; `undefined` is closed.
  const [editing, setEditing] = useState<WebhookEndpoint | null | undefined>(undefined);
  // Held here, not on a row: a secret cannot be read again, so no list state may unmount it.
  // A queue: a second rotation can answer while an earlier secret is still on screen.
  const [rotated, setRotated] = useState<RotatedSecret[]>([]);
  // The write whose dialog was closed before its answer arrived.
  const [abandoned, setAbandoned] = useState<"create" | "save" | null>(null);
  // A delete that got no answer. Held here: when it was stored, the list drops its row and dialog.
  const [lostDelete, setLostDelete] = useState<{ id: string; error: unknown } | null>(null);
  const createButton = useRef<HTMLButtonElement>(null);
  const openDialog = (endpoint: WebhookEndpoint | null) => {
    setAbandoned(null);
    setLostDelete(null);
    setEditing(endpoint);
  };

  return (
    <Section
      testId="webhooks"
      title={t("settings.webhooks.title")}
      description={t("settings.webhooks.description")}
      actions={
        <Button ref={createButton} onClick={() => openDialog(null)} data-testid="webhook-create-open">
          <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.webhooks.form.createTitle")}
        </Button>
      }
    >
      {abandoned ? (
        <ErrorText testId="webhook-unknown-outcome">{t(`settings.webhooks.abandoned.${abandoned}`)}</ErrorText>
      ) : null}
      {lostDelete && endpoints.data?.every((endpoint) => endpoint.id !== lostDelete.id) ? (
        <div className="flex items-start justify-between gap-2">
          <ErrorText testId="webhook-delete-unconfirmed">{webhookErrorMessage(t, lostDelete.error)}</ErrorText>
          <Button
            variant="ghost"
            size="icon"
            className="-my-2 shrink-0"
            aria-label={t("settings.webhooks.delete.dismiss")}
            onClick={() => {
              // The button leaves with the notice: keep the keyboard in the section.
              createButton.current?.focus();
              setLostDelete(null);
            }}
            data-testid="webhook-delete-unconfirmed-dismiss"
          >
            <X size={16} strokeWidth={1.75} aria-hidden="true" />
          </Button>
        </div>
      ) : null}
      {endpoints.isPending ? <QueryLoading testId="webhooks-loading" label={t("settings.webhooks.loading")} /> : null}
      {endpoints.isError ? (
        <QueryError
          error={endpoints.error}
          testId="webhooks-error"
          message={t("settings.webhooks.loadFailed")}
          retryLabel={t("settings.webhooks.retry")}
          onRetry={() => void endpoints.refetch()}
        />
      ) : null}
      {endpoints.data ? (
        endpoints.data.length > 0 ? (
          <ul className="bg-card flex flex-col divide-y shadow-card rounded-xl border">
            {endpoints.data.map((endpoint) => (
              <EndpointRow
                key={endpoint.id}
                endpoint={endpoint}
                onEdit={() => openDialog(endpoint)}
                onRotated={(next) => setRotated((queued) => [...queued, next])}
                onDeleteOutcome={setLostDelete}
              />
            ))}
          </ul>
        ) : (
          <EmptyState
            icon={Webhook}
            title={t("settings.webhooks.empty.title")}
            description={t("settings.webhooks.empty.description")}
          />
        )
      ) : null}
      <WebhookDialog endpoint={editing} onClose={() => setEditing(undefined)} onAbandon={setAbandoned} />
      <WebhookSecretDialog rotated={rotated[0]} onClose={() => setRotated((queued) => queued.slice(1))} />
    </Section>
  );
}

function EndpointRow({
  endpoint,
  onEdit,
  onRotated,
  onDeleteOutcome,
}: {
  endpoint: WebhookEndpoint;
  onEdit: () => void;
  onRotated: (rotated: RotatedSecret) => void;
  onDeleteOutcome: (lost: { id: string; error: unknown } | null) => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const [showLog, setShowLog] = useState(false);
  // One memory per action: a test that succeeds says nothing about a lost switch.
  const [toggleWrite] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  const [testWrite] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  // Offline, fail at once: a paused write would be sent on reconnect, even after the page was left.
  const toggle = useMutation({
    mutationFn: (enabled: boolean) => toggleWrite(() => updateWebhookEndpoint(queryClient, endpoint.id, { enabled })),
    networkMode: "always",
  });
  const test = useMutation({
    mutationFn: () => testWrite(() => sendWebhookTest(queryClient, endpoint.id)),
    onSuccess: () => setShowLog(true),
    networkMode: "always",
  });
  const failed = toggle.error ?? test.error;
  const rotate = () => {
    // An account change remounts the section. A late answer from before it is dropped here.
    const askedBy = getIdentityEpoch();
    return rotateWebhookSecret(queryClient, endpoint.id, (secret) => {
      if (getIdentityEpoch() === askedBy) {
        onRotated({ url: endpoint.url, secret });
      }
    });
  };

  const remove = async () => {
    const askedBy = getIdentityEpoch();
    onDeleteOutcome(null);
    try {
      await deleteWebhookEndpoint(queryClient, endpoint.id);
    } catch (error) {
      if (isCandidateWriteOutcomeUnknown(error) && getIdentityEpoch() === askedBy) {
        onDeleteOutcome({ id: endpoint.id, error });
      }
      throw error;
    }
  };

  return (
    <li data-testid="webhook-endpoint" className="flex min-w-0 flex-col gap-3 p-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-0 flex-col gap-1">
          <span className={`${CODE_CLASSES} break-all`} data-testid="webhook-url" {...USER_CONTENT}>
            {endpoint.url}
          </span>
          {endpoint.description ? (
            <span className="text-muted-foreground text-sm break-words" {...USER_CONTENT}>
              {endpoint.description}
            </span>
          ) : null}
          <span className="flex flex-wrap gap-1">
            {endpoint.events.map((event) => (
              <Badge key={event} variant="outline" className="font-mono font-normal" {...USER_CONTENT}>
                {event}
              </Badge>
            ))}
          </span>
        </div>
        <span className="flex items-center gap-2 text-sm">
          <Switch
            checked={endpoint.enabled}
            disabled={toggle.isPending}
            onCheckedChange={(enabled) => {
              // A send still in flight keeps its pending state; only an old error is cleared.
              if (test.isError) test.reset();
              toggle.mutate(enabled);
            }}
            aria-label={t("settings.webhooks.enabledLabel", { url: endpoint.url })}
            data-testid="webhook-enabled"
          />
          {t(endpoint.enabled ? "settings.webhooks.enabled" : "settings.webhooks.disabled")}
        </span>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button
          variant="outline"
          size="sm"
          disabled={test.isPending}
          onClick={() => {
            if (toggle.isError) toggle.reset();
            test.mutate();
          }}
          data-testid="webhook-test"
        >
          <Send size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.webhooks.test")}
        </Button>
        {/* A successful test event opens the log by itself, so the button shows that it is open. */}
        <Button
          variant={showLog ? "secondary" : "outline"}
          size="sm"
          aria-expanded={showLog}
          onClick={() => setShowLog(!showLog)}
          data-testid="webhook-log-toggle"
        >
          <History size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.webhooks.deliveries.title")}
        </Button>
        <Button variant="outline" size="sm" onClick={onEdit} data-testid="webhook-edit">
          <Pencil size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.webhooks.edit")}
        </Button>
        <Button
          variant="outline"
          size="sm"
          data-testid="webhook-rotate"
          onClick={() =>
            setConfirm({
              testId: "webhook-rotate-dialog",
              title: t("settings.webhooks.rotate.title"),
              description: t("settings.webhooks.rotate.description"),
              confirm: t("settings.webhooks.rotate.confirm"),
              run: rotate,
              errorMessage: (error) => webhookErrorMessage(t, error),
            })
          }
        >
          <KeyRound size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.webhooks.rotate.confirm")}
        </Button>
        <Button
          variant="outline"
          size="sm"
          data-testid="webhook-delete"
          onClick={() =>
            setConfirm({
              testId: "webhook-delete-dialog",
              title: t("settings.webhooks.delete.title"),
              description: t("settings.webhooks.delete.description"),
              confirm: t("settings.webhooks.delete.confirm"),
              destructive: true,
              run: remove,
              errorMessage: (error) => webhookErrorMessage(t, error),
            })
          }
        >
          <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("settings.webhooks.delete.confirm")}
        </Button>
      </div>
      {failed ? <ErrorText testId="webhook-action-error">{webhookErrorMessage(t, failed)}</ErrorText> : null}
      {showLog ? <DeliveryLog endpointId={endpoint.id} /> : null}
      <ConfirmAction request={confirm} onClose={() => setConfirm(null)} />
    </li>
  );
}
