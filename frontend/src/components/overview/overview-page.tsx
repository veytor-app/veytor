/**
 * The staff Overview (`/`): a greeting, what needs attention in the active unit, the first-run
 * setup checklist while it is incomplete, and a right rail with the active unit, units by
 * country, and the next retention and expiry dates. Every number comes from lists the page
 * already loads for the signed-in user; a source the user's role cannot read is omitted.
 */
import { useState } from "react";

import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import {
  ArrowRight,
  Briefcase,
  CalendarClock,
  Check,
  CircleAlert,
  Clock,
  RotateCw,
  ShieldAlert,
  Users,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { ActiveUnitCard } from "@/components/business-units/active-unit-card";
import { useCountryName } from "@/components/business-units/use-country-name";
import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "@/components/privacy/portal-format";
import { PageHeader } from "@/components/shell/page-header";
import { QueryLoading } from "@/components/shell/query-status";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { hasOrgPermission, hasUnitPermission, useMe } from "@/lib/access";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
import { candidatesQueryOptions, unitPrivacyRequestsQueryOptions } from "@/lib/candidates";
import { jobsQueryOptions } from "@/lib/jobs/api";
import {
  type AttentionKind,
  dismissSetup,
  firstName,
  isSetupDismissed,
  needsAttention,
  type SetupStepId,
  setupSteps,
  teammateInvited,
  type UpcomingKind,
  unitsByCountry,
  upcomingDates,
} from "@/lib/overview";
import { invitationsQueryOptions, usersQueryOptions } from "@/lib/team";

const ATTENTION_DESTINATION: Record<AttentionKind, { to: string; testId: string }> = {
  draftJobs: { to: "/jobs", testId: "overview-attention-draft-jobs" },
  incompleteConsent: { to: "/candidates", testId: "overview-attention-consent" },
  overduePrivacy: { to: "/settings/privacy", testId: "overview-attention-privacy" },
  retentionDueSoon: { to: "/candidates", testId: "overview-attention-retention" },
};

const SETUP_DESTINATION: Record<SetupStepId, { to: string; testId: string }> = {
  firstJob: { to: "/jobs", testId: "overview-setup-first-job" },
  firstCandidate: { to: "/candidates", testId: "overview-setup-first-candidate" },
  inviteTeammate: { to: "/settings/team", testId: "overview-setup-invite" },
};

export function OverviewPage() {
  const { t } = useTranslation();
  const me = useMe();
  const { unit, units } = useActiveBusinessUnit();
  const slug = me?.organization.slug ?? "";
  const [dismissed, setDismissed] = useState<boolean | null>(null);
  const setupDismissed = dismissed ?? (slug ? isSetupDismissed(slug, unit?.id ?? null) : false);

  const canReadJobs = hasUnitPermission(me, unit?.id, "jobs.read");
  const canReadCandidates = hasUnitPermission(me, unit?.id, "candidates.read");
  const canManageCandidates = hasUnitPermission(me, unit?.id, "candidates.manage");
  const canReadUsers = hasOrgPermission(me, "users.read");
  const canManageUsers = hasOrgPermission(me, "users.manage");

  const jobs = useQuery({
    ...jobsQueryOptions(unit?.id ?? "", undefined),
    enabled: Boolean(unit && canReadJobs),
  });
  const candidates = useQuery({
    ...candidatesQueryOptions(unit?.id ?? ""),
    enabled: Boolean(unit && canReadCandidates),
  });
  const privacyRequests = useQuery({
    ...unitPrivacyRequestsQueryOptions(unit?.id ?? ""),
    enabled: Boolean(unit && canManageCandidates),
  });
  const users = useQuery({ ...usersQueryOptions(), enabled: canReadUsers });
  const invitations = useQuery({ ...invitationsQueryOptions(), enabled: canManageUsers });

  const now = new Date();
  const attention = needsAttention({
    jobs: canReadJobs && jobs.data ? jobs.data.items : undefined,
    candidates: canReadCandidates && candidates.data ? candidates.data.items : undefined,
    privacyRequests: canManageCandidates && privacyRequests.data ? privacyRequests.data.items : undefined,
    now,
  });
  const upcoming =
    candidates.data && (canReadCandidates || privacyRequests.data)
      ? upcomingDates({
          candidates: canReadCandidates && candidates.data ? candidates.data.items : [],
          privacyRequests: canManageCandidates && privacyRequests.data ? privacyRequests.data.items : [],
          now,
        })
      : [];
  const activeUsers = users.data?.filter((user) => user.status === "active").length;
  const steps = setupSteps({
    jobs: canReadJobs && jobs.data ? jobs.data.items : undefined,
    candidates: canReadCandidates && candidates.data ? candidates.data.items : undefined,
    teammateInvited: teammateInvited(
      canReadUsers && users.data ? activeUsers : undefined,
      canManageUsers && invitations.data ? invitations.data.length : undefined,
    ),
  });
  const showSetup =
    !setupDismissed && steps.length > 0 && steps.some((step) => !step.done) && !jobs.isPending && !candidates.isPending;
  const isPending =
    (canReadJobs && unit != null && jobs.isPending) ||
    (canReadCandidates && unit != null && candidates.isPending) ||
    (canManageCandidates && unit != null && privacyRequests.isPending);
  const failed = [jobs, candidates, privacyRequests].filter((query) => query.isError);
  const name = firstName(me?.user.display_name);

  return (
    <div data-testid="page-overview" className="flex flex-col">
      <PageHeader
        title={
          name ? (
            <>
              {t("overview.greeting", { name: "" }).trimEnd()}{" "}
              <span {...USER_CONTENT} data-testid="overview-greeting-name">
                {name}
              </span>
            </>
          ) : (
            t("overview.greetingNoName")
          )
        }
        description={t("overview.subtitle")}
      />
      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_360px]">
        <div className="flex min-w-0 flex-col gap-6">
          {showSetup ? (
            <section
              aria-labelledby="overview-setup-title"
              data-testid="overview-setup"
              className="bg-card flex flex-col gap-3 rounded-md border p-4"
            >
              <header className="flex items-start gap-3">
                <div className="flex min-w-0 flex-col gap-1">
                  <h2 id="overview-setup-title" className="font-display text-card-foreground text-base font-semibold">
                    {t("overview.setup.title")}
                  </h2>
                  <p className="text-muted-foreground text-sm">{t("overview.setup.description")}</p>
                </div>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  className="ml-auto shrink-0"
                  data-testid="overview-setup-dismiss"
                  aria-label={t("overview.setup.dismiss")}
                  onClick={() => {
                    if (slug) {
                      dismissSetup(slug, unit?.id ?? null);
                    }
                    setDismissed(true);
                  }}
                >
                  <X size={16} strokeWidth={1.75} aria-hidden="true" />
                </Button>
              </header>
              <ul className="flex flex-col divide-y">
                {steps.map((step) => {
                  const destination = SETUP_DESTINATION[step.id];
                  const label = t(`overview.setup.steps.${step.id}`);
                  return (
                    <li
                      key={step.id}
                      className="flex items-center gap-3 py-3"
                      data-testid={`overview-setup-${step.id}`}
                    >
                      {step.done ? (
                        <span className="bg-secondary text-foreground flex size-6 shrink-0 items-center justify-center rounded-full">
                          <Check size={16} strokeWidth={1.75} aria-hidden="true" />
                        </span>
                      ) : (
                        <span className="border-border text-muted-foreground flex size-6 shrink-0 items-center justify-center rounded-full border">
                          <span className="size-1.5 rounded-full bg-current" aria-hidden="true" />
                        </span>
                      )}
                      {step.done ? (
                        <span className="text-muted-foreground text-sm line-through">{label}</span>
                      ) : (
                        <Link
                          to={destination.to}
                          data-testid={destination.testId}
                          className="text-foreground flex items-center gap-2 text-sm font-medium underline-offset-4 hover:underline"
                        >
                          {label}
                          <ArrowRight size={16} strokeWidth={1.75} aria-hidden="true" className="shrink-0" />
                        </Link>
                      )}
                    </li>
                  );
                })}
              </ul>
            </section>
          ) : null}

          <section
            aria-labelledby="overview-attention-title"
            data-testid="overview-attention"
            className="bg-card flex flex-col gap-3 rounded-md border p-4"
          >
            <header className="flex flex-col gap-1">
              <h2 id="overview-attention-title" className="font-display text-card-foreground text-base font-semibold">
                {t("overview.attention.title")}
              </h2>
              <p className="text-muted-foreground text-sm">{t("overview.attention.description")}</p>
            </header>
            {isPending ? (
              <QueryLoading testId="overview-attention-loading" label={t("overview.attention.loading")} />
            ) : failed.length > 0 && attention.length === 0 ? (
              <div role="alert" data-testid="overview-attention-error" className="flex items-center gap-3">
                <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-destructive shrink-0" />
                <p className="text-card-foreground flex-1 text-sm">{t("overview.attention.loadFailed")}</p>
                <Button
                  variant="outline"
                  size="sm"
                  data-testid="overview-attention-retry"
                  onClick={() => {
                    for (const query of failed) {
                      void query.refetch();
                    }
                  }}
                >
                  <RotateCw size={16} strokeWidth={1.75} aria-hidden="true" />
                  {t("overview.attention.retry")}
                </Button>
              </div>
            ) : attention.length === 0 ? (
              <div
                data-testid="overview-attention-empty"
                className="flex flex-col items-center justify-center gap-3 rounded-md border border-dashed px-6 py-8 text-center"
              >
                <span className="bg-background text-muted-foreground flex size-10 items-center justify-center rounded-md border">
                  <Check size={18} strokeWidth={1.75} aria-hidden="true" />
                </span>
                <p className="text-muted-foreground max-w-md text-sm">{t("overview.attention.empty")}</p>
              </div>
            ) : (
              <ul className="flex flex-col divide-y" data-testid="overview-attention-list">
                {attention.map((item) => {
                  const destination = ATTENTION_DESTINATION[item.kind];
                  const Icon =
                    item.kind === "draftJobs"
                      ? Briefcase
                      : item.kind === "incompleteConsent"
                        ? Users
                        : item.kind === "overduePrivacy"
                          ? ShieldAlert
                          : Clock;
                  return (
                    <li key={item.kind}>
                      <Link
                        to={destination.to}
                        data-testid={destination.testId}
                        data-kind={item.kind}
                        className="group flex items-center gap-3 py-3"
                      >
                        <Icon
                          size={18}
                          strokeWidth={1.75}
                          aria-hidden="true"
                          className="text-muted-foreground shrink-0"
                        />
                        <span className="text-foreground min-w-0 flex-1 text-sm font-medium underline-offset-4 group-hover:underline">
                          {t(`overview.attention.items.${item.kind}`, { count: item.count })}
                        </span>
                        <Badge
                          variant="secondary"
                          className="font-mono tabular-nums"
                          data-testid={`${destination.testId}-count`}
                        >
                          {item.count}
                        </Badge>
                        <ArrowRight
                          size={16}
                          strokeWidth={1.75}
                          aria-hidden="true"
                          className="text-muted-foreground shrink-0"
                        />
                      </Link>
                    </li>
                  );
                })}
              </ul>
            )}
          </section>
        </div>

        <div className="flex min-w-0 flex-col gap-6">
          <ActiveUnitCard />
          <UnitsByCountry units={me?.business_units ?? units} />
          <UpcomingDates
            isPending={Boolean(canReadCandidates && candidates.isPending)}
            hasError={candidates.isError}
            dates={upcoming}
            onRetry={() => void candidates.refetch()}
          />
        </div>
      </div>
    </div>
  );
}

