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
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { changedMembers } from "@/lib/changed-members";
import { onlineWrites } from "@/lib/not-sent";
import { fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";
import { getIdentityEpoch, subscribeIdentityEpoch } from "@/lib/session";
import {
  createWebhookEndpoint,
  known,
  type UpdateWebhookEndpoint,
  URL_RULES,
  updateWebhookEndpoint,
  WEBHOOK_EVENTS,
  WEBHOOK_URL_REJECTED_TYPE,
  WEBHOOKS_QUERY_KEY,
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

/** The members of the form as the API takes them. The order of the events says nothing. */
function endpointBody(url: string, description: string, events: readonly string[]) {
  return { url: url.trim(), description: description.trim() || null, events: events.toSorted() };
}

/**
 * Creates (`endpoint` `null`) or edits an endpoint. A new endpoint's secret is shown here, once;
 * while the create is pending or the secret is on screen, only the dialog's buttons close it.
 * Closing it before the answer arrived calls `onAbandon`: the write may still happen, and a late
 * secret is dropped.
 */
export function WebhookDialog({
  endpoint,
  onClose,
  onAbandon,
}: {
  endpoint: WebhookEndpoint | null | undefined;
  onClose: () => void;
  onAbandon: (write: "create" | "save") => void;
}) {
  const [locked, setLocked] = useState(false);
  const close = () => {
    setLocked(false);
    onClose();
  };
  return (
    <Dialog open={endpoint !== undefined} onOpenChange={(next) => (next || locked ? undefined : close())}>
      {endpoint !== undefined ? (
        <EndpointForm
          endpoint={endpoint}
          locked={locked}
          onLockedChange={setLocked}
          onDone={close}
          onAbandon={onAbandon}
        />
      ) : null}
    </Dialog>
  );
}

export type RotatedSecret = { url: string; secret: string };

/** The secret after a rotation, with the endpoint it signs for. */
export function WebhookSecretDialog({ rotated, onClose }: { rotated: RotatedSecret | undefined; onClose: () => void }) {
  return (
    <Dialog open={rotated !== undefined}>
      {rotated ? <Rotated key={rotated.secret} rotated={rotated} onDone={onClose} /> : null}
    </Dialog>
  );
}

function Rotated({ rotated, onDone }: { rotated: RotatedSecret; onDone: () => void }) {
  const { t } = useTranslation();
  useCloseOnIdentityChange(onDone);
  return (
    <DialogContent
      className="gap-4"
      data-testid="webhook-secret-dialog"
      onEscapeKeyDown={(event) => event.preventDefault()}
      onInteractOutside={(event) => event.preventDefault()}
    >
      <div className="flex flex-col gap-2 px-6 pt-6">
        <DialogTitle>{t("settings.webhooks.secret.title")}</DialogTitle>
        <DialogDescription>{t("settings.webhooks.secret.warning")}</DialogDescription>
        <p className="font-mono text-xs break-all" data-testid="webhook-secret-url" {...USER_CONTENT}>
          {rotated.url}
        </p>
      </div>
      <SecretValue secret={rotated.secret} onDone={onDone} />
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
        <Button
          type="button"
          // The next queued secret puts its own Done here: the rest of a double click is not for it.
          onClick={(event) => (event.detail > 1 ? undefined : onDone())}
          data-testid="webhook-secret-done"
        >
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
  onAbandon,
}: {
  endpoint: WebhookEndpoint | null;
  locked: boolean;
  onLockedChange: (locked: boolean) => void;
  onDone: () => void;
  onAbandon: (write: "create" | "save") => void;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const [url, setUrl] = useState(endpoint?.url ?? "");
  const [description, setDescription] = useState(endpoint?.description ?? "");
  const [events, setEvents] = useState<string[]>(endpoint?.events ?? ["job.approval_requested"]);
  const [secret, setSecret] = useState<string | null>(null);
  const sameIdentity = useCloseOnIdentityChange(onDone);

  // Members of a save whose answer was lost: the server may hold them, so they go again.
  const unconfirmed = useRef(new Set<keyof UpdateWebhookEndpoint>());
  /** What an edit sends: what differs from the endpoint the dialog was opened with. */
  const changes = (opened: WebhookEndpoint): UpdateWebhookEndpoint =>
    changedMembers<UpdateWebhookEndpoint>(
      endpointBody(opened.url, opened.description ?? "", opened.events),
      endpointBody(url, description, events),
      [],
      unconfirmed.current,
    );

  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationFn: () =>
      write(async () => {
        const body = endpointBody(url, description, events);
        if (endpoint) {
          const changed = changes(endpoint);
          try {
            await updateWebhookEndpoint(queryClient, endpoint.id, changed);
          } catch (error) {
            if (isCandidateWriteOutcomeUnknown(error)) {
              for (const name of Object.keys(changed)) unconfirmed.current.add(name as keyof UpdateWebhookEndpoint);
            }
            throw error;
          }
          return;
        }
        await createWebhookEndpoint(queryClient, body, (value) => {
          if (sameIdentity()) {
            setSecret(value);
          }
        });
      }),
    gcTime: 0,
    // Offline, fail at once: a paused write would be sent on reconnect, after the dialog closed.
    networkMode: "always",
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
    if (endpoint && Object.keys(changes(endpoint)).length === 0) {
      onDone();
      return;
    }
    onLockedChange(true);
    // Callbacks of the call, not of the mutation: they do not run once this form is closed, so an
    // abandoned request cannot close or unlock a later dialog.
    mutation.mutate(undefined, {
      onSuccess: endpoint ? () => onDone() : undefined,
      onError: () => onLockedChange(false),
    });
  };
  const cancel = () => {
    if (mutation.isPending) {
      // The server may still do the write, so read the list again now.
      void queryClient.invalidateQueries({ queryKey: [...WEBHOOKS_QUERY_KEY, "list"] });
      onAbandon(endpoint ? "save" : "create");
    }
    onDone();
  };
  const keepOpen = (event: Event) => {
    if (locked) {
      event.preventDefault();
    }
  };
  const formTitle = endpoint ? "settings.webhooks.form.editTitle" : "settings.webhooks.form.createTitle";

  return (
    <DialogContent
      className="gap-4"
      data-testid="webhook-dialog"
      onEscapeKeyDown={keepOpen}
      onInteractOutside={keepOpen}
    >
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
            <Button type="button" variant="outline" onClick={cancel} data-testid="webhook-cancel">
              {t(mutation.isPending ? "settings.webhooks.close" : "settings.webhooks.cancel")}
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
