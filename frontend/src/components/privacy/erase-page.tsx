import { useEffect, useState } from "react";

import { type UseMutationResult, useMutation, useQueryClient } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";

import { CircleAlert, Mail, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import {
  type ErasureReceipt,
  endPortalSession,
  eraseMyData,
  isErasureRefused,
  isPortalSessionChanged,
  isRecentSignInRequired,
  isSignedOutOfPortal,
  PORTAL_ME_QUERY_KEY,
  type PortalMe,
  requestPortalLink,
} from "@/lib/portal";
import { clearPortalSessionRecord } from "@/lib/portal-session";

import { MONO_CLASSES, USER_CONTENT, useFormatDate } from "./portal-format";
import { PortalMeGate } from "./portal-me-gate";
import { PortalBackLink, PortalPageHeader, PortalRow, PortalSection } from "./portal-section";
import { useLeavePortal } from "./use-leave-portal";

/** What erasure removes and what it keeps (spec §5.8), in the order the page lists them. */
const REMOVED = ["record", "messages", "evaluations", "files", "sessions"] as const;
const KEPT = ["counts", "consents", "requests", "audit"] as const;

import { assertOnline, isNotSent, onlineWrites } from "@/lib/not-sent";

import { type Erased, ErasureReceiptView } from "./erasure-receipt";
import { ErasureScheduledView, ErasureUnknownView, ErasureWaitingView, UnconfirmedNotice } from "./erasure-states";
/**
 * `/privacy/{organization_slug}/erase` (spec §7.6, §9 S8 AC 2, R2): what erasure removes and keeps,
 * a confirmation step before anything happens, a new link when the portal session is older than 15
 * minutes, and then the receipt, or the scheduled date under a legal hold.
 *
 * The erasure sends the session reference of the overview this page shows. A completed erasure
 * ends the portal session on the server, so the page keeps the receipt from the API's answer and
 * forgets everything else the portal loaded.
 *
 * The erasure and its result live here, above the overview gate: the erasure ends the session, so
 * an overview read can answer `401` before the erasure's own answer arrives, or after it is lost.
 * Neither may replace the page with one that says nothing was changed.
 */
export function ErasePage() {
  const { organizationSlug } = useParams({ from: "/privacy/$organizationSlug/erase" });
  const { t } = useTranslation();
  const [erased, setErased] = useState<Erased | null>(null);
  // The overview an open confirmation started with. It lives above the overview gate: a page that
  // is replaced while another session takes over still knows which session the action began in.
  const [pinned, setPinned] = useState<PortalMe | null>(null);
  // The scheduled erasure this page was answered with, and the session it belongs to.
  const [scheduled, setScheduled] = useState<Scheduled | null>(null);
  // An attempt's answer was lost: it may have erased the data and ended the session.
  const [lostAttempt, setLostAttempt] = useState(false);
  // A later attempt answered that the session is over: nothing more can be learned here.
  const [ended, setEnded] = useState(false);
  const queryClient = useQueryClient();
  const leavePortal = useLeavePortal(organizationSlug);
  // An erasure whose answer was lost stays unknown, whatever a later offline attempt does.
  const [write] = useState(() => onlineWrites((error) => !isErasureRefused(error)));
  const erase = useMutation({
    // The reference of the overview the person confirmed, whatever session is current now.
    mutationFn: ({ session }: Attempt) => write(() => eraseMyData(session)),
    onSuccess: (receipt, { session, organizationName }) => {
      setPinned(null);
      setLostAttempt(false);
      if (receipt.status === "completed") {
        clearPortalSessionRecord();
        endPortalSession(queryClient);
        setErased({ receipt, organizationName });
        return;
      }
      setScheduled({ receipt, session });
      // Every consent was withdrawn and the request is listed: the overview loads again.
      void queryClient.invalidateQueries({ queryKey: PORTAL_ME_QUERY_KEY });
    },
    onError: (error) => {
      if (isSignedOutOfPortal(error) || isPortalSessionChanged(error)) {
        if (lostAttempt) {
          // The lost attempt may be what ended the session: its result stays unconfirmed.
          setPinned(null);
          setEnded(true);
          return;
        }
        // Another session is current, or none: discard this overview and its action. The home
        // page shows the translated state and needs a fresh overview and a new action.
        leavePortal(isPortalSessionChanged(error) ? "session-changed" : "session-ended");
        return;
      }
      if (isRecentSignInRequired(error)) {
        setPinned(null);
      } else if (!isErasureRefused(error) && !isNotSent(error)) {
        setLostAttempt(true);
      }
    },
  });

  if (erased) {
    return <ErasureReceiptView organizationSlug={organizationSlug} erased={erased} />;
  }
  if (ended) {
    return <ErasureUnknownView organizationSlug={organizationSlug} />;
  }
  const unsettled = erase.isPending || lostAttempt;
  return (
    <PortalMeGate
      organizationSlug={organizationSlug}
      testId="page-privacy-erase"
      title={t("privacy.erase.title")}
      held={
        scheduled
          ? {
              session: scheduled.session,
              // Another session's overview is its own page; only a session that ended is replaced.
              onlySignedOut: true,
              fallback: <ScheduledAnswer organizationSlug={organizationSlug} scheduled={scheduled} />,
            }
          : unsettled && erase.variables
            ? {
                session: erase.variables.session,
                fallback: lostAttempt ? (
                  <ErasureUnknownView organizationSlug={organizationSlug} />
                ) : (
                  <ErasureWaitingView />
                ),
              }
            : null
      }
    >
      {(me) => (
        <EraseView
          // A new session starts a new page: no result, link or scheduled state of the previous one carries over.
          key={me.session_reference}
          organizationSlug={organizationSlug}
          me={me}
          pinned={pinned}
          setPinned={setPinned}
          erase={erase}
          scheduled={scheduled}
          forgetScheduled={() => setScheduled(null)}
        />
      )}
    </PortalMeGate>
  );
}

/** One confirmed erasure: the session it was confirmed in, and the name its receipt shows. */
type Attempt = { session: string; organizationName: string };

type Scheduled = { receipt: ErasureReceipt; session: string };

/** The date is the request's own `execute_after`, never a copy of the hold's end. */
function ScheduledAnswer({ organizationSlug, scheduled }: { organizationSlug: string; scheduled: Scheduled }) {
  return (
    <ErasureScheduledView
      organizationSlug={organizationSlug}
      requestId={scheduled.receipt.request_id}
      known={{ executeAfter: scheduled.receipt.execute_after ?? null }}
    />
  );
}

function EraseView({
  organizationSlug,
  me,
  pinned,
  setPinned,
  erase,
  scheduled,
  forgetScheduled,
}: {
  organizationSlug: string;
  me: PortalMe;
  /** The overview the open confirmation started with, or `null` while it is closed. */
  pinned: PortalMe | null;
  setPinned: (pinned: PortalMe | null) => void;
  erase: UseMutationResult<ErasureReceipt, Error, Attempt>;
  scheduled: Scheduled | null;
  forgetScheduled: () => void;
}) {
  const { t } = useTranslation();
  const leavePortal = useLeavePortal(organizationSlug);
  const formatDate = useFormatDate();
  // The confirmation shows the overview it opened with: its rows and its reference are the
  // action's, whatever a later refresh of the live overview answers (spec §7.6, S8b).
  const confirming = pinned !== null;
  const email = me.candidate.email;
  const holdUntil = me.profile.legal_hold_until ?? null;
  const underHold = holdUntil !== null && new Date(holdUntil).getTime() > Date.now();
  const sessionChanged = pinned !== null && pinned.session_reference !== me.session_reference;
  useEffect(() => {
    if (!sessionChanged) {
      return;
    }
    // Another session is current: the action that was started is dropped, never sent with the new reference.
    setPinned(null);
    leavePortal("session-changed");
  }, [sessionChanged, setPinned, leavePortal]);
  const newLink = useMutation({
    // The request never rejects, so offline it would show the confirmation for a request never sent.
    mutationFn: async (email: string) => {
      assertOnline();
      await requestPortalLink({ organization_slug: organizationSlug, email });
    },
  });

  // Another candidate's session: the earlier result must not come back when this one ends.
  const replacedSchedule = scheduled !== null && scheduled.session !== me.session_reference;
  useEffect(() => {
    if (replacedSchedule) {
      forgetScheduled();
    }
  }, [replacedSchedule, forgetScheduled]);

  if (scheduled && !replacedSchedule) {
    return <ScheduledAnswer organizationSlug={organizationSlug} scheduled={scheduled} />;
  }
  const pending = me.requests.find((request) => request.kind === "erasure" && request.status === "scheduled");
  if (pending) {
    return <ErasureScheduledView organizationSlug={organizationSlug} requestId={pending.id} known={null} />;
  }

  const shown = pinned ?? me;
  // A refusal of another session's attempt says nothing about this one.
  const answered = erase.isError && erase.variables?.session === shown.session_reference;
  const recentSignIn = answered && isRecentSignInRequired(erase.error);
  const failed = answered && !recentSignIn;
  // "Nothing was erased" only after a definitive refusal; a lost answer leaves the result unknown.
  const failure = !failed
    ? null
    : isNotSent(erase.error)
      ? "notSent"
      : isErasureRefused(erase.error)
        ? "refused"
        : "unconfirmed";

  return (
    <section
      data-testid="privacy-erase"
      data-hold={underHold ? "legal-hold" : "none"}
      aria-labelledby="privacy-erase-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalBackLink organizationSlug={organizationSlug} testId="privacy-erase-back" />
      <PortalPageHeader
        id="privacy-erase-title"
        title={t("privacy.erase.title")}
        description={t("privacy.erase.description")}
      />

      <div className="grid gap-4 sm:grid-cols-2">
        <PortalSection id="privacy-erase-removed" title={t("privacy.erase.removedTitle")}>
          <ul className="bg-card text-card-foreground flex list-disc flex-col gap-2 shadow-card rounded-xl border py-4 pr-4 pl-9 text-sm">
            {REMOVED.map((item) => (
              <li key={item} data-testid={`privacy-erase-removed-${item}`}>
                {t(`privacy.erase.removed.${item}`)}
              </li>
            ))}
          </ul>
        </PortalSection>
        <PortalSection id="privacy-erase-kept" title={t("privacy.erase.keptTitle")}>
          <ul className="bg-card text-card-foreground flex list-disc flex-col gap-2 shadow-card rounded-xl border py-4 pr-4 pl-9 text-sm">
            {KEPT.map((item) => (
              <li key={item} data-testid={`privacy-erase-kept-${item}`}>
                {t(`privacy.erase.kept.${item}`)}
              </li>
            ))}
          </ul>
        </PortalSection>
      </div>

      {underHold && holdUntil ? (
        <AuthNotice testId="privacy-erase-hold">
          <p className="font-medium">{t("privacy.erase.holdTitle")}</p>
          <p>{t("privacy.erase.holdDescription")}</p>
          <p>
            <span className="text-muted-foreground">{t("privacy.erase.holdUntil")}</span>{" "}
            <span className={MONO_CLASSES} data-testid="privacy-erase-hold-until" {...USER_CONTENT}>
              {formatDate(holdUntil)}
            </span>
          </p>
        </AuthNotice>
      ) : null}
      <p className="text-muted-foreground text-sm" data-testid="privacy-erase-recent-sign-in-rule">
        {t("privacy.erase.recentSignInRule")}
      </p>

      <div role="alert" aria-live="assertive">
        {recentSignIn ? (
          <AuthNotice testId="privacy-erase-recent-sign-in">
            <p className="font-medium">{t("privacy.erase.recentSignInTitle")}</p>
            <p>{t("privacy.erase.recentSignInDescription")}</p>
          </AuthNotice>
        ) : null}
        {failure === "refused" ? (
          <AuthNotice testId="privacy-erase-error" tone="error">
            <p>{t("privacy.erase.failed")}</p>
          </AuthNotice>
        ) : null}
        {failure === "notSent" ? (
          <AuthNotice testId="privacy-erase-not-sent" tone="error">
            <p>{t("errors.notSent")}</p>
          </AuthNotice>
        ) : null}
        {failure === "unconfirmed" ? <UnconfirmedNotice organizationSlug={organizationSlug} /> : null}
      </div>
      <div className="empty:hidden" role="alert">
        {newLink.isError ? (
          <AuthNotice testId="privacy-erase-link-offline" tone="error">
            <p>{t("privacy.request.offline")}</p>
          </AuthNotice>
        ) : null}
      </div>
      <div role="status" aria-live="polite">
        {newLink.isSuccess ? (
          <AuthNotice testId="privacy-erase-link-sent">
            <p className="font-medium">{t("privacy.request.sentTitle")}</p>
            <p>{t("privacy.erase.linkSentDescription")}</p>
          </AuthNotice>
        ) : null}
      </div>

      <div className="flex flex-wrap justify-end gap-2">
        {recentSignIn && email && !newLink.isSuccess ? (
          <Button
            variant="default"
            data-testid="privacy-erase-new-link"
            disabled={newLink.isPending}
            onClick={() => newLink.mutate(email)}
          >
            <Mail size={16} strokeWidth={1.75} aria-hidden="true" />
            {newLink.isPending ? t("privacy.request.submitting") : t("privacy.erase.newLink")}
          </Button>
        ) : null}
        {recentSignIn ? null : (
          <AlertDialog
            open={confirming}
            onOpenChange={(open) => {
              if (erase.isPending) {
                return;
              }
              setPinned(open ? me : null);
            }}
          >
            <AlertDialogTrigger asChild>
              <Button variant="outline" data-testid="privacy-erase-start">
                <Trash2 size={16} strokeWidth={1.75} aria-hidden="true" />
                {t("privacy.erase.start")}
              </Button>
            </AlertDialogTrigger>
            <AlertDialogContent data-testid="privacy-erase-dialog">
              <AlertDialogHeader>
                <AlertDialogTitle>{t("privacy.erase.confirmTitle")}</AlertDialogTitle>
                <AlertDialogDescription>
                  {underHold ? t("privacy.erase.confirmScheduled") : t("privacy.erase.confirmNow")}
                </AlertDialogDescription>
              </AlertDialogHeader>
              <dl className="bg-card text-card-foreground shadow-card rounded-xl border px-4">
                <PortalRow label={t("privacy.home.name")} testId="privacy-erase-confirm-name">
                  <span className="break-all" {...USER_CONTENT}>
                    {shown.candidate.full_name}
                  </span>
                </PortalRow>
                <PortalRow label={t("auth.fields.email")} testId="privacy-erase-confirm-email">
                  <span className="break-all" {...USER_CONTENT}>
                    {shown.candidate.email ?? ""}
                  </span>
                </PortalRow>
                <PortalRow label={t("privacy.home.organization")} testId="privacy-erase-confirm-organization">
                  <span className="break-all" {...USER_CONTENT}>
                    {shown.controller.organization_name}
                  </span>
                </PortalRow>
                <PortalRow label={t("privacy.home.businessUnit")} testId="privacy-erase-confirm-business-unit">
                  <span className="break-all" {...USER_CONTENT}>
                    {shown.controller.business_unit_name}
                  </span>
                </PortalRow>
              </dl>
              {failure ? (
                <p
                  role="alert"
                  data-testid="privacy-erase-dialog-error"
                  data-failure={failure}
                  className="text-destructive flex items-start gap-2 text-sm font-medium"
                >
                  <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
                  {failure === "notSent"
                    ? t("errors.notSent")
                    : failure === "refused"
                      ? t("privacy.erase.failed")
                      : t("privacy.erase.unconfirmedDialog")}
                </p>
              ) : null}
              <AlertDialogFooter>
                <AlertDialogCancel data-testid="privacy-erase-cancel" disabled={erase.isPending}>
                  {t("privacy.erase.cancel")}
                </AlertDialogCancel>
                <Button
                  variant="destructive"
                  data-testid="privacy-erase-confirm"
                  disabled={erase.isPending}
                  onClick={() =>
                    erase.mutate({
                      session: shown.session_reference,
                      organizationName: shown.controller.organization_name,
                    })
                  }
                >
                  {erase.isPending ? t("privacy.erase.erasing") : t("privacy.erase.confirm")}
                </Button>
              </AlertDialogFooter>
            </AlertDialogContent>
          </AlertDialog>
        )}
      </div>
    </section>
  );
}
