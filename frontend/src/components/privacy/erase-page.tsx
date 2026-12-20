import { useEffect, useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";

import { CircleAlert, Mail, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import { QueryError, QueryLoading } from "@/components/shell/query-status";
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
  fetchPortalRequest,
  isErasureRefused,
  isPortalSessionChanged,
  isRecentSignInRequired,
  isSignedOutOfPortal,
  PORTAL_ME_QUERY_KEY,
  type PortalMe,
  portalRequestQueryKey,
  requestPortalLink,
} from "@/lib/portal";
import { clearPortalSessionRecord } from "@/lib/portal-session";

import { MONO_CLASSES, USER_CONTENT, useFormatDate, useFormatDateTime } from "./portal-format";
import { PortalMeGate } from "./portal-me-gate";
import { PortalBackLink, PortalPageHeader, PortalRow, PortalSection } from "./portal-section";

/** What erasure removes and what it keeps (spec §5.8), in the order the page lists them. */
const REMOVED = ["record", "messages", "evaluations", "files", "sessions"] as const;
const KEPT = ["counts", "consents", "requests", "audit"] as const;

/** A completed erasure: the receipt the API answered with, and who held the data. */
type Erased = { receipt: ErasureReceipt; organizationName: string };

/**
 * `/privacy/{organization_slug}/erase` (spec §7.6, §9 S8 AC 2, R2): what erasure removes and keeps,
 * a confirmation step before anything happens, a new link when the portal session is older than 15
 * minutes, and then the receipt, or the scheduled date under a legal hold.
 *
 * The erasure sends the session reference of the overview this page shows. A completed erasure
 * ends the portal session on the server, so the page keeps the receipt from the API's answer and
 * forgets everything else the portal loaded.
 */
export function ErasePage() {
  const { organizationSlug } = useParams({ from: "/privacy/$organizationSlug/erase" });
  const { t } = useTranslation();
  const [erased, setErased] = useState<Erased | null>(null);
  // The overview an open confirmation started with. It lives above the overview gate: a page that
  // is replaced while another session takes over still knows which session the action began in.
  const [pinned, setPinned] = useState<PortalMe | null>(null);

  if (erased) {
    return <ErasureReceiptView organizationSlug={organizationSlug} erased={erased} />;
  }
  return (
    <PortalMeGate organizationSlug={organizationSlug} testId="page-privacy-erase" title={t("privacy.erase.title")}>
      {(me) => (
        <EraseView
          // A new session starts a new page: no result, link or scheduled state of the previous one carries over.
          key={me.session_reference}
          organizationSlug={organizationSlug}
          me={me}
          pinned={pinned}
          setPinned={setPinned}
          onErased={setErased}
        />
      )}
    </PortalMeGate>
  );
}

function EraseView({
  organizationSlug,
  me,
  pinned,
  setPinned,
  onErased,
}: {
  organizationSlug: string;
  me: PortalMe;
  /** The overview the open confirmation started with, or `null` while it is closed. */
  pinned: PortalMe | null;
  setPinned: (pinned: PortalMe | null) => void;
  onErased: (erased: Erased) => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const formatDate = useFormatDate();
  // The confirmation shows the overview it opened with: its rows and its reference are the
  // action's, whatever a later refresh of the live overview answers (spec §7.6, S8b).
  const confirming = pinned !== null;
  const [scheduled, setScheduled] = useState<ErasureReceipt | null>(null);
  const email = me.candidate.email;
  const holdUntil = me.profile.legal_hold_until ?? null;
  const underHold = holdUntil !== null && new Date(holdUntil).getTime() > Date.now();
  const erase = useMutation({
    // The reference of the overview on screen, whatever session is current now.
    mutationFn: () => eraseMyData((pinned ?? me).session_reference),
    onSuccess: (receipt) => {
      setPinned(null);
      if (receipt.status === "completed") {
        clearPortalSessionRecord();
        endPortalSession(queryClient);
        onErased({ receipt, organizationName: (pinned ?? me).controller.organization_name });
        return;
      }
      setScheduled(receipt);
      // Every consent was withdrawn and the request is listed: the overview loads again.
      void queryClient.invalidateQueries({ queryKey: PORTAL_ME_QUERY_KEY });
    },
    onError: (error) => {
      if (isSignedOutOfPortal(error) || isPortalSessionChanged(error)) {
        // Another session is current, or none: discard this overview and its action. The home
        // page shows the translated state and needs a fresh overview and a new action.
        endPortalSession(queryClient);
        void navigate({
          to: "/privacy/$organizationSlug",
          params: { organizationSlug },
          search: { notice: isPortalSessionChanged(error) ? "session-changed" : "session-ended" },
          replace: true,
        });
        return;
      }
      if (isRecentSignInRequired(error)) {
        setPinned(null);
      }
    },
  });
  const sessionChanged = pinned !== null && pinned.session_reference !== me.session_reference;
  useEffect(() => {
    if (!sessionChanged) {
      return;
    }
    // Another session is current: the action that was started is dropped, never sent with the new reference.
    setPinned(null);
    endPortalSession(queryClient);
    void navigate({
      to: "/privacy/$organizationSlug",
      params: { organizationSlug },
      search: { notice: "session-changed" },
      replace: true,
    });
  }, [sessionChanged, setPinned, queryClient, navigate, organizationSlug]);
  const newLink = useMutation({
    mutationFn: (email: string) => requestPortalLink({ organization_slug: organizationSlug, email }),
  });

  const pending = me.requests.find((request) => request.kind === "erasure" && request.status === "scheduled");
  if (scheduled || pending) {
    // The date is the request's own `execute_after`, never a copy of the hold's end.
    return (
      <ErasureScheduledView
        organizationSlug={organizationSlug}
        requestId={scheduled?.request_id ?? pending?.id ?? ""}
        known={scheduled ? { executeAfter: scheduled.execute_after ?? null } : null}
      />
    );
  }

  const shown = pinned ?? me;
  const recentSignIn = erase.isError && isRecentSignInRequired(erase.error);
  const failed = erase.isError && !recentSignIn;
  // "Nothing was erased" only after a definitive refusal; a lost answer leaves the result unknown.
  const failure = failed ? (isErasureRefused(erase.error) ? "refused" : "unconfirmed") : null;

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
          <ul className="bg-card text-card-foreground flex list-disc flex-col gap-2 rounded-md border py-4 pr-4 pl-9 text-sm">
            {REMOVED.map((item) => (
              <li key={item} data-testid={`privacy-erase-removed-${item}`}>
                {t(`privacy.erase.removed.${item}`)}
              </li>
            ))}
          </ul>
        </PortalSection>
        <PortalSection id="privacy-erase-kept" title={t("privacy.erase.keptTitle")}>
          <ul className="bg-card text-card-foreground flex list-disc flex-col gap-2 rounded-md border py-4 pr-4 pl-9 text-sm">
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
        {failure === "unconfirmed" ? (
          <AuthNotice testId="privacy-erase-unconfirmed" tone="error">
            <p className="font-medium">{t("privacy.erase.unconfirmedTitle")}</p>
            <p>{t("privacy.erase.unconfirmedDescription")}</p>
            <p>
              <Link
                to="/privacy/$organizationSlug"
                params={{ organizationSlug }}
                data-testid="privacy-erase-unconfirmed-check"
                // The cached overview predates the erasure: the home page reads it again.
                onClick={() => void queryClient.resetQueries({ queryKey: PORTAL_ME_QUERY_KEY })}
                className="text-foreground focus-visible:ring-ring/50 rounded-sm font-medium underline underline-offset-4 outline-hidden focus-visible:ring-[3px]"
              >
                {t("privacy.erase.unconfirmedCheck")}
              </Link>
            </p>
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
              <dl className="bg-card text-card-foreground rounded-md border px-4">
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
                  {failure === "refused" ? t("privacy.erase.failed") : t("privacy.erase.unconfirmedDialog")}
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
                  onClick={() => erase.mutate()}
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

/** The receipt of a completed erasure, from the API's answer: the session and the data are gone. */
function ErasureReceiptView({ organizationSlug, erased }: { organizationSlug: string; erased: Erased }) {
  const { t } = useTranslation();
  const formatDateTime = useFormatDateTime();
  const { receipt, organizationName } = erased;
  return (
    <section
      data-testid="privacy-erasure-receipt"
      data-status={receipt.status}
      aria-labelledby="privacy-erasure-receipt-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalPageHeader
        id="privacy-erasure-receipt-title"
        title={t("privacy.erase.receiptTitle")}
        description={t("privacy.erase.receiptDescription")}
      />
      <dl className="bg-card text-card-foreground rounded-md border px-5 py-2">
        <PortalRow label={t("privacy.home.organization")} testId="privacy-erasure-receipt-organization">
          <span {...USER_CONTENT}>{organizationName}</span>
        </PortalRow>
        {receipt.erased_at ? (
          <PortalRow label={t("privacy.erase.erasedAt")} testId="privacy-erasure-receipt-erased-at">
            <span className={MONO_CLASSES} {...USER_CONTENT}>
              {formatDateTime(receipt.erased_at)}
            </span>
          </PortalRow>
        ) : null}
        <PortalRow label={t("privacy.receipt.receiptId")} testId="privacy-erasure-receipt-id">
          <span className={`${MONO_CLASSES} break-all`} {...USER_CONTENT}>
            {receipt.request_id}
          </span>
        </PortalRow>
      </dl>
      <p className="text-muted-foreground text-sm" data-testid="privacy-erasure-receipt-signed-out">
        {t("privacy.erase.receiptSignedOut")}
      </p>
      <PortalBackLink organizationSlug={organizationSlug} testId="privacy-erasure-receipt-back" />
    </section>
  );
}

/** An erasure that waits for the end of a legal hold: the date is the request's own `execute_after`. */
function ErasureScheduledView({
  organizationSlug,
  requestId,
  known,
}: {
  organizationSlug: string;
  requestId: string;
  /** The date of the erasure the API just answered with; `null` when the page is read on a return visit. */
  known: { executeAfter: string | null } | null;
}) {
  const { t } = useTranslation();
  const formatDate = useFormatDate();
  const request = useQuery({
    queryKey: portalRequestQueryKey(requestId),
    queryFn: ({ signal }) => fetchPortalRequest(requestId, signal),
    enabled: known === null && requestId !== "",
    // The date is fixed when the erasure is scheduled, but a visit always reads it afresh.
    staleTime: 0,
    refetchOnMount: "always",
  });
  const executeAfter = known
    ? known.executeAfter
    : request.data && "execute_after" in request.data
      ? (request.data.execute_after ?? null)
      : null;

  return (
    <section
      data-testid="privacy-erasure-scheduled"
      aria-labelledby="privacy-erasure-scheduled-title"
      className="flex w-full max-w-3xl flex-col gap-6"
    >
      <PortalBackLink organizationSlug={organizationSlug} testId="privacy-erase-back" />
      <PortalPageHeader
        id="privacy-erasure-scheduled-title"
        title={t("privacy.erase.scheduledTitle")}
        description={t("privacy.erase.scheduledDescription")}
      />
      <dl className="bg-card text-card-foreground rounded-md border px-5 py-2">
        <PortalRow label={t("privacy.erase.scheduledFor")} testId="privacy-erasure-scheduled-date">
          {known === null && request.isError ? (
            <QueryError
              error={request.error}
              testId="privacy-erasure-scheduled-date-error"
              message={t("privacy.home.loadFailed")}
              retryLabel={t("privacy.home.retry")}
              onRetry={() => void request.refetch()}
            />
          ) : known === null && request.isPending ? (
            <QueryLoading testId="privacy-erasure-scheduled-date-loading" label={t("privacy.home.loading")} />
          ) : executeAfter ? (
            <span className={MONO_CLASSES} {...USER_CONTENT}>
              {formatDate(executeAfter)}
            </span>
          ) : null}
        </PortalRow>
        <PortalRow label={t("privacy.receipt.receiptId")} testId="privacy-erasure-scheduled-id">
          <span className={`${MONO_CLASSES} break-all`} {...USER_CONTENT}>
            {requestId}
          </span>
        </PortalRow>
      </dl>
    </section>
  );
}
