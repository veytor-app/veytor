import { type FormEvent, useEffect, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isApiError } from "@/lib/api-client";
import {
  createMcpKey,
  MAX_MCP_KEY_NAME_CHARS,
  MCP_KEY_LIFETIMES,
  MCP_KEYS_QUERY_KEY,
  McpKeyCreateOutcomeUnknownError,
  mcpKeyExpiresAt,
} from "@/lib/mcp-keys";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";
import { getIdentityEpoch, INVALID_CREDENTIALS_TYPE, subscribeIdentityEpoch } from "@/lib/session";

import { CopyButton, ErrorText } from "./shared";
import { USER_CONTENT } from "./user-content";

/**
 * Creates the caller's MCP key and shows it once. The full key lives only in this dialog's state.
 * While the create is pending or the key is on screen, only its own buttons close the dialog.
 * Closing it before the answer arrived calls `onAbandon`: the key may exist, and a late one is
 * dropped.
 */
export function CreateMcpKeyDialog({
  open,
  onClose,
  onAbandon,
}: {
  open: boolean;
  onClose: () => void;
  onAbandon: () => void;
}) {
  const [locked, setLocked] = useState(false);
  const close = () => {
    setLocked(false);
    onClose();
  };
  return (
    <Dialog open={open} onOpenChange={(next) => (next || locked ? undefined : close())}>
      {open ? <CreateForm locked={locked} onLockedChange={setLocked} onDone={close} onAbandon={onAbandon} /> : null}
    </Dialog>
  );
}

