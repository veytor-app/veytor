import { type FormEvent, useEffect, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { isApiError } from "@/lib/api-client";
import { fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";
import { getIdentityEpoch, subscribeIdentityEpoch } from "@/lib/session";
import {
  createWebhookEndpoint,
  known,
  URL_RULES,
  updateWebhookEndpoint,
  WEBHOOK_EVENTS,
  WEBHOOK_URL_REJECTED_TYPE,
  type WebhookEndpoint,
} from "@/lib/webhooks";

import { CopyButton, ErrorText } from "./shared";
import { USER_CONTENT } from "./user-content";
import { webhookErrorMessage } from "./webhook-errors";

/**
 * Closes when the signed-in account changes (a second tab), which drops any secret on screen.
 * Returns whether the account is still the one the caller opened with.
 */
function useCloseOnIdentityChange(close: () => void) {
  const openedFor = useRef(getIdentityEpoch());
  const latest = useRef(close);
  useEffect(() => {
    latest.current = close;
  });
  useEffect(
    () =>
      subscribeIdentityEpoch(() => {
        if (getIdentityEpoch() !== openedFor.current) {
          latest.current();
        }
      }),
    [],
  );
  return () => getIdentityEpoch() === openedFor.current;
}

/**
 * Creates (`endpoint` `null`) or edits an endpoint. A new endpoint's secret is shown here, once;
 * while the create is pending or the secret is on screen, only the dialog's buttons close it.
 */
export function WebhookDialog({
  endpoint,
  onClose,
}: {
  endpoint: WebhookEndpoint | null | undefined;
  onClose: () => void;
}) {
  const [locked, setLocked] = useState(false);
  const close = () => {
    setLocked(false);
    onClose();
  };
  return (
    <Dialog open={endpoint !== undefined} onOpenChange={(next) => (next || locked ? undefined : close())}>
      {endpoint !== undefined ? (
        <EndpointForm endpoint={endpoint} locked={locked} onLockedChange={setLocked} onDone={close} />
      ) : null}
    </Dialog>
  );
}

/** The secret after a rotation. */
export function WebhookSecretDialog({ secret, onClose }: { secret: string | null; onClose: () => void }) {
  return (
    <Dialog open={secret !== null}>
      {secret !== null ? <RotatedSecret secret={secret} onDone={onClose} /> : null}
    </Dialog>
  );
}

function RotatedSecret({ secret, onDone }: { secret: string; onDone: () => void }) {
  const { t } = useTranslation();
  useCloseOnIdentityChange(onDone);
  return (
    <DialogContent
      data-testid="webhook-secret-dialog"
      onEscapeKeyDown={(event) => event.preventDefault()}
      onInteractOutside={(event) => event.preventDefault()}
    >
      <div className="flex flex-col gap-2 px-6 pt-6">
        <DialogTitle>{t("settings.webhooks.secret.title")}</DialogTitle>
        <DialogDescription>{t("settings.webhooks.secret.warning")}</DialogDescription>
      </div>
      <SecretValue secret={secret} onDone={onDone} />
    </DialogContent>
  );
}

function SecretValue({ secret, onDone }: { secret: string; onDone: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-col gap-3 px-6 pb-6">
      <div className="flex gap-2">
        <Input
          readOnly
          value={secret}
          aria-label={t("settings.webhooks.secret.label")}
          data-testid="webhook-secret-value"
          className="font-mono"
          {...USER_CONTENT}
        />
        <CopyButton value={secret} testId="webhook-secret-copy" />
      </div>
      <div className="flex justify-end pt-2">
        <Button type="button" onClick={onDone} data-testid="webhook-secret-done">
          {t("settings.webhooks.done")}
        </Button>
      </div>
    </div>
  );
}

function EndpointForm({
  endpoint,
  locked,
  onLockedChange,
  onDone,
}: {
  endpoint: WebhookEndpoint | null;
  locked: boolean;
  onLockedChange: (locked: boolean) => void;
  onDone: () => void;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const [url, setUrl] = useState(endpoint?.url ?? "");
  const [description, setDescription] = useState(endpoint?.description ?? "");
  const [events, setEvents] = useState<string[]>(endpoint?.events ?? ["job.approval_requested"]);
  const [secret, setSecret] = useState<string | null>(null);
  const sameIdentity = useCloseOnIdentityChange(onDone);

  const mutation = useMutation({
    mutationFn: async () => {
      const body = { url: url.trim(), description: description.trim() || null, events };
      if (endpoint) {
        await updateWebhookEndpoint(queryClient, endpoint.id, body);
        return;
      }
      await createWebhookEndpoint(queryClient, body, (value) => {
        if (sameIdentity()) {
          setSecret(value);
        }
      });
    },
    gcTime: 0,
    onError: () => onLockedChange(false),
  });

  const error = mutation.error;
  const invalid = isApiError(error) ? serverFieldErrors(error, ["url", "description", "events"]) : [];
  const invalidMessage = (field: string) => {
    const found = invalid.find((item) => item.field === field);
    return found ? t(fieldErrorKey(i18n, found.code)) : undefined;
  };
  const rejected = isApiError(error) && error.type === WEBHOOK_URL_REJECTED_TYPE ? error : undefined;
  const urlError = rejected
    ? t(`settings.webhooks.urlRules.${known(URL_RULES, rejected.code) ?? "other"}`)
    : invalidMessage("url");

  const submit = (event: FormEvent) => {
    event.preventDefault();
    onLockedChange(true);
    mutation.mutate(undefined, { onSuccess: () => (endpoint ? onDone() : onLockedChange(true)) });
  };
  const keepOpen = (event: Event) => {
    if (locked) {
      event.preventDefault();
    }
  };
  const formTitle = endpoint ? "settings.webhooks.form.editTitle" : "settings.webhooks.form.createTitle";

  return (
    <DialogContent data-testid="webhook-dialog" onEscapeKeyDown={keepOpen} onInteractOutside={keepOpen}>
      <div className="flex flex-col gap-2 px-6 pt-6">
        <DialogTitle>{t(secret ? "settings.webhooks.secret.title" : formTitle)}</DialogTitle>
        <DialogDescription>
          {t(secret ? "settings.webhooks.secret.warning" : "settings.webhooks.form.description")}
        </DialogDescription>
      </div>
      {secret ? (
        <SecretValue secret={secret} onDone={onDone} />
      ) : (
        <form noValidate onSubmit={submit} className="flex flex-col gap-4 px-6 pb-6">
          <FieldShell testId="webhook-url-field" label={t("settings.webhooks.form.url")} error={urlError}>
            {(control) => (
              <Input
                {...control}
                type="url"
                autoComplete="off"
                className="font-mono"
                data-testid="webhook-url-input"
                value={url}
                onChange={(event) => setUrl(event.target.value)}
              />
            )}
          </FieldShell>
          <FieldShell
            testId="webhook-description"
            label={t("settings.webhooks.form.note")}
            error={invalidMessage("description")}
          >
            {(control) => (
              <Input
                {...control}
                data-testid="webhook-description"
                maxLength={200}
                value={description}
                onChange={(event) => setDescription(event.target.value)}
              />
            )}
          </FieldShell>
          <fieldset className="flex flex-col gap-2">
            <legend className="mb-2 text-sm font-medium">{t("settings.webhooks.form.events")}</legend>
            {WEBHOOK_EVENTS.map((name) => (
              <Label key={name} className="flex items-center gap-2 font-mono text-xs font-normal">
                <Checkbox
                  checked={events.includes(name)}
                  data-testid={`webhook-event-${name}`}
                  onCheckedChange={(checked) =>
                    setEvents(checked === true ? [...events, name] : events.filter((item) => item !== name))
                  }
                />
                <span {...USER_CONTENT}>{name}</span>
              </Label>
            ))}
            {invalidMessage("events") ? (
              <p className="text-destructive text-xs font-medium">{invalidMessage("events")}</p>
            ) : null}
          </fieldset>
          {mutation.isError && !urlError && invalid.length === 0 ? (
            <ErrorText testId="webhook-form-error">{webhookErrorMessage(t, error)}</ErrorText>
          ) : null}
          <div className="flex justify-end gap-2 pt-2">
            <Button type="button" variant="outline" disabled={mutation.isPending} onClick={onDone}>
              {t("settings.webhooks.cancel")}
            </Button>
            <Button
              type="submit"
              disabled={mutation.isPending || url.trim() === "" || events.length === 0}
              data-testid="webhook-submit"
            >
              {t(endpoint ? "settings.webhooks.form.save" : "settings.webhooks.form.create")}
            </Button>
          </div>
        </form>
      )}
    </DialogContent>
  );
}
