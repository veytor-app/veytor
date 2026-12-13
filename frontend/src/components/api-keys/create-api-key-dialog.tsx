import { useState } from "react";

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
  type ApiKeyFormValues,
  CREATE_API_KEY_ROLES,
  type CreateApiKeyRole,
  createApiKey,
  createApiKeyBody,
  isUnitApiKeyRole,
  MAX_NAME_CHARS,
} from "@/lib/api-keys";
import { isTranslationKey } from "@/lib/i18n";
import { FALLBACK_FIELD_ERROR_KEY, fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";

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
 * this component's state, never in the query cache, browser storage, a URL, or a log, and it is
 * gone when the dialog closes.
 */
export function CreateApiKeyDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {/* Remount for each opening, so a revealed key never survives into the next create. */}
      {open ? <CreateApiKeyForm key="create" onDone={() => onOpenChange(false)} /> : null}
    </Dialog>
  );
}

function CreateApiKeyForm({ onDone }: { onDone: () => void }) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const me = useMe();
  const activeUnits = (me?.business_units ?? []).filter((unit) => !unit.archived);
  const defaultUnitId = activeUnits[0]?.id ?? "";
  const [createdKey, setCreatedKey] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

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
    mutationFn: (values: ApiKeyFormValues) => createApiKey(queryClient, createApiKeyBody(values)),
    onSuccess: (created) => {
      setCreatedKey(created.key);
      // The mutation's own state must not keep the full key either.
      mutation.reset();
    },
    onError: (error) => {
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

  const general = (() => {
    if (!mutation.isError) {
      return null;
    }
    if (
      isApiError(mutation.error) &&
      serverFieldErrors(mutation.error, API_KEY_FIELDS, API_KEY_FIELD_ALIASES).length > 0
    ) {
      return null;
    }
    const { key, seconds } = apiKeyGeneralError(mutation.error, "create");
    return t(key, { seconds: seconds ?? 0 });
  })();

  const onSubmit = form.handleSubmit((values) => {
    setCopied(false);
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
    <DialogContent data-testid="api-key-create-dialog">
      <div className="flex flex-col gap-2 px-6 pt-6">
        <DialogTitle>
          {createdKey !== null ? t("settings.apiKeys.created.title") : t("settings.apiKeys.form.title")}
        </DialogTitle>
        <DialogDescription>
          {createdKey !== null ? t("settings.apiKeys.created.description") : t("settings.apiKeys.form.description")}
        </DialogDescription>
      </div>

      {createdKey !== null ? (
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
            <Button type="button" variant="outline" onClick={onDone} data-testid="api-key-create-cancel">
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
