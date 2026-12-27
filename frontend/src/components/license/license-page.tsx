import { useEffect, useRef, useState } from "react";

import { useQuery } from "@tanstack/react-query";

import { Check, CircleAlert, CircleCheck, Copy, Info, Minus, TriangleAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import { USER_CONTENT } from "@/components/jobs/user-content";
import { useFormatDateTime } from "@/components/settings/settings-fields";
import { PageHeader } from "@/components/shell/page-header";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ENTERPRISE_MODULES, type License, type LicenseStatus, licenseQueryOptions } from "@/lib/license";
import { cn } from "@/lib/utils";

/** Where the deployment guide tells an operator how to set the license key. */
const LICENSE_GUIDE_URL = "https://github.com/veytor-app/veytor/blob/main/docs/deployment/configuration.md#license-key";

const CARD_CLASSES = "bg-card text-card-foreground shadow-card rounded-xl border p-5";
const HEADING_CLASSES = "font-display text-base font-semibold";
const MONO_CLASSES = "text-sm tabular-nums";

/** `/settings/license` (enterprise license spec §9 S3): what the organization's license allows now. */
export function LicensePage() {
  const { t } = useTranslation();
  const license = useQuery(licenseQueryOptions());

  return (
    <div data-testid="page-settings-license" className="flex max-w-3xl flex-col">
      <PageHeader title={t("nav.settingsLicense")} description={t("settings.license.description")} />
      {license.isPending ? <QueryLoading testId="license-loading" label={t("settings.license.loading")} /> : null}
      {license.isError ? (
        <QueryError
          error={license.error}
          testId="license-error"
          message={t("settings.license.loadFailed")}
          retryLabel={t("settings.license.retry")}
          onRetry={() => void license.refetch()}
        />
      ) : null}
      {license.data ? <LicenseDetails status={license.data} /> : null}
    </div>
  );
}

function LicenseDetails({ status }: { status: LicenseStatus }) {
  return (
    <div className="flex flex-col gap-4">
      <StatusBanner status={status} />
      {status.rejected_keys.length > 0 ? <RejectedKeys keys={status.rejected_keys} /> : null}
      {status.license ? (
        <LicenseFacts license={status.license} seatsUsed={status.seats_used} overLimit={status.over_seat_limit} />
      ) : null}
      <Modules active={status.active_modules} unsupported={status.license?.unsupported_modules ?? []} />
    </div>
  );
}

function StatusBanner({ status }: { status: LicenseStatus }) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const { state, license } = status;
  const expiresSoon = state === "valid" && license?.expires_soon === true;
  const needsAction = state === "expired" || expiresSoon;
  const Icon = needsAction ? TriangleAlert : state === "valid" ? CircleCheck : Info;
  const date = license ? formatDateTime(license.expires_at) : "";
  const variant = expiresSoon ? "expiresSoon" : state;

  return (
    <section
      data-testid="license-status"
      data-state={state}
      data-expires-soon={expiresSoon}
      data-edition={status.edition}
      aria-labelledby="license-status-title"
      className={cn(CARD_CLASSES, "flex items-start gap-3", needsAction && "bg-warning-subtle")}
    >
      <Icon
        size={18}
        strokeWidth={1.75}
        aria-hidden="true"
        className={cn("mt-0.5 shrink-0", needsAction ? "text-foreground" : "text-muted-foreground")}
      />
      <div className="flex min-w-0 flex-col gap-1">
        <h2 id="license-status-title" className={HEADING_CLASSES}>
          {t(`settings.license.status.${variant}.title`)}
        </h2>
        <p className="text-sm">{t(`settings.license.status.${variant}.description`, { date })}</p>
        {state === "absent" ? (
          <a
            href={LICENSE_GUIDE_URL}
            target="_blank"
            rel="noreferrer"
            data-testid="license-guide-link"
            className="focus-visible:ring-ring w-fit rounded-md text-sm underline underline-offset-4 outline-hidden focus-visible:ring-2"
          >
            {t("settings.license.guide")}
          </a>
        ) : null}
        <p className="text-sm font-medium" data-testid="license-edition">
          {t(`settings.license.effectiveEdition.${status.edition}`)}
        </p>
      </div>
    </section>
  );
}

function RejectedKeys({ keys }: { keys: LicenseStatus["rejected_keys"] }) {
  const { t } = useTranslation();
  return (
    <section
      data-testid="license-rejected-keys"
      aria-labelledby="license-rejected-title"
      className={cn(CARD_CLASSES, "bg-warning-subtle flex items-start gap-3")}
    >
      <CircleAlert size={18} strokeWidth={1.75} aria-hidden="true" className="text-foreground mt-0.5 shrink-0" />
      <div className="flex flex-col gap-1">
        <h2 id="license-rejected-title" className={HEADING_CLASSES}>
          {t("settings.license.rejected.title", { count: keys.length })}
        </h2>
        <ul className="text-sm">
          {keys.map((key) => (
            <li key={key.position} data-testid={`license-rejected-key-${key.position}`} data-reason={key.reason}>
              {t("settings.license.rejected.entry", {
                position: key.position,
                reason: t(`settings.license.rejected.reasons.${key.reason}`),
              })}
            </li>
          ))}
        </ul>
      </div>
    </section>
  );
}

