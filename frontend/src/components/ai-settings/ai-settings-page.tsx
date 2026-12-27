import { useEffect, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import type { ParseKeys } from "i18next";
import { CircleAlert, CircleCheck, Info, Trash2 } from "lucide-react";
import { Controller, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FieldShell } from "@/components/forms/field-shell";
import { USER_CONTENT } from "@/components/jobs/user-content";
import { RemoveConfigurationDialog } from "@/components/settings/remove-configuration-dialog";
import { SaveNoticeMessage } from "@/components/settings/save-notice";
import { useErrorText, useFormatDateTime } from "@/components/settings/settings-fields";
import { useVersionedForm } from "@/components/settings/use-versioned-form";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { isApiError } from "@/lib/api-client";
import { FORBIDDEN_TYPE } from "@/lib/business-units";
import {
  ENCRYPTION_NOT_CONFIGURED_TYPE,
  endpointChanges,
  formValuesOf,
  type KeyRule,
  keyRule,
  LLM_CREDENTIALS_FIELDS,
  LLM_CREDENTIALS_QUERY_KEY,
  LLM_PROVIDERS,
  type LlmCredentials,
  type LlmCredentialsFormValues,
  llmCredentialsQueryOptions,
  MAX_API_KEY_CHARS,
  MAX_BASE_URL_CHARS,
  MAX_MODEL_CHARS,
  putBody,
  saveLlmCredentials,
} from "@/lib/llm-credentials";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { FALLBACK_FIELD_ERROR_KEY, fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";
import { settingsSave, submission } from "@/lib/settings-save";
import { isOutdatedSave, isSaveOutcomeUnknown } from "@/lib/versioned-save";

import { aiSettingsSchema } from "./ai-settings-schema";

/** The message the API's `api_key.required` code shows, also when the page finds it first. */
const KEY_REQUIRED_KEY = "errors.fields.api_key.required" satisfies ParseKeys;

/** What the page says last: a save or a removal that worked. */
type Outcome = "saved" | "removed" | null;

/**
 * `/settings/ai` (spec §11 S9b): the organization's LLM provider, base URL, models, and whether a
 * key is stored, with save and remove. The key field is write-only: it starts empty, is never
 * filled from the API, and is emptied after every save. Needs `llm_credentials.manage`.
 */
export function AiSettingsPage() {
  const { t } = useTranslation();
  const credentials = useQuery(llmCredentialsQueryOptions());
  const [outcome, setOutcome] = useState<Outcome>(null);

  return (
    <div data-testid="page-settings-ai" className="flex flex-col">
      <PageHeader title={t("nav.settingsAi")} description={t("settings.ai.description")} />
      {credentials.isPending ? <QueryLoading testId="ai-settings-loading" label={t("settings.ai.loading")} /> : null}
      {credentials.isError && credentials.data === undefined ? (
        <QueryError
          error={credentials.error}
          testId="ai-settings-error"
          message={t("settings.ai.loadFailed")}
          retryLabel={t("settings.ai.retry")}
          onRetry={() => void credentials.refetch()}
        />
      ) : null}
      {credentials.data !== undefined ? (
        <div className="flex max-w-3xl flex-col gap-6">
          <StatusCard stored={credentials.data} outcome={outcome} />
          <AiSettingsForm stored={credentials.data} onOutcome={setOutcome} />
        </div>
      ) : null}
    </div>
  );
}

/** Whether a configuration and a key are stored, and when it was last saved. Never the key. */
function StatusCard({ stored, outcome }: { stored: LlmCredentials | null; outcome: Outcome }) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const keySet = stored?.api_key_set ?? false;

  return (
    <section
      data-testid="ai-settings-status"
      data-configured={stored !== null}
      aria-labelledby="ai-settings-status-title"
      className="bg-card flex flex-col gap-4 rounded-md border p-4"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 id="ai-settings-status-title" className="font-display text-card-foreground text-base font-semibold">
          {t("settings.ai.status.title")}
        </h2>
        {outcome ? (
          <p role="status" data-testid="ai-settings-outcome" className="flex items-center gap-2 text-sm">
            <CircleCheck size={16} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground shrink-0" />
            {outcome === "saved" ? t("settings.ai.status.saved") : t("settings.ai.status.removed")}
          </p>
        ) : null}
      </div>
      <dl className="grid gap-4 sm:grid-cols-3">
        <div className="flex flex-col gap-1">
          <dt className="text-muted-foreground text-xs">{t("settings.ai.status.configuration")}</dt>
          <dd className="text-card-foreground text-sm" data-testid="ai-settings-configured">
            {stored ? t("settings.ai.status.configured") : t("settings.ai.status.notConfigured")}
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="text-muted-foreground text-xs">{t("settings.ai.status.apiKey")}</dt>
          <dd className="text-sm">
            <Badge
              variant={keySet ? "outline" : "secondary"}
              className="font-normal"
              data-testid="ai-settings-key-status"
              data-key-set={keySet}
            >
              {keySet ? t("settings.ai.status.keySet") : t("settings.ai.status.keyNotSet")}
            </Badge>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="text-muted-foreground text-xs">{t("settings.ai.status.updatedAt")}</dt>
          <dd className="text-card-foreground text-sm" data-testid="ai-settings-updated-at">
            {stored ? (
              <span className="font-mono text-xs tabular-nums" {...USER_CONTENT}>
                {formatDateTime(stored.updated_at)}
              </span>
            ) : (
              <span className="text-muted-foreground">{t("settings.ai.status.never")}</span>
            )}
          </dd>
        </div>
      </dl>
      {stored ? null : (
        <p className="text-muted-foreground text-sm" data-testid="ai-settings-empty">
          {t("settings.ai.status.emptyHint")}
        </p>
      )}
    </section>
  );
}

function sameKeyEndpoint(mine: LlmCredentialsFormValues, theirs: LlmCredentialsFormValues): boolean {
  return !endpointChanges(mine, theirs);
}

/** The second line of a notice, when a key was typed. */
const SECRET_LINE = {
  changed: "keyCleared",
  changedUnread: "keyCleared",
  unconfirmed: "keyUnchecked",
  unconfirmedUnread: "keyUnchecked",
} as const;

/** The key field's hint for the current rule. */
function keyHintKey(rule: KeyRule): ParseKeys {
  if (rule.kind === "required") {
    return "settings.ai.form.apiKeyHintRequired";
  }
  switch (rule.whenEmpty) {
    case "keep":
      return "settings.ai.form.apiKeyHintKeep";
    case "remove":
      return "settings.ai.form.apiKeyHintRemove";
    case "none":
      return "settings.ai.form.apiKeyHintOptional";
  }
}

function AiSettingsForm({
  stored,
  onOutcome,
}: {
  stored: LlmCredentials | null;
  onOutcome: (outcome: Outcome) => void;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const errorText = useErrorText();
  const [removing, setRemoving] = useState(false);

  const form = useForm<LlmCredentialsFormValues>({
    resolver: zodResolver(aiSettingsSchema),
    defaultValues: formValuesOf(stored),
  });
  const { errors } = form.formState;
  const provider = form.watch("provider");
  const baseUrl = form.watch("base_url");
  const versioned = useVersionedForm({
    form,
    stored,
    queryKey: LLM_CREDENTIALS_QUERY_KEY,
    // Offline, the default network mode would pause this read and the page would stay on "Saving…".
    read: () =>
      queryClient.fetchQuery({ ...llmCredentialsQueryOptions(), staleTime: 0, networkMode: "always", retry: false }),
    valuesOf: formValuesOf,
    secret: "api_key",
    sameEndpoint: sameKeyEndpoint,
  });
  const { notice } = versioned;
  const rule = keyRule(versioned.base, { provider, base_url: baseUrl });
  const keyRequired = rule.kind === "required";

  // A "key required" message goes away once the key is optional again (the endpoint is back).
  useEffect(() => {
    if (!keyRequired && form.getFieldState("api_key").error?.type === "required") {
      form.clearErrors("api_key");
    }
  }, [keyRequired, form]);

  const mutation = useMutation({
    ...settingsSave(
      async ({ values, expected_version }: { values: LlmCredentialsFormValues; expected_version: string | null }) => {
        assertOnline();
        return saveLlmCredentials(queryClient, { ...putBody(values), expected_version });
      },
    ),
    onSuccess: (saved) => {
      // The typed key is dropped at once; the field never shows a stored key.
      versioned.adopt(saved);
      onOutcome("saved");
    },
    // The button stays busy until the configuration was read again.
    onError: async (error) => {
      await versioned.recover(error);
      if (!isApiError(error)) {
        return;
      }
      const fieldErrors = serverFieldErrors(error, LLM_CREDENTIALS_FIELDS);
      for (const { field, code } of fieldErrors) {
        form.setError(field, { type: "server", message: fieldErrorKey(i18n, code) });
      }
      const [first] = fieldErrors;
      if (first) {
        form.setFocus(first.field);
      }
    },
  });

  /** A message for a failure that no field shows. */
  const generalError = (() => {
    if (!mutation.isError) {
      return null;
    }
    const error = mutation.error;
    if (isNotSent(error)) {
      return t("errors.notSent");
    }
    if (isOutdatedSave(error) || isSaveOutcomeUnknown(error)) {
      return null;
    }
    if (!isApiError(error)) {
      return t("settings.ai.errors.failed");
    }
    if (serverFieldErrors(error, LLM_CREDENTIALS_FIELDS).length > 0) {
      return null;
    }
    if (error.type === ENCRYPTION_NOT_CONFIGURED_TYPE) {
      return t("settings.ai.errors.encryptionNotConfigured");
    }
    if (error.type === FORBIDDEN_TYPE || error.status === 403) {
      return t("settings.ai.errors.forbidden");
    }
    if (error.status === 422) {
      return t(FALLBACK_FIELD_ERROR_KEY);
    }
    return t("settings.ai.errors.failed");
  })();

  const onSubmit = form.handleSubmit((values) => {
    onOutcome(null);
    versioned.clearNotice();
    if (rule.kind === "required" && values.api_key.trim() === "") {
      form.setError("api_key", { type: "required", message: KEY_REQUIRED_KEY });
      form.setFocus("api_key");
      return;
    }
    mutation.mutate(submission({ values, expected_version: versioned.expectedVersion() }));
  });

  const onRemoved = () => {
    setRemoving(false);
    mutation.reset();
    versioned.clearNotice();
    versioned.adopt(null);
    onOutcome("removed");
  };

  return (
    <section aria-labelledby="ai-settings-form-title" className="bg-card flex flex-col gap-4 rounded-md border p-4">
      <h2 id="ai-settings-form-title" className="font-display text-card-foreground text-base font-semibold">
        {t("settings.ai.form.title")}
      </h2>
      <form noValidate onSubmit={onSubmit} data-testid="ai-settings-form" className="flex flex-col gap-4">
        <div className="grid gap-4 sm:grid-cols-2">
          <FieldShell
            testId="provider"
            label={t("settings.ai.form.provider")}
            error={errorText(errors.provider?.message)}
          >
            {(control) => (
              <Controller
                control={form.control}
                name="provider"
                render={({ field }) => (
                  <Select value={field.value} onValueChange={(value) => field.onChange(value)}>
                    <SelectTrigger {...control} ref={field.ref} className="w-full" data-testid="field-provider">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent position="popper" data-testid="provider-options">
                      {LLM_PROVIDERS.map((option) => (
                        <SelectItem key={option} value={option} data-testid={`provider-option-${option}`}>
                          {t(`settings.ai.providers.${option}`)}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )}
              />
            )}
          </FieldShell>

          <FieldShell
            testId="base-url"
            label={t("settings.ai.form.baseUrl")}
            hint={t("settings.ai.form.baseUrlHint")}
            error={errorText(errors.base_url?.message)}
          >
            {(control) => (
              <Input
                {...control}
                type="url"
                inputMode="url"
                data-testid="field-base-url"
                autoComplete="off"
                spellCheck={false}
                maxLength={MAX_BASE_URL_CHARS}
                placeholder={t("settings.ai.form.baseUrlPlaceholder")}
                className="font-mono"
                {...form.register("base_url")}
              />
            )}
          </FieldShell>

          <FieldShell testId="model" label={t("settings.ai.form.model")} error={errorText(errors.model?.message)}>
            {(control) => (
              <Input
                {...control}
                data-testid="field-model"
                autoComplete="off"
                spellCheck={false}
                maxLength={MAX_MODEL_CHARS}
                className="font-mono"
                {...form.register("model")}
              />
            )}
          </FieldShell>

          <FieldShell
            testId="embedding-model"
            label={t("settings.ai.form.embeddingModel")}
            hint={t(
              provider === "anthropic"
                ? "settings.ai.form.embeddingModelHintAnthropic"
                : "settings.ai.form.embeddingModelHint",
            )}
            error={errorText(errors.embedding_model?.message)}
          >
            {(control) => (
              <Input
                {...control}
                data-testid="field-embedding-model"
                autoComplete="off"
                spellCheck={false}
                maxLength={MAX_MODEL_CHARS}
                className="font-mono"
                {...form.register("embedding_model")}
              />
            )}
          </FieldShell>
        </div>

        {rule.kind === "required" && rule.endpointChanged ? (
          <p
            data-testid="ai-settings-endpoint-notice"
            className="bg-secondary text-secondary-foreground flex items-start gap-2 rounded-md border p-3 text-sm"
          >
            <Info size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {t("settings.ai.form.endpointChanged")}
          </p>
        ) : null}

        <FieldShell
          testId="api-key"
          label={rule.kind === "required" ? t("settings.ai.form.apiKeyRequired") : t("settings.ai.form.apiKey")}
          hint={t(keyHintKey(rule))}
          error={errorText(errors.api_key?.message)}
        >
          {(control) => (
            <Input
              {...control}
              // Write-only: a password field that starts empty and is never filled from the API.
              type="password"
              data-testid="field-api-key"
              data-key-required={rule.kind === "required"}
              aria-required={rule.kind === "required"}
              autoComplete="new-password"
              spellCheck={false}
              maxLength={MAX_API_KEY_CHARS}
              className="font-mono"
              {...form.register("api_key")}
            />
          )}
        </FieldShell>

        {notice ? (
          <SaveNoticeMessage
            testId="ai-settings-save-notice"
            kind={notice.kind}
            lines={[
              t(`settings.ai.notice.${notice.kind}`),
              ...(notice.secretTyped ? [t(`settings.ai.notice.${SECRET_LINE[notice.kind]}`)] : []),
            ]}
          />
        ) : null}

        {generalError ? (
          <p
            role="alert"
            data-testid="ai-settings-form-error"
            className="text-destructive flex items-start gap-2 text-sm font-medium"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {generalError}
          </p>
        ) : null}

        <div className="flex flex-wrap items-center justify-between gap-2 pt-2">
          {stored ? (
            <Button type="button" variant="outline" onClick={() => setRemoving(true)} data-testid="ai-settings-remove">
              <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("settings.ai.remove.action")}
            </Button>
          ) : (
            <span />
          )}
          <Button type="submit" disabled={mutation.isPending} data-testid="ai-settings-save">
            {mutation.isPending ? t("settings.ai.form.saving") : t("settings.ai.form.save")}
          </Button>
        </div>
      </form>
      <RemoveConfigurationDialog
        section="ai"
        open={removing}
        onClose={() => setRemoving(false)}
        onRemoved={onRemoved}
      />
    </section>
  );
}
