import { useContext, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";

import { FileText } from "lucide-react";
import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import {
  type ConsentDecisionAction,
  type ConsentPurpose,
  type ConsentReceipt,
  decideConsent,
  isErasureScheduled,
  isNoticeChanged,
  isPortalSessionChanged,
  isSignedOutOfPortal,
  PORTAL_APPLICATIONS_QUERY_KEY,
  PORTAL_ME_QUERY_KEY,
  type PortalConsentState,
  type PortalNotice,
  portalReceiptQueryKey,
  recordPortalConsent,
  refreshPhoneOverview,
} from "@/lib/portal";

import { ReceiptDetails } from "./consent-receipt-page";
import { ConsentStatusBadge } from "./consent-status-badge";
import { NoticeText } from "./notice-text";
import { PhoneReceipts } from "./phone-receipts";
import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "./portal-format";
import { useLeavePortal } from "./use-leave-portal";

const decisionWrites = (): Record<ConsentDecisionAction, ReturnType<typeof onlineWrites>> => ({
  grant: onlineWrites(isCandidateWriteOutcomeUnknown),
  withdraw: onlineWrites(isCandidateWriteOutcomeUnknown),
});

/**
 * One consent purpose in the portal (spec §7.4, §9 S4 AC 2): its notice, its status, and one
 * action. Granting sends the version and hash of the notice shown here; withdrawing is one click
 * too, with no reason asked. A notice that changed since the page loaded is reloaded, and the
 * candidate grants again after reading it. After a decision whose answer was lost, the overview is
 * read again and no decision is offered until that read arrives.
 */
export function ConsentCard({
  organizationSlug,
  purpose,
  state,
  notice,
  noticeLocale,
  sessionReference,
  readAt,
  phone,
}: {
  organizationSlug: string;
  purpose: ConsentPurpose;
  state: PortalConsentState;
  notice: PortalNotice;
  noticeLocale: string;
  sessionReference: string;
  /** When the overview that gives `state` was read. */
  readAt: number;
  phone?: { canGrant: boolean };
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDate();
  const queryClient = useQueryClient();
  const leavePortal = useLeavePortal(organizationSlug);
  const grants = useContext(PhoneReceipts);
  // A decision whose answer was lost stays unknown, whatever a later offline attempt does,
  // until a decision succeeds or a read shows it: that settles the state of the consent.
  const [writes, setWrites] = useState(decisionWrites);
  // The decision whose answer was lost, and the read that was on screen then: the next decision
  // needs a newer one.
  const [lost, setLost] = useState<{ action: ConsentDecisionAction; readAt: number } | null>(null);
  const unread = lost !== null && readAt <= lost.readAt;
  // A read can finish before a slow decision commits. Until one shows that decision, or a later
  // decision succeeds, the status it gives is not shown as current.
  const unsettled = lost !== null && (state.status === "active") !== (lost.action === "grant");
  if (lost && !unread && !unsettled) {
    setLost(null);
    setWrites(decisionWrites());
  }
  const mutation = useMutation({
    mutationFn: (action: ConsentDecisionAction) =>
      writes[action](() => decideConsent(purpose, action, notice, sessionReference)),
    onSuccess: async (result, action) => {
      setWrites(decisionWrites());
      if (phone) {
        const receipt = result.receipt;
        grants?.record(
          sessionReference,
          purpose,
          action === "grant" && receipt?.action === "granted" && receipt.purpose === purpose
            ? { ...receipt, expires_at: null }
            : null,
        );
        await refreshPhoneOverview(queryClient);
        setLost(null);
        return;
      }
      const receipt = result.receipt ?? null;
      const written = await recordPortalConsent(queryClient, sessionReference, purpose, {
        status: result.status,
        since: result.since ?? null,
        expires_at: result.expires_at ?? null,
        receipt_id: receipt?.consent_id ?? state.receipt_id ?? null,
      });
      if (written && receipt) {
        queryClient.setQueryData<ConsentReceipt>(portalReceiptQueryKey(receipt.consent_id), receipt);
      }
      setLost(null);
    },
    onError: (error, action) => {
      if (isNotSent(error)) {
        return;
      }
      // Forget the stale overview after session expiry or replacement. Require a new overview
      // and a new decision before submitting any other change.
      if (isSignedOutOfPortal(error) || isPortalSessionChanged(error)) {
        leavePortal(isPortalSessionChanged(error) ? "session-changed" : "session-ended");
        return;
      }
      // The decision may be saved, and another session may have changed it since.
      if (isCandidateWriteOutcomeUnknown(error)) {
        setLost({ action, readAt });
        void (phone
          ? refreshPhoneOverview(queryClient)
          : queryClient.invalidateQueries({ queryKey: PORTAL_ME_QUERY_KEY }));
        return;
      }
      // A changed notice: the overview loads again, with the current notice.
      if (isNoticeChanged(error) || (phone && action === "grant")) {
        void queryClient.invalidateQueries({ queryKey: PORTAL_ME_QUERY_KEY });
      }
    },
    // A withdrawal hides the evaluations, also when its reply was lost. A reset, not an
    // invalidation: what was on screen goes at once, even when the next read fails.
    onSettled: (_result, error) => {
      if (!isNotSent(error) && !isSignedOutOfPortal(error) && !isPortalSessionChanged(error)) {
        void queryClient.resetQueries({ queryKey: PORTAL_APPLICATIONS_QUERY_KEY });
      }
    },
  });

  const phoneReceipt = phone ? grants?.receipts[purpose] : null;
  const active = state.status === "active";
  const action: ConsentDecisionAction = active ? "withdraw" : "grant";
  const title = t(`privacy.purposes.${purpose}.title`);
  const failure = (() => {
    if (!mutation.isError || isSignedOutOfPortal(mutation.error) || isPortalSessionChanged(mutation.error)) {
      return null;
    }
    if (isNotSent(mutation.error)) {
      return { testId: `consent-error-${purpose}`, text: t("errors.notSent") };
    }
    if (isNoticeChanged(mutation.error)) {
      return { testId: `consent-notice-changed-${purpose}`, text: t("privacy.consents.noticeChanged") };
    }
    if (isErasureScheduled(mutation.error)) {
      return { testId: `consent-erasure-scheduled-${purpose}`, text: t("privacy.consents.erasureScheduled") };
    }
    const unknown = isCandidateWriteOutcomeUnknown(mutation.error);
    // Once a read shows the lost decision, "send it again" would name the opposite action.
    if (unknown && !lost) return null;
    return { testId: `consent-error-${purpose}`, text: t(`privacy.consents.${unknown ? "unconfirmed" : "failed"}`) };
  })();

  return (
    <article
      data-testid={`consent-card-${purpose}`}
      data-status={unsettled ? "unconfirmed" : state.status}
      aria-labelledby={`consent-${purpose}-title`}
      className="bg-card text-card-foreground flex flex-col gap-4 shadow-card rounded-xl border p-5"
    >
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-0 flex-col gap-1">
          <h3 id={`consent-${purpose}-title`} className="font-display text-base font-semibold tracking-tight">
            {title}
          </h3>
          <p className="text-muted-foreground text-sm">{t(`privacy.purposes.${purpose}.summary`)}</p>
        </div>
        {unsettled ? (
          <Badge variant="outline" data-testid={`consent-status-${purpose}`} data-status="unconfirmed">
            {t("privacy.consents.statusUnconfirmed")}
          </Badge>
        ) : (
          <ConsentStatusBadge status={state.status} testId={`consent-status-${purpose}`} />
        )}
      </header>
      <NoticeText
        text={notice.text}
        lang={noticeLocale}
        testId={`consent-notice-${purpose}`}
        label={t("privacy.consents.noticeLabel", { purpose: title })}
        headingOffset={3}
      />
      <dl className="text-muted-foreground flex flex-wrap gap-x-6 gap-y-1 text-xs">
        <div className="flex items-baseline gap-1.5">
          <dt>{t("privacy.consents.noticeVersion")}</dt>
          <dd className={MONO_CLASSES} data-testid={`consent-notice-version-${purpose}`} {...USER_CONTENT}>
            {notice.version}
          </dd>
        </div>
        {state.since && !unsettled ? (
          <div className="flex items-baseline gap-1.5">
            <dt>{t("privacy.consents.since")}</dt>
            <dd className={MONO_CLASSES} data-testid={`consent-since-${purpose}`} {...USER_CONTENT}>
              {formatDate(state.since)}
            </dd>
          </div>
        ) : null}
        {!phone && active && !unsettled && state.expires_at ? (
          <div className="flex items-baseline gap-1.5">
            <dt>{t("privacy.consents.expires")}</dt>
            <dd className={MONO_CLASSES} data-testid={`consent-expires-${purpose}`} {...USER_CONTENT}>
              {formatDate(state.expires_at)}
            </dd>
          </div>
        ) : null}
      </dl>
      <div role="alert" aria-live="assertive">
        {failure ? (
          <AuthNotice testId={failure.testId} tone="error">
            <p>{failure.text}</p>
          </AuthNotice>
        ) : null}
      </div>
      {phoneReceipt && active && phoneReceipt.consent_id === state.receipt_id ? (
        <section aria-live="polite" className="grid min-w-0 gap-2" data-testid={`phone-receipt-${purpose}`}>
          <h4 className="font-display font-semibold">{t("privacy.receipt.title")}</h4>
          <ReceiptDetails receipt={phoneReceipt} />
        </section>
      ) : null}
      <footer className="flex flex-wrap items-center justify-between gap-3">
        {!phone && state.receipt_id ? (
          <Link
            to="/privacy/$organizationSlug/receipts/$consentId"
            params={{ organizationSlug, consentId: state.receipt_id }}
            data-testid={`consent-receipt-link-${purpose}`}
            className="text-foreground focus-visible:ring-ring/50 inline-flex items-center gap-1.5 rounded-sm text-sm font-medium underline-offset-4 outline-hidden hover:underline focus-visible:ring-[3px]"
          >
            <FileText size={16} strokeWidth={1.75} aria-hidden="true" />
            {t("privacy.consents.viewReceipt")}
          </Link>
        ) : (
          <span />
        )}
        {active || !phone || phone.canGrant ? (
          <Button
            variant={active ? "outline" : "default"}
            data-testid={`consent-${action}-${purpose}`}
            disabled={mutation.isPending || unread}
            onClick={() => mutation.mutate(action)}
            aria-describedby={`consent-${purpose}-title`}
          >
            {mutation.isPending
              ? t(active ? "privacy.consents.withdrawing" : "privacy.consents.granting")
              : t(active ? "privacy.consents.withdraw" : "privacy.consents.grant")}
          </Button>
        ) : null}
      </footer>
    </article>
  );
}
