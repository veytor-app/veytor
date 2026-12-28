import { type FormEvent, useEffect, useRef, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { zodResolver } from "@hookform/resolvers/zod";
import type { ParseKeys } from "i18next";
import { CircleAlert, CircleCheck, Copy, Info, Plus, Trash2, X } from "lucide-react";
import { useForm } from "react-hook-form";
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
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { useMe } from "@/lib/access";
import { isApiError } from "@/lib/api-client";
import { FORBIDDEN_TYPE } from "@/lib/business-units";
import { hasEnterpriseModule } from "@/lib/license";
import { ENCRYPTION_NOT_CONFIGURED_TYPE } from "@/lib/llm-credentials";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { FALLBACK_FIELD_ERROR_KEY, fieldErrorKey, serverFieldErrors } from "@/lib/server-errors";
import { settingsSave, submission } from "@/lib/settings-save";
import {
  formValuesOf,
  isValidDomain,
  MAX_ALLOWED_DOMAINS,
  MAX_CLIENT_ID_CHARS,
  MAX_CLIENT_SECRET_CHARS,
  MAX_ISSUER_CHARS,
  normalizeDomain,
  putBody,
  SSO_CONFIGURATION_QUERY_KEY,
  SSO_FIELDS,
  type SsoConfiguration,
  type SsoFormValues,
  saveSsoConfiguration,
  secretRule,
  ssoConfigurationQueryOptions,
} from "@/lib/sso";
import { isOutdatedSave, isSaveOutcomeUnknown } from "@/lib/versioned-save";

import { ssoSettingsSchema } from "./sso-settings-schema";

const SECRET_REQUIRED_KEY = "errors.fields.client_secret.required" satisfies ParseKeys;

/** What the page says last: a save or a removal that worked. */
type Outcome = "saved" | "removed" | null;

/**
 * `/settings/sso` (spec §9.2, §11 S11b): the organization's OpenID Connect provider with save and
 * remove. The secret field is write-only: it starts empty, is never filled from the API, and is
 * emptied after every save. Needs `sso.manage` and the `sso_saml` license module; without it the page
 * shows a notice and never calls the configuration API.
 */
export function SsoSettingsPage() {
  const { t } = useTranslation();
  const me = useMe();

  return (
    <div data-testid="page-settings-sso" className="flex flex-col">
      <PageHeader title={t("nav.settingsSso")} description={t("settings.sso.description")} />
      {hasEnterpriseModule(me, "sso_saml") ? <SsoConfigurationPanel /> : <EnterpriseNotice />}
    </div>
  );
}

function EnterpriseNotice() {
  const { t } = useTranslation();
  return (
    <section
      data-testid="sso-enterprise-notice"
      aria-labelledby="sso-enterprise-notice-title"
      className="bg-card flex max-w-3xl items-start gap-3 shadow-card rounded-xl border p-5"
    >
      <Info size={18} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground mt-0.5 shrink-0" />
      <div className="flex flex-col gap-1">
        <h2 id="sso-enterprise-notice-title" className="font-display text-card-foreground text-xl font-bold">
          {t("settings.sso.enterprise.title")}
        </h2>
        <p className="text-muted-foreground text-sm">{t("settings.sso.enterprise.description")}</p>
      </div>
    </section>
  );
}

function SsoConfigurationPanel() {
  const { t } = useTranslation();
  const configuration = useQuery(ssoConfigurationQueryOptions());
  const [outcome, setOutcome] = useState<Outcome>(null);

  return (
    <>
      {configuration.isPending ? <QueryLoading testId="sso-loading" label={t("settings.sso.loading")} /> : null}
      {configuration.isError && configuration.data === undefined ? (
        <QueryError
          error={configuration.error}
          testId="sso-error"
          message={t("settings.sso.loadFailed")}
          retryLabel={t("settings.sso.retry")}
          onRetry={() => void configuration.refetch()}
        />
      ) : null}
      {configuration.data !== undefined ? (
        <div className="flex max-w-3xl flex-col gap-6">
          <StatusCard stored={configuration.data} outcome={outcome} />
          <SsoSettingsForm stored={configuration.data} onOutcome={setOutcome} />
        </div>
      ) : null}
    </>
  );
}

/** Whether a provider and a secret are stored, whether sign-in is on, and when it was saved. Never the secret. */
function StatusCard({ stored, outcome }: { stored: SsoConfiguration | null; outcome: Outcome }) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const secretSet = stored?.client_secret_set ?? false;

  return (
    <section
      data-testid="sso-status"
      data-configured={stored !== null}
      aria-labelledby="sso-status-title"
      className="bg-card flex flex-col gap-4 shadow-card rounded-xl border p-5"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 id="sso-status-title" className="font-display text-card-foreground text-xl font-bold">
          {t("settings.sso.status.title")}
        </h2>
        {outcome ? (
          <p role="status" data-testid="sso-outcome" className="flex items-center gap-2 text-sm">
            <CircleCheck size={16} strokeWidth={1.75} aria-hidden="true" className="text-muted-foreground shrink-0" />
            {outcome === "saved" ? t("settings.sso.status.saved") : t("settings.sso.status.removed")}
          </p>
        ) : null}
      </div>
      <dl className="grid gap-4 sm:grid-cols-3">
        <div className="flex flex-col gap-1">
          <dt className="text-muted-foreground text-xs">{t("settings.sso.status.signIn")}</dt>
          <dd className="text-sm">
            <Badge
              variant={stored?.enabled ? "outline" : "secondary"}
              className="font-normal"
              data-testid="sso-enabled-status"
              data-enabled={stored?.enabled ?? false}
            >
              {stored?.enabled ? t("settings.sso.status.on") : t("settings.sso.status.off")}
            </Badge>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="text-muted-foreground text-xs">{t("settings.sso.status.clientSecret")}</dt>
          <dd className="text-sm">
            <Badge
              variant={secretSet ? "outline" : "secondary"}
              className="font-normal"
              data-testid="sso-secret-status"
              data-secret-set={secretSet}
            >
              {secretSet ? t("settings.sso.status.secretSet") : t("settings.sso.status.secretNotSet")}
            </Badge>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="text-muted-foreground text-xs">{t("settings.sso.status.updatedAt")}</dt>
          <dd className="text-card-foreground text-sm" data-testid="sso-updated-at">
            {stored ? (
              <span className="text-xs tabular-nums" {...USER_CONTENT}>
                {formatDateTime(stored.updated_at)}
              </span>
            ) : (
              <span className="text-muted-foreground">{t("settings.sso.status.never")}</span>
            )}
          </dd>
        </div>
      </dl>
      {stored ? null : (
        <p className="text-muted-foreground text-sm" data-testid="sso-empty">
          {t("settings.sso.status.emptyHint")}
        </p>
      )}
    </section>
  );
}

