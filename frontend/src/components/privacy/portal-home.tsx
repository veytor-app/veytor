import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { LogOut } from "lucide-react";
import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import { useCountryName } from "@/components/business-units/use-country-name";
import { Button } from "@/components/ui/button";
import { type ApiPortalMe, CONSENT_PURPOSES, linkSession, signOutOfPortal } from "@/lib/portal";

import { ApplicationsToConfirm } from "./applications-to-confirm";
import { ConsentCard } from "./consent-card";
import { NoticeText } from "./notice-text";
import { PhoneFiling } from "./phone-filing";
import { PhoneRequests } from "./phone-requests";
import { PortalApplications } from "./portal-applications";
import { PortalEvaluations } from "./portal-evaluations";
import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "./portal-format";
import { CodeHelp } from "./portal-phone";
import { PortalRequests } from "./portal-requests";
import { PortalRights } from "./portal-rights";
import { PortalDetail, PortalSection } from "./portal-section";
import type { ErasureConfirmation } from "./use-erasure-confirmation";

/**
 * The portal home (`data-testid="privacy-portal"`, spec §7.3, §9 S4 AC 2): who the candidate is,
 * the controller, the privacy notice, one card per consent purpose, the AI evaluations of their
 * data, their privacy requests, and their rights (S8 AC 1). Signing out ends the
 * portal session and shows the request form again.
 */
export function PortalHome({
  organizationSlug,
  me,
  erasure,
  readAt,
}: {
  erasure: ErasureConfirmation;
  organizationSlug: string;
  me: ApiPortalMe;
  readAt: number;
}) {
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();

  const signOut = useMutation({
    mutationFn: () => signOutOfPortal(queryClient),
    onSuccess: () => {
      void navigate({
        to: "/privacy/$organizationSlug",
        params: { organizationSlug },
        search: { notice: "signed-out" },
        replace: true,
      });
    },
  });

  return (
    <section
      data-testid="privacy-portal"
      aria-labelledby="privacy-portal-title"
      className="flex w-full max-w-3xl flex-col gap-8"
    >
      <header className="flex flex-wrap items-start justify-between gap-4">
        <div className="flex min-w-0 flex-col gap-1.5">
          <h1 id="privacy-portal-title" className="font-display text-2xl font-semibold tracking-tight">
            {t("privacy.home.title")}
          </h1>
          <p className="text-muted-foreground text-sm">{t("privacy.home.description")}</p>
        </div>
        <Button
          variant="outline"
          data-testid="privacy-sign-out"
          disabled={signOut.isPending}
          onClick={() => signOut.mutate()}
        >
          <LogOut size={16} strokeWidth={1.75} aria-hidden="true" />
          {signOut.isPending ? t("privacy.home.signingOut") : t("privacy.home.signOut")}
        </Button>
      </header>

      <div role="alert" aria-live="assertive">
        {signOut.isError ? (
          <AuthNotice testId="privacy-sign-out-error" tone="error">
            <p>{t("privacy.home.signOutFailed")}</p>
          </AuthNotice>
        ) : null}
      </div>

      {me.signed_in_with === "email_link" ? (
        <EmailOverview erasure={erasure} organizationSlug={organizationSlug} overview={me} readAt={readAt} />
      ) : (
        <div className="grid gap-4" data-testid="portal-phone-overview">
          <h2 className="font-display text-xl font-bold" {...USER_CONTENT}>
            {me.controller.business_unit_name}
          </h2>
          <p className="text-sm">{t("privacy.phone.limits")}</p>
          {me.candidate ? (
            <PortalSection id="privacy-candidate" title={t("privacy.home.youTitle")}>
              <dl className="grid gap-3">
                <CandidateContacts candidate={me.candidate} />
              </dl>
            </PortalSection>
          ) : null}
          {/* The overview names the candidate to an enrolled phone only (ADR 0010 §5). */}
          <PortalApplications
            organizationSlug={organizationSlug}
            sessionReference={me.session_reference}
            phone
            signInByEmail={!me.candidate}
          />
          <PortalSection id="privacy-notice" title={t("privacy.home.noticeTitle")}>
            <NoticeText
              text={me.notices.privacy.text}
              lang={i18n.resolvedLanguage ?? i18n.language}
              testId="privacy-notice-text"
              label={t("privacy.home.noticeTitle")}
            />
          </PortalSection>
          <PhoneFiling
            key={me.session_reference}
            organizationSlug={organizationSlug}
            sessionReference={me.session_reference}
          />
          <PhoneRequests requests={me.requests} days={me.profile.response_days} />
          <PortalSection id="privacy-consents" title={t("privacy.consents.title")}>
            {!me.can_grant_consent ? (
              <p className="text-sm" data-testid="phone-grant-blocked">
                {me.grant_blocked_reason === "sign_in_again"
                  ? t("privacy.phone.newCode")
                  : me.grant_blocked_reason === "shared_number" && me.signed_in_with === "phone_code"
                    ? t("privacy.phone.sharedNumber")
                    : t("privacy.phone.consentIdentityCheck")}
              </p>
            ) : null}
            {CONSENT_PURPOSES.map((purpose) => (
              <ConsentCard
                key={`${me.session_reference}-${purpose}`}
                organizationSlug={organizationSlug}
                purpose={purpose}
                state={me.consents[purpose]}
                notice={me.notices[purpose]}
                noticeLocale={i18n.resolvedLanguage ?? i18n.language}
                sessionReference={me.session_reference}
                readAt={readAt}
                phone={{ canGrant: me.can_grant_consent }}
              />
            ))}
          </PortalSection>
          {/* Already signed in: no code is missing, and there is none to ask for. */}
          <CodeHelp
            controller={signOut.isPending ? undefined : me.controller}
            codeRequested={false}
            canSendCodes={false}
          />
        </div>
      )}
    </section>
  );
}