function Fact({ label, testId, children }: { label: string; testId: string; children: React.ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <dt className="text-muted-foreground text-xs">{label}</dt>
      <dd data-testid={testId} className="min-w-0 text-sm">
        {children}
      </dd>
    </div>
  );
}

function LicenseFacts({ license, seatsUsed, overLimit }: { license: License; seatsUsed: number; overLimit: boolean }) {
  const { t, i18n } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const formatNumber = new Intl.NumberFormat(i18n.language);

  return (
    <section data-testid="license-details" aria-labelledby="license-details-title" className={CARD_CLASSES}>
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <h2 id="license-details-title" className={HEADING_CLASSES}>
          {t("settings.license.details.title")}
        </h2>
        {license.test_license ? (
          <Badge variant="outline" data-testid="license-test-badge">
            {t("settings.license.details.testLicense")}
          </Badge>
        ) : null}
      </div>
      <dl className="grid gap-4 sm:grid-cols-2">
        <Fact label={t("settings.license.details.licensee")} testId="license-licensee">
          <span className="break-words" {...USER_CONTENT}>
            {license.licensee}
          </span>
        </Fact>
        <Fact label={t("settings.license.details.tier")} testId="license-tier">
          <span {...USER_CONTENT}>{license.tier}</span>
        </Fact>
        <div className="sm:col-span-2">
          <Fact label={t("settings.license.details.licenseId")} testId="license-id">
            <LicenseId id={license.license_id} />
          </Fact>
        </div>
        <Fact label={t("settings.license.details.issuedAt")} testId="license-issued-at">
          <time dateTime={license.issued_at} className={MONO_CLASSES} {...USER_CONTENT}>
            {formatDateTime(license.issued_at)}
          </time>
        </Fact>
        <Fact label={t("settings.license.details.expiresAt")} testId="license-expires-at">
          <time dateTime={license.expires_at} className={MONO_CLASSES} {...USER_CONTENT}>
            {formatDateTime(license.expires_at)}
          </time>
        </Fact>
        <Fact label={t("settings.license.details.seats")} testId="license-seats">
          <span className={MONO_CLASSES}>
            {t("settings.license.details.seatsUsed", {
              used: formatNumber.format(seatsUsed),
              max: formatNumber.format(license.max_seats),
            })}
          </span>
        </Fact>
      </dl>
      {overLimit ? (
        <p data-testid="license-over-seat-limit" className="bg-warning-subtle mt-3 flex gap-2 rounded-md p-3 text-sm">
          <TriangleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-foreground mt-0.5 shrink-0" />
          {t("settings.license.details.overSeatLimit")}
        </p>
      ) : null}
    </section>
  );
}

function LicenseId({ id }: { id: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(id);
      setCopied(true);
      clearTimeout(timer.current);
      timer.current = setTimeout(() => setCopied(false), 2000);
    } catch {
      setCopied(false);
    }
  };

  return (
    <span className="flex flex-wrap items-center gap-2">
      <span className={cn(MONO_CLASSES, "break-all")} data-testid="license-id-value" {...USER_CONTENT}>
        {id}
      </span>
      <Button type="button" variant="outline" size="sm" onClick={() => void copy()} data-testid="license-copy-id">
        <Copy size={16} strokeWidth={1.75} aria-hidden="true" />
        <span aria-live="polite">
          {copied ? t("settings.license.details.copied") : t("settings.license.details.copy")}
        </span>
      </Button>
    </span>
  );
}

function Modules({ active, unsupported }: { active: LicenseStatus["active_modules"]; unsupported: string[] }) {
  const { t } = useTranslation();
  return (
    <section data-testid="license-modules" aria-labelledby="license-modules-title" className={CARD_CLASSES}>
      <h2 id="license-modules-title" className={cn(HEADING_CLASSES, "mb-2")}>
        {t("settings.license.modules.title")}
      </h2>
      <ul className="divide-border divide-y">
        {ENTERPRISE_MODULES.map((module) => {
          const on = active.includes(module);
          const Icon = on ? Check : Minus;
          return (
            <li
              key={module}
              data-testid={`license-module-${module}`}
              data-active={on}
              className="flex items-center justify-between gap-3 py-2 text-sm"
            >
              <span>{t(`settings.license.modules.names.${module}`)}</span>
              <span className={cn("flex items-center gap-1", on ? "font-medium" : "text-muted-foreground")}>
                <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
                {on ? t("settings.license.modules.on") : t("settings.license.modules.off")}
              </span>
            </li>
          );
        })}
        {unsupported.map((module) => (
          <li
            key={module}
            data-testid={`license-unsupported-${module}`}
            className="flex items-center justify-between gap-3 py-2 text-sm"
          >
            <span className="min-w-0 font-mono break-all" {...USER_CONTENT}>
              {module}
            </span>
            <span className="text-muted-foreground text-right">{t("settings.license.modules.unsupported")}</span>
          </li>
        ))}
      </ul>
    </section>
  );
}
