import { useEffect, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import type { ParseKeys } from "i18next";
import { Check, CircleAlert, Copy } from "lucide-react";
import { Controller, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import {
  API_KEY_FIELD_ALIASES,
  API_KEY_FIELDS,
  API_KEYS_QUERY_KEY,
  type ApiKeyFormValues,
  CREATE_API_KEY_ROLES,
  type CreateApiKeyRole,
  createApiKey,
  createApiKeyBody,
  isCreateOutcomeUnknown,
  isUnitApiKeyRole,
  MAX_NAME_CHARS,
} from "@/lib/api-keys";
import { isTranslationKey } from "@/lib/i18n";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { FALLBACK_FIELD_ERROR_KEY, fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";
import { getIdentityEpoch, subscribeIdentityEpoch } from "@/lib/session";

import { apiKeyGeneralError } from "./api-key-errors";
import { type ApiKeyFormInput, apiKeySchema, emptyApiKeyForm } from "./api-key-schema";

/** The key came from the API, not from a locale bundle: the string audit skips it. */
const USER_CONTENT = { "data-user-content": "", translate: "no" } as const;

/** A role's label in the create form: the role names the Roles page already translates. */
const ROLE_LABEL_KEYS: Record<CreateApiKeyRole, ParseKeys> = {
  admin: "settings.roles.roleNames.admin",
  recruiter: "settings.roles.roleNames.recruiter",
  hiring_manager: "settings.roles.roleNames.hiring_manager",
  interviewer: "settings.roles.roleNames.interviewer",
};

/**
 * Creates a key (spec §11 S8b AC 1): name, grant, and optional expiry in `POST /v1/api-keys`. The
 * full key is shown once, in this dialog's reveal panel, with a copy button; it lives only in
 * this component's state, never in the query or mutation cache, browser storage, a URL, or a
 * log, and it is gone when the dialog closes. Dismissal is refused while the create is pending
 * (the server may already have created the key, whose only reveal is this panel) and while the
 * key is revealed, so the reveal can be lost neither to an interruption nor to an accidental
 * Escape or outside click: the dialog then closes only through Cancel (while idle) or Done.
 */
export function CreateApiKeyDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const [dismissalLocked, setDismissalLocked] = useState(false);
  const handleOpenChange = (nextOpen: boolean) => {
    if (!nextOpen && dismissalLocked) {
      return;
    }
    if (!nextOpen) {
      setDismissalLocked(false);
    }
    onOpenChange(nextOpen);
  };
  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      {/* Remount for each opening, so a revealed key never survives into the next create. */}
      {open ? (
        <CreateApiKeyForm
          key="create"
          onDone={() => {
            setDismissalLocked(false);
            onOpenChange(false);
          }}
          onDismissalLockedChange={setDismissalLocked}
        />
      ) : null}
    </Dialog>
  );
}

function CreateApiKeyForm({
  onDone,
  onDismissalLockedChange,
}: {
  onDone: () => void;
  onDismissalLockedChange: (locked: boolean) => void;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const me = useMe();
  const activeUnits = (me?.business_units ?? []).filter((unit) => !unit.archived);
  const defaultUnitId = activeUnits[0]?.id ?? "";
  const [createdKey, setCreatedKey] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  // The signed-in identity this form was opened for. When the session moves to another account
  // (changed in a second tab), the form closes at once, which drops the reveal and the
  // unknown-outcome state, and a create that resolves afterwards is discarded.
  const openedFor = useRef(getIdentityEpoch());
  const onDoneRef = useRef(onDone);
  useEffect(() => {
    onDoneRef.current = onDone;
  });
  useEffect(
    () =>
      subscribeIdentityEpoch(() => {
        if (getIdentityEpoch() !== openedFor.current) {
          onDoneRef.current();
        }
      }),
    [],
  );

  const form = useForm<ApiKeyFormInput, unknown, ApiKeyFormValues>({
    resolver: zodResolver(apiKeySchema),
    defaultValues: emptyApiKeyForm(defaultUnitId),
  });
  const { errors } = form.formState;
  const role = form.watch("role");
  const unitRole = isUnitApiKeyRole(role);

  const errorText = (message: string | undefined): string | undefined =>
    message === undefined ? undefined : t(isTranslationKey(i18n, message) ? message : FALLBACK_FIELD_ERROR_KEY);

  const mutation = useMutation({
    // The key is handed to this component's state inside the mutation function and the mutation
    // resolves with nothing, so the full key never enters the mutation cache; `gcTime: 0` also
    // drops the (key-free) mutation entry as soon as this form unmounts.
    mutationFn: async (values: ApiKeyFormValues) => {
      assertOnline();
      return createApiKey(queryClient, createApiKeyBody(values), (key) => {
        if (getIdentityEpoch() !== openedFor.current) {
          return;
        }
        setCreatedKey(key);
        onDismissalLockedChange(true);
      });
    },
    gcTime: 0,
    onError: (error) => {
      onDismissalLockedChange(false);
      if (!isApiError(error)) {
        return;
      }
      const fieldErrors = serverFieldErrors(error, API_KEY_FIELDS, API_KEY_FIELD_ALIASES);
      for (const { field, code } of fieldErrors) {
        form.setError(field, { type: "server", message: fieldErrorKey(i18n, code) });
      }
      const [first] = fieldErrors;
      if (first) {
        form.setFocus(first.field);
      }
    },
  });

  const outcomeUnknown = mutation.isError && isCreateOutcomeUnknown(mutation.error);

  // The refresh the failed create started may have finished before the server committed the key.
  // So the list is read again whenever the recovery state ends (Back, Close, Escape, unmount) and
  // on request while it is open; the attempt stays unresolved until the admin has seen a fresh list.
  const [refreshing, setRefreshing] = useState(false);
  const refreshList = async () => {
    setRefreshing(true);
    try {
      await queryClient.invalidateQueries({ queryKey: API_KEYS_QUERY_KEY });
    } catch {
      // A failed refresh is recorded on the list query's own state.
    } finally {
      setRefreshing(false);
    }
  };
  useEffect(() => {
    if (!outcomeUnknown) {
      return;
    }
    return () => {
      void queryClient.invalidateQueries({ queryKey: API_KEYS_QUERY_KEY }).catch(() => undefined);
    };
  }, [outcomeUnknown, queryClient]);

  const general = (() => {
    if (!mutation.isError || outcomeUnknown) {
      return null;
    }
    if (
      isApiError(mutation.error) &&
      serverFieldErrors(mutation.error, API_KEY_FIELDS, API_KEY_FIELD_ALIASES).length > 0
    ) {
      return null;
    }
    if (isNotSent(mutation.error)) {
      return t("errors.notSent");
    }
    const { key, seconds } = apiKeyGeneralError(mutation.error, "create");
    return t(key, { seconds: seconds ?? 0 });
  })();

  // Refused while the create is pending and while the one-time key is on screen. The wrapper
  // keeps the same lock for its own `onOpenChange`; it is raised synchronously at submit and
  // at reveal, and released on error or by the explicit Cancel/Done actions.
  const dismissalLocked = mutation.isPending || createdKey !== null;

  const onSubmit = form.handleSubmit((values) => {
    setCopied(false);
    onDismissalLockedChange(true);
    mutation.mutate(values);
  });

  const copyKey = async () => {
    if (createdKey === null) {
      return;
    }
    try {
      await navigator.clipboard.writeText(createdKey);
      setCopied(true);
    } catch {
      // The read-only field stays selectable, so the key can still be copied by hand.
    }
  };

  return (
    <DialogContent
      data-testid="api-key-create-dialog"
      className="gap-4"
      onEscapeKeyDown={(event) => {
        if (dismissalLocked) {
          event.preventDefault();
        }
      }}
      onPointerDownOutside={(event) => {
        if (dismissalLocked) {
          event.preventDefault();
        }
      }}
      onInteractOutside={(event) => {
        if (dismissalLocked) {
          event.preventDefault();
        }
      }}
    >
      <div className="flex flex-col gap-2 px-6 pt-6">
        <DialogTitle>
          {outcomeUnknown
            ? t("settings.apiKeys.unknownOutcome.title")
            : createdKey !== null
              ? t("settings.apiKeys.created.title")
              : t("settings.apiKeys.form.title")}
        </DialogTitle>
        <DialogDescription>
          {outcomeUnknown
            ? t("settings.apiKeys.unknownOutcome.description")
            : createdKey !== null
              ? t("settings.apiKeys.created.description")
              : t("settings.apiKeys.form.description")}
        </DialogDescription>
      </div>

      {outcomeUnknown ? (
        <div className="flex flex-col gap-3 px-6 pb-6" data-testid="api-key-unknown-outcome">
          <p role="alert" className="text-destructive flex items-start gap-2 text-sm font-medium">
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {t("settings.apiKeys.unknownOutcome.message")}
          </p>
          <div className="flex justify-end gap-2 pt-2">
            <Button
              type="button"
              variant="outline"
              disabled={refreshing}
              onClick={() => void refreshList()}
              data-testid="api-key-unknown-refresh"
            >
              {refreshing
                ? t("settings.apiKeys.unknownOutcome.refreshing")
                : t("settings.apiKeys.unknownOutcome.refresh")}
            </Button>
            <Button type="button" variant="outline" onClick={() => mutation.reset()} data-testid="api-key-unknown-back">
              {t("settings.apiKeys.unknownOutcome.back")}
            </Button>
            <Button type="button" onClick={onDone} data-testid="api-key-unknown-close">
              {t("settings.apiKeys.unknownOutcome.close")}
            </Button>
          </div>
        </div>
      ) : createdKey !== null ? (
        <div className="flex flex-col gap-3 px-6 pb-6" data-testid="api-key-created">
          <div className="flex flex-col gap-2">
            <Label htmlFor="api-key-created-value">{t("settings.apiKeys.created.apiKey")}</Label>
            <div className="flex gap-2">
              <Input
                id="api-key-created-value"
                readOnly
                value={createdKey}
                data-testid="api-key-created-value"
                className="font-mono"
                {...USER_CONTENT}
              />
              <Button type="button" variant="outline" onClick={() => void copyKey()} data-testid="api-key-created-copy">
                {copied ? (
                  <Check size={16} strokeWidth={1.75} aria-hidden="true" />
                ) : (
                  <Copy size={16} strokeWidth={1.75} aria-hidden="true" />
                )}
                {copied ? t("settings.apiKeys.created.copied") : t("settings.apiKeys.created.copy")}
              </Button>
            </div>
          </div>
          <div className="flex justify-end pt-2">
            <Button type="button" onClick={onDone} data-testid="api-key-created-done">
              {t("settings.apiKeys.created.done")}
            </Button>
          </div>
        </div>
      ) : (
        <form
          noValidate
          onSubmit={onSubmit}
          data-testid="api-key-create-form"
          className="flex flex-col gap-4 px-6 pb-6"
        >
          <FieldShell testId="name" label={t("settings.apiKeys.form.name")} error={errorText(errors.name?.message)}>
            {(control) => (
              <Input
                {...control}
                data-testid="field-name"
                autoComplete="off"
                spellCheck={false}
                maxLength={MAX_NAME_CHARS}
                {...form.register("name")}
              />
            )}
          </FieldShell>

          <FieldShell
            testId="role"
            label={t("settings.apiKeys.form.role")}
            hint={t(unitRole ? "settings.apiKeys.form.roleHintUnit" : "settings.apiKeys.form.roleHintAdmin")}
            error={errorText(errors.role?.message)}
          >
            {(control) => (
              <Controller
                control={form.control}
                name="role"
                render={({ field }) => (
                  <Select
                    value={field.value}
                    onValueChange={(value) => {
                      field.onChange(value);
                      if (value !== "admin" && form.getValues("business_unit_id") === "") {
                        form.setValue("business_unit_id", defaultUnitId);
                      }
                    }}
                  >
                    <SelectTrigger {...control} ref={field.ref} className="w-full" data-testid="field-role">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent position="popper" data-testid="role-options">
                      {CREATE_API_KEY_ROLES.map((option) => (
                        <SelectItem key={option} value={option} data-testid={`role-option-${option}`}>
                          {t(ROLE_LABEL_KEYS[option])}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )}
              />
            )}
          </FieldShell>

          {unitRole ? (
            activeUnits.length > 0 ? (
              <FieldShell
                testId="business-unit"
                label={t("settings.apiKeys.form.businessUnit")}
                error={errorText(errors.business_unit_id?.message)}
              >
                {(control) => (
                  <Controller
                    control={form.control}
                    name="business_unit_id"
                    render={({ field }) => (
                      <Select value={field.value} onValueChange={(value) => field.onChange(value)}>
                        <SelectTrigger
                          {...control}
                          ref={field.ref}
                          className="w-full"
                          data-testid="field-business-unit"
                        >
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent position="popper" data-testid="business-unit-options">
                          {activeUnits.map((unit) => (
                            <SelectItem key={unit.id} value={unit.id} data-testid={`business-unit-option-${unit.id}`}>
                              <span {...USER_CONTENT}>{unit.name}</span>
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                    )}
                  />
                )}
              </FieldShell>
            ) : (
              <p className="text-muted-foreground text-sm" data-testid="api-key-form-no-units">
                {t("settings.apiKeys.form.noUnits")}
              </p>
            )
          ) : null}

          <FieldShell
            testId="expires-at"
            label={t("settings.apiKeys.form.expiresAt")}
            hint={t("settings.apiKeys.form.expiresHint")}
            error={errorText(errors.expires_at?.message)}
          >
            {(control) => (
              <Input
                {...control}
                type="datetime-local"
                data-testid="field-expires-at"
                className="font-mono"
                {...form.register("expires_at")}
              />
            )}
          </FieldShell>

          {general ? (
            <p
              role="alert"
              data-testid="api-key-form-error"
              className="text-destructive flex items-start gap-2 text-sm font-medium"
            >
              <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
              {general}
            </p>
          ) : null}

          <div className="flex justify-end gap-2 pt-2">
            <Button
              type="button"
              variant="outline"
              disabled={mutation.isPending}
              onClick={onDone}
              data-testid="api-key-create-cancel"
            >
              {t("settings.apiKeys.form.cancel")}
            </Button>
            <Button type="submit" disabled={mutation.isPending} data-testid="api-key-create-submit">
              {mutation.isPending ? t("settings.apiKeys.form.creating") : t("settings.apiKeys.form.create")}
            </Button>
          </div>
        </form>
      )}
    </DialogContent>
  );
}