function sameProviderClient(mine: SsoFormValues, theirs: SsoFormValues): boolean {
  return mine.issuer.trim() === theirs.issuer && mine.client_id === theirs.client_id;
}

/** The second line of a notice, when a secret was typed. */
const SECRET_LINE = {
  changed: "secretCleared",
  changedUnread: "secretCleared",
  unconfirmed: "secretUnchecked",
  unconfirmedUnread: "secretUnchecked",
} as const;

/** The `/allowed_email_domains/<index>` items of a validation answer: which entries the API refused. */
function refusedDomainIndexes(error: unknown): number[] {
  if (!isApiError(error)) {
    return [];
  }
  return (error.errors ?? []).flatMap(({ pointer }) => {
    const match = /^\/allowed_email_domains\/(\d+)$/.exec(pointer);
    return match?.[1] ? [Number(match[1])] : [];
  });
}

function RedirectUri({ value }: { value: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
      clearTimeout(timer.current);
      timer.current = setTimeout(() => setCopied(false), 2000);
    } catch {
      setCopied(false);
    }
  };

  return (
    <div className="flex flex-col gap-2">
      <Label htmlFor="sso-redirect-uri">{t("settings.sso.form.redirectUri")}</Label>
      <div className="flex items-center gap-2">
        <Input
          id="sso-redirect-uri"
          readOnly
          value={value}
          data-testid="sso-redirect-uri"
          className="font-mono"
          aria-describedby="sso-redirect-uri-hint"
          {...USER_CONTENT}
        />
        <Button type="button" variant="outline" onClick={() => void copy()} data-testid="sso-copy-redirect-uri">
          <Copy size={16} strokeWidth={1.75} aria-hidden="true" />
          {copied ? t("settings.sso.form.copied") : t("settings.sso.form.copy")}
        </Button>
      </div>
      <p id="sso-redirect-uri-hint" className="text-muted-foreground text-xs">
        {t("settings.sso.form.redirectUriHint")}
      </p>
    </div>
  );
}