function UnitsByCountry({ units }: { units: readonly { country_code: string; archived: boolean }[] }) {
  const { t } = useTranslation();
  const countryName = useCountryName();
  const groups = unitsByCountry(units);
  return (
    <section
      aria-labelledby="overview-units-title"
      data-testid="overview-units-by-country"
      className="bg-card flex flex-col gap-3 rounded-md border p-4"
    >
      <h2 id="overview-units-title" className="font-display text-card-foreground text-base font-semibold">
        {t("overview.units.title")}
      </h2>
      {groups.length === 0 ? (
        <p className="text-muted-foreground text-sm" data-testid="overview-units-empty">
          {t("overview.units.empty")}
        </p>
      ) : (
        <ul className="flex flex-col gap-2" data-testid="overview-units-list">
          {groups.map((group) => (
            <li key={group.countryCode} className="flex items-center gap-2 text-sm">
              <span className="text-foreground min-w-0 flex-1 truncate" {...USER_CONTENT}>
                {countryName(group.countryCode) ?? group.countryCode}
              </span>
              <span className="text-muted-foreground font-mono text-xs tabular-nums" {...USER_CONTENT}>
                {group.countryCode}
              </span>
              <span className={MONO_CLASSES} data-testid={`overview-units-count-${group.countryCode}`}>
                {group.count}
              </span>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function UpcomingDates({
  isPending,
  hasError,
  dates,
  onRetry,
}: {
  isPending: boolean;
  hasError: boolean;
  dates: ReturnType<typeof upcomingDates>;
  onRetry: () => void;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDate();
  const label = (kind: UpcomingKind) => t(`overview.upcoming.kinds.${kind}`);
  return (
    <section
      aria-labelledby="overview-upcoming-title"
      data-testid="overview-upcoming"
      className="bg-card flex flex-col gap-3 rounded-md border p-4"
    >
      <h2 id="overview-upcoming-title" className="font-display text-card-foreground text-base font-semibold">
        {t("overview.upcoming.title")}
      </h2>
      {isPending ? (
        <QueryLoading testId="overview-upcoming-loading" label={t("overview.upcoming.loading")} />
      ) : hasError ? (
        <div role="alert" data-testid="overview-upcoming-error" className="flex items-center gap-3">
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="text-destructive shrink-0" />
          <p className="text-card-foreground flex-1 text-sm">{t("overview.upcoming.loadFailed")}</p>
          <Button variant="outline" size="sm" data-testid="overview-upcoming-retry" onClick={onRetry}>
            <RotateCw size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("overview.attention.retry")}
          </Button>
        </div>
      ) : dates.length === 0 ? (
        <p className="text-muted-foreground text-sm" data-testid="overview-upcoming-empty">
          {t("overview.upcoming.empty")}
        </p>
      ) : (
        <ul className="flex flex-col divide-y" data-testid="overview-upcoming-list">
          {dates.map((date, index) => (
            <li key={`${date.kind}-${date.at}-${date.candidateId ?? date.requestId ?? index}`}>
              <Link
                to={
                  date.kind === "privacyDue"
                    ? "/settings/privacy"
                    : date.candidateId
                      ? "/candidates/$candidateId"
                      : "/candidates"
                }
                params={date.candidateId && date.kind !== "privacyDue" ? { candidateId: date.candidateId } : undefined}
                data-testid={`overview-upcoming-${date.kind}`}
                className="group flex items-center gap-3 py-2.5"
              >
                <CalendarClock
                  size={16}
                  strokeWidth={1.75}
                  aria-hidden="true"
                  className="text-muted-foreground shrink-0"
                />
                <span className="text-foreground min-w-0 flex-1 text-sm underline-offset-4 group-hover:underline">
                  {label(date.kind)}
                  {date.candidateName ? (
                    <>
                      {" — "}
                      <span data-testid={`overview-upcoming-${date.kind}-candidate-name`} {...USER_CONTENT}>
                        {date.candidateName}
                      </span>
                    </>
                  ) : null}
                </span>
                <span className={MONO_CLASSES} {...USER_CONTENT}>
                  {formatDate(date.at)}
                </span>
              </Link>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