function EmailOverview({
  organizationSlug,
  overview,
  erasure,
  readAt,
}: {
  erasure: ErasureConfirmation;
  organizationSlug: string;
  overview: ApiPortalMe;
  readAt: number;
}) {
  const { t } = useTranslation();
  const countryName = useCountryName();
  const formatDate = useFormatDate();
  const me = linkSession(overview);
  const { candidate, controller, notices, consents, profile } = me;
  return (
    <>
      <ApplicationsToConfirm sessionKey={me.session_reference} organizationName={controller.organization_name}>
        <h2 className="font-display text-xl font-bold tracking-tight">{t("jobs.fastApply.toConfirm.title")}</h2>
      </ApplicationsToConfirm>
      <div className="grid gap-4 sm:grid-cols-2">
        <section
          aria-labelledby="privacy-candidate-title"
          data-testid="privacy-candidate"
          className="bg-card text-card-foreground flex flex-col gap-3 shadow-card rounded-xl border p-5"
        >
          <h2 id="privacy-candidate-title" className="font-display text-xl font-bold tracking-tight">
            {t("privacy.home.youTitle")}
          </h2>
          <dl className="grid gap-3">
            <CandidateContacts candidate={candidate} />
            <PortalDetail label={t("privacy.home.retentionUntil")} testId="privacy-retention-until">
              <span className={MONO_CLASSES} {...USER_CONTENT}>
                {formatDate(profile.retention_until)}
              </span>
            </PortalDetail>
          </dl>
        </section>
        <section
          aria-labelledby="privacy-controller-title"
          data-testid="privacy-controller"
          className="bg-card text-card-foreground flex flex-col gap-3 shadow-card rounded-xl border p-5"
        >
          <h2 id="privacy-controller-title" className="font-display text-xl font-bold tracking-tight">
            {t("privacy.home.controllerTitle")}
          </h2>
          <dl className="grid gap-3">
            <PortalDetail label={t("privacy.home.organization")} testId="privacy-controller-organization">
              <span className="font-medium" {...USER_CONTENT}>
                {controller.organization_name}
              </span>
            </PortalDetail>
            <PortalDetail label={t("privacy.home.businessUnit")} testId="privacy-controller-business-unit">
              <span {...USER_CONTENT}>{controller.business_unit_name}</span>
            </PortalDetail>
            <PortalDetail label={t("privacy.home.country")} testId="privacy-controller-country">
              {countryName(controller.country_code) ?? (
                <span className={MONO_CLASSES} {...USER_CONTENT}>
                  {controller.country_code}
                </span>
              )}
            </PortalDetail>
            <PortalDetail label={t("privacy.home.privacyContact")} testId="privacy-controller-contact">
              {controller.privacy_contact_email ? (
                <a
                  href={`mailto:${controller.privacy_contact_email}`}
                  className="text-foreground focus-visible:ring-ring/50 rounded-sm break-all underline underline-offset-4 outline-hidden focus-visible:ring-[3px]"
                  {...USER_CONTENT}
                >
                  {controller.privacy_contact_email}
                </a>
              ) : (
                <span className="text-muted-foreground">{t("privacy.home.noPrivacyContact")}</span>
              )}
            </PortalDetail>
          </dl>
        </section>
      </div>

      <PortalSection
        id="privacy-notice"
        title={t("privacy.home.noticeTitle")}
        description={t("privacy.home.noticeDescription")}
      >
        <NoticeText
          text={notices.privacy.text}
          lang={candidate.locale}
          testId="privacy-notice-text"
          label={t("privacy.home.noticeTitle")}
        />
      </PortalSection>

      <PortalSection
        id="privacy-consents"
        title={t("privacy.consents.title")}
        description={t("privacy.consents.description")}
      >
        <div className="flex flex-col gap-4">
          {CONSENT_PURPOSES.map((purpose) => (
            <ConsentCard
              key={`${me.session_reference}-${purpose}`}
              organizationSlug={organizationSlug}
              purpose={purpose}
              state={consents[purpose]}
              notice={notices[purpose]}
              noticeLocale={candidate.locale}
              sessionReference={me.session_reference}
              readAt={readAt}
            />
          ))}
        </div>
      </PortalSection>

      <PortalApplications organizationSlug={organizationSlug} sessionReference={me.session_reference} phone={false} />
      <PortalEvaluations
        sessionReference={me.session_reference}
        latest={me.ai_evaluations}
        olderCursor={me.ai_evaluations_next_cursor ?? null}
      />
      <PortalRequests
        key={`requests-${me.session_reference}`}
        organizationSlug={organizationSlug}
        me={me}
        erasure={erasure}
      />
      <PortalRights organizationSlug={organizationSlug} sessionReference={me.session_reference} />
    </>
  );
}

function CandidateContacts({ candidate }: { candidate: NonNullable<ApiPortalMe["candidate"]> }) {
  const { t } = useTranslation();
  return (
    <>
      <PortalDetail label={t("privacy.home.name")} testId="privacy-candidate-name">
        <span className="font-medium" {...USER_CONTENT}>
          {candidate.full_name}
        </span>
      </PortalDetail>
      {candidate.email ? (
        <PortalDetail label={t("auth.fields.email")} testId="privacy-candidate-email">
          <span className="break-all" {...USER_CONTENT}>
            {candidate.email}
          </span>
        </PortalDetail>
      ) : null}
      {candidate.phone ? (
        <PortalDetail label={t("candidates.create.fields.phone")} testId="privacy-candidate-phone">
          <bdi className={MONO_CLASSES} {...USER_CONTENT}>
            {candidate.phone}
          </bdi>
        </PortalDetail>
      ) : null}
    </>
  );
}