function SsoSettingsForm({
  stored,
  onOutcome,
}: {
  stored: SsoConfiguration | null;
  onOutcome: (outcome: Outcome) => void;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const errorText = useErrorText();
  const [removing, setRemoving] = useState(false);
  const [draft, setDraft] = useState("");
  const [draftError, setDraftError] = useState<ParseKeys | null>(null);
  const [refusedDomains, setRefusedDomains] = useState<string[]>([]);

  const form = useForm<SsoFormValues>({
    resolver: zodResolver(ssoSettingsSchema),
    defaultValues: formValuesOf(stored),
  });
  const { errors } = form.formState;
  const issuer = form.watch("issuer");
  const clientId = form.watch("client_id");
  const domains = form.watch("allowed_email_domains");
  const enabled = form.watch("enabled");
  const versioned = useVersionedForm({
    form,
    stored,
    queryKey: SSO_CONFIGURATION_QUERY_KEY,
    // Offline, the default network mode would pause this read and the page would stay on "Saving…".
    read: () =>
      queryClient.fetchQuery({ ...ssoConfigurationQueryOptions(), staleTime: 0, networkMode: "always", retry: false }),
    valuesOf: formValuesOf,
    secret: "client_secret",
    sameEndpoint: sameProviderClient,
    openOutsideForm: draft.trim() !== "",
  });
  const { notice } = versioned;
  const rule = secretRule(versioned.base, { issuer, client_id: clientId });
  const secretRequired = rule.kind === "required";

  // A "secret required" message goes away once the secret is optional again.
  useEffect(() => {
    if (!secretRequired && form.getFieldState("client_secret").error?.type === "required") {
      form.clearErrors("client_secret");
    }
  }, [secretRequired, form]);

  const mutation = useMutation({
    ...settingsSave(
      async ({ values, expected_version }: { values: SsoFormValues; expected_version: string | null }) => {
        assertOnline();
        return saveSsoConfiguration(queryClient, { ...putBody(values), expected_version });
      },
    ),
    onMutate: () => [...form.getValues("allowed_email_domains")],
    onSuccess: (saved) => {
      // The typed secret is dropped at once; the field never shows a stored secret.
      versioned.adopt(saved);
      setRefusedDomains([]);
      onOutcome("saved");
    },
    // The button stays busy until the configuration was read again.
    onError: async (error, _input, domains) => {
      await versioned.recover(error);
      if (!isApiError(error)) {
        return;
      }
      const fieldErrors = serverFieldErrors(error, SSO_FIELDS);
      for (const { field, code } of fieldErrors) {
        form.setError(field, { type: "server", message: fieldErrorKey(i18n, code) });
      }
      setRefusedDomains(refusedDomainIndexes(error).flatMap((index) => domains?.[index] ?? []));
      const [first] = fieldErrors;
      if (first && first.field !== "allowed_email_domains") {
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
      return t("settings.sso.errors.failed");
    }
    if (serverFieldErrors(error, SSO_FIELDS).length > 0 || refusedDomainIndexes(error).length > 0) {
      return null;
    }
    if (error.type === ENCRYPTION_NOT_CONFIGURED_TYPE) {
      return t("settings.sso.errors.encryptionNotConfigured");
    }
    if (error.type === FORBIDDEN_TYPE || error.status === 403) {
      return t("settings.sso.errors.forbidden");
    }
    if (error.status === 422) {
      return t(FALLBACK_FIELD_ERROR_KEY);
    }
    return t("settings.sso.errors.failed");
  })();

  const setDomains = (next: string[]) => {
    form.setValue("allowed_email_domains", next, { shouldDirty: true });
    form.clearErrors("allowed_email_domains");
    setRefusedDomains([]);
  };

  /**
   * Moves the typed domain into the list. Returns `false` when the typed text is not a domain (the
   * field says so), so a submit never drops what the owner typed without a word.
   */
  const commitDraft = (): boolean => {
    const domain = normalizeDomain(draft);
    if (domain === "") {
      return true;
    }
    if (!isValidDomain(domain)) {
      setDraftError("errors.fields.allowed_email_domains.invalid");
      return false;
    }
    if (domains.length >= MAX_ALLOWED_DOMAINS && !domains.includes(domain)) {
      setDraftError("errors.fields.allowed_email_domains.too_many");
      return false;
    }
    setDraftError(null);
    setDraft("");
    if (!domains.includes(domain)) {
      setDomains([...domains, domain]);
    }
    return true;
  };

  const submit = form.handleSubmit((values) => {
    onOutcome(null);
    versioned.clearNotice();
    if (rule.kind === "required" && values.client_secret === "") {
      form.setError("client_secret", { type: "required", message: SECRET_REQUIRED_KEY });
      form.setFocus("client_secret");
      return;
    }
    mutation.mutate(submission({ values, expected_version: versioned.expectedVersion() }));
  });

  const onSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    // A domain typed but not yet added counts: the owner would otherwise lose it silently.
    if (commitDraft()) {
      void submit();
    }
  };

  const onRemoved = () => {
    setRemoving(false);
    mutation.reset();
    versioned.clearNotice();
    versioned.adopt(null);
    setDraft("");
    setRefusedDomains([]);
    onOutcome("removed");
  };

  const redirectUri = stored?.redirect_uri ?? `${window.location.origin}/v1/auth/sso/callback`;
  const domainsError = errors.allowed_email_domains?.message;

  return (
    <section aria-labelledby="sso-form-title" className="bg-card flex flex-col gap-4 shadow-card rounded-xl border p-5">
      <h2 id="sso-form-title" className="font-display text-card-foreground text-xl font-bold">
        {t("settings.sso.form.title")}
      </h2>
      <form noValidate onSubmit={onSubmit} data-testid="sso-form" className="flex flex-col gap-4">
        <RedirectUri value={redirectUri} />

        <div className="grid gap-4 sm:grid-cols-2">
          <div className="sm:col-span-2">
            <FieldShell
              testId="issuer"
              label={t("settings.sso.form.issuer")}
              hint={t("settings.sso.form.issuerHint")}
              error={errorText(errors.issuer?.message)}
            >
              {(control) => (
                <Input
                  {...control}
                  type="url"
                  inputMode="url"
                  data-testid="field-issuer"
                  autoComplete="off"
                  spellCheck={false}
                  maxLength={MAX_ISSUER_CHARS}
                  placeholder={t("settings.sso.form.issuerPlaceholder")}
                  className="font-mono"
                  {...form.register("issuer")}
                />
              )}
            </FieldShell>
          </div>

          <FieldShell
            testId="client-id"
            label={t("settings.sso.form.clientId")}
            error={errorText(errors.client_id?.message)}
          >
            {(control) => (
              <Input
                {...control}
                data-testid="field-client-id"
                autoComplete="off"
                spellCheck={false}
                maxLength={MAX_CLIENT_ID_CHARS}
                className="font-mono"
                {...form.register("client_id")}
              />
            )}
          </FieldShell>

          <FieldShell
            testId="client-secret"
            label={secretRequired ? t("settings.sso.form.clientSecretRequired") : t("settings.sso.form.clientSecret")}
            hint={t(
              secretRequired ? "settings.sso.form.clientSecretHintRequired" : "settings.sso.form.clientSecretHintKeep",
            )}
            error={errorText(errors.client_secret?.message)}
          >
            {(control) => (
              <Input
                {...control}
                // Write-only: a password field that starts empty and is never filled from the API.
                type="password"
                data-testid="field-client-secret"
                data-secret-required={secretRequired}
                aria-required={secretRequired}
                autoComplete="new-password"
                spellCheck={false}
                maxLength={MAX_CLIENT_SECRET_CHARS}
                className="font-mono"
                {...form.register("client_secret")}
              />
            )}
          </FieldShell>
        </div>

        {rule.kind === "required" && rule.identityChanged ? (
          <p
            data-testid="sso-identity-notice"
            className="bg-secondary text-secondary-foreground flex items-start gap-2 rounded-md border p-3 text-sm"
          >
            <Info size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {t("settings.sso.form.identityChanged")}
          </p>
        ) : null}

        <FieldShell
          testId="domain"
          label={t("settings.sso.form.domains")}
          hint={t("settings.sso.form.domainsHint")}
          error={draftError ? t(draftError) : errorText(domainsError)}
        >
          {(control) => (
            <div className="flex flex-col gap-2">
              <div className="flex items-center gap-2">
                <Input
                  {...control}
                  value={draft}
                  onChange={(event) => {
                    setDraft(event.target.value);
                    setDraftError(null);
                  }}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") {
                      event.preventDefault();
                      commitDraft();
                    }
                  }}
                  data-testid="field-domain"
                  autoComplete="off"
                  spellCheck={false}
                  inputMode="url"
                  autoCapitalize="none"
                  placeholder={t("settings.sso.form.domainPlaceholder")}
                  className="font-mono"
                  // The example is a domain, which the string audit would take for a message key.
                  {...USER_CONTENT}
                />
                <Button type="button" variant="outline" onClick={commitDraft} data-testid="sso-domain-add">
                  <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
                  {t("settings.sso.form.domainAdd")}
                </Button>
              </div>
              {domains.length > 0 ? (
                <ul data-testid="sso-domains" className="flex flex-wrap gap-2">
                  {domains.map((domain) => (
                    <li key={domain}>
                      <Badge
                        variant="outline"
                        className="gap-1 pr-1 font-mono font-normal"
                        data-testid={`sso-domain-${domain}`}
                        {...USER_CONTENT}
                      >
                        {domain}
                        <Button
                          variant="ghost"
                          size="icon-xs"
                          type="button"
                          aria-label={t("settings.sso.form.domainRemove", { domain })}
                          data-testid={`sso-domain-remove-${domain}`}
                          onClick={() => setDomains(domains.filter((entry) => entry !== domain))}
                        >
                          <X size={16} strokeWidth={1.75} aria-hidden="true" />
                        </Button>
                      </Badge>
                    </li>
                  ))}
                </ul>
              ) : null}
              {refusedDomains.map((domain) => (
                <p
                  key={domain}
                  data-testid="sso-domain-refused"
                  className="text-destructive text-xs font-medium"
                  role="alert"
                >
                  {t("settings.sso.form.domainRefused", { domain })}
                </p>
              ))}
            </div>
          )}
        </FieldShell>

        <div className="flex items-start gap-3">
          <Switch
            id="sso-enabled"
            checked={enabled}
            onCheckedChange={(next) => form.setValue("enabled", next, { shouldDirty: true })}
            data-testid="field-enabled"
            aria-describedby="sso-enabled-hint"
          />
          <div className="flex flex-col gap-1">
            <Label htmlFor="sso-enabled">{t("settings.sso.form.enabled")}</Label>
            <p id="sso-enabled-hint" className="text-muted-foreground text-xs">
              {t("settings.sso.form.enabledHint")}
            </p>
          </div>
        </div>

        {notice ? (
          <SaveNoticeMessage
            testId="sso-save-notice"
            kind={notice.kind}
            lines={[
              t(`settings.sso.notice.${notice.kind}`),
              ...(notice.secretTyped ? [t(`settings.sso.notice.${SECRET_LINE[notice.kind]}`)] : []),
            ]}
          />
        ) : null}

        {generalError ? (
          <p
            role="alert"
            data-testid="sso-form-error"
            className="text-destructive flex items-start gap-2 text-sm font-medium"
          >
            <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
            {generalError}
          </p>
        ) : null}

        <div className="flex flex-wrap items-center justify-between gap-2 pt-2">
          {stored ? (
            <Button type="button" variant="outline" onClick={() => setRemoving(true)} data-testid="sso-remove">
              <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
              {t("settings.sso.remove.action")}
            </Button>
          ) : (
            <span />
          )}
          <Button type="submit" disabled={mutation.isPending} data-testid="sso-save">
            {mutation.isPending ? t("settings.sso.form.saving") : t("settings.sso.form.save")}
          </Button>
        </div>
      </form>
      <RemoveConfigurationDialog
        section="sso"
        open={removing}
        onClose={() => setRemoving(false)}
        onRemoved={onRemoved}
      />
    </section>
  );
}