function CreateForm({
  locked,
  onLockedChange,
  onDone,
  onAbandon,
}: {
  locked: boolean;
  onLockedChange: (locked: boolean) => void;
  onDone: () => void;
  onAbandon: () => void;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const [name, setName] = useState("");
  const [days, setDays] = useState("90");
  const [password, setPassword] = useState("");
  const [createdKey, setCreatedKey] = useState<string | null>(null);

  // A change of the signed-in account (a second tab) closes the form and drops the key.
  const openedFor = useRef(getIdentityEpoch());
  const done = useRef(onDone);
  useEffect(() => {
    done.current = onDone;
  });
  useEffect(
    () =>
      subscribeIdentityEpoch(() => {
        if (getIdentityEpoch() !== openedFor.current) {
          done.current();
        }
      }),
    [],
  );

  // A create whose answer was lost stays unknown through a later offline attempt.
  const [write] = useState(() => onlineWrites((error) => error instanceof McpKeyCreateOutcomeUnknownError));
  const mutation = useMutation({
    mutationFn: () =>
      write(() =>
        createMcpKey(
          queryClient,
          { name: name.trim(), expires_at: mcpKeyExpiresAt(Number(days), new Date()), current_password: password },
          (key) => {
            if (getIdentityEpoch() === openedFor.current) {
              setCreatedKey(key);
              setPassword("");
            }
          },
        ),
      ),
    gcTime: 0,
    // Offline, fail at once: a paused create would be sent on reconnect, after the dialog closed.
    networkMode: "always",
  });

  const error = mutation.error;
  const nameError =
    isApiError(error) && serverFieldErrors(error, ["name"])[0]
      ? t(fieldErrorKey(i18n, serverFieldErrors(error, ["name"])[0]?.code))
      : undefined;
  const passwordError =
    isApiError(error) && error.type === INVALID_CREDENTIALS_TYPE
      ? t("settings.mcp.keys.errors.wrongPassword")
      : undefined;

  const generalError = (): string | null => {
    if (!mutation.isError || nameError || passwordError) {
      return null;
    }
    if (isNotSent(error)) {
      return t("errors.notSent");
    }
    if (error instanceof McpKeyCreateOutcomeUnknownError) {
      return t("settings.mcp.keys.errors.unknownOutcome");
    }
    if (isApiError(error)) {
      if (error.code === "password-required") {
        return t("settings.mcp.keys.errors.passwordRequired");
      }
      if (error.status === 409) {
        return t("settings.mcp.keys.errors.limit");
      }
      if (error.status === 429) {
        return t("settings.mcp.errors.rateLimited", { seconds: error.retryAfterSeconds ?? 60 });
      }
    }
    return t("settings.mcp.errors.failed");
  };
  const general = generalError();

  const submit = (event: FormEvent) => {
    event.preventDefault();
    onLockedChange(true);
    // Callbacks of the call, not of the mutation: they do not run once this form is closed, so an
    // abandoned request cannot unlock a later dialog.
    mutation.mutate(undefined, { onError: () => onLockedChange(false) });
  };

  const cancel = () => {
    if (mutation.isPending) {
      // The server may still create the key, so read the list again now.
      void queryClient.invalidateQueries({ queryKey: MCP_KEYS_QUERY_KEY });
      onAbandon();
    }
    onDone();
  };

  const keepOpen = (event: Event) => {
    if (locked) {
      event.preventDefault();
    }
  };

  return (
    <DialogContent
      className="gap-4"
      data-testid="mcp-key-create-dialog"
      onEscapeKeyDown={keepOpen}
      onInteractOutside={keepOpen}
    >
      <div className="flex flex-col gap-2 px-6 pt-6">
        <DialogTitle>{t(createdKey ? "settings.mcp.keys.created.title" : "settings.mcp.keys.form.title")}</DialogTitle>
        <DialogDescription>
          {t(createdKey ? "settings.mcp.keys.created.warning" : "settings.mcp.keys.form.description")}
        </DialogDescription>
      </div>
      {createdKey ? (
        <div className="flex flex-col gap-3 px-6 pb-6" data-testid="mcp-key-created">
          <div className="flex gap-2">
            <Input
              readOnly
              value={createdKey}
              aria-label={t("settings.mcp.keys.created.label")}
              data-testid="mcp-key-created-value"
              className="font-mono"
              {...USER_CONTENT}
            />
            <CopyButton value={createdKey} testId="mcp-key-created-copy" />
          </div>
          <div className="flex justify-end pt-2">
            <Button type="button" onClick={onDone} data-testid="mcp-key-created-done">
              {t("settings.mcp.done")}
            </Button>
          </div>
        </div>
      ) : (
        <form noValidate onSubmit={submit} className="flex flex-col gap-4 px-6 pb-6">
          <FieldShell testId="mcp-key-name" label={t("settings.mcp.keys.form.name")} error={nameError}>
            {(control) => (
              <Input
                {...control}
                data-testid="mcp-key-name"
                autoComplete="off"
                maxLength={MAX_MCP_KEY_NAME_CHARS}
                value={name}
                onChange={(event) => setName(event.target.value)}
              />
            )}
          </FieldShell>
          <FieldShell testId="mcp-key-expiry" label={t("settings.mcp.keys.form.expiry")}>
            {(control) => (
              <Select value={days} onValueChange={setDays}>
                <SelectTrigger {...control} className="w-full" data-testid="mcp-key-expiry">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent position="popper">
                  {MCP_KEY_LIFETIMES.map((lifetime) => (
                    <SelectItem key={lifetime} value={String(lifetime)} data-testid={`mcp-key-expiry-${lifetime}`}>
                      {t("settings.mcp.keys.form.days", { days: lifetime })}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            )}
          </FieldShell>
          <FieldShell
            testId="mcp-key-password"
            label={t("settings.mcp.keys.form.password")}
            hint={t("settings.mcp.keys.form.passwordHint")}
            error={passwordError}
          >
            {(control) => (
              <Input
                {...control}
                type="password"
                autoComplete="current-password"
                data-testid="mcp-key-password"
                value={password}
                onChange={(event) => setPassword(event.target.value)}
              />
            )}
          </FieldShell>
          {general ? <ErrorText testId="mcp-key-form-error">{general}</ErrorText> : null}
          <div className="flex justify-end gap-2 pt-2">
            <Button type="button" variant="outline" onClick={cancel} data-testid="mcp-key-create-cancel">
              {t(mutation.isPending ? "settings.mcp.close" : "settings.mcp.cancel")}
            </Button>
            <Button
              type="submit"
              disabled={mutation.isPending || name.trim() === "" || password === ""}
              data-testid="mcp-key-create-submit"
            >
              {t(mutation.isPending ? "settings.mcp.keys.form.creating" : "settings.mcp.keys.form.create")}
            </Button>
          </div>
        </form>
      )}
    </DialogContent>
  );
}
