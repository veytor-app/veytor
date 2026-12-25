import { useLayoutEffect, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { saveJsonFile } from "@/lib/download";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import {
  confirmPortalRequest,
  endPortalSession,
  fetchPortalOverview,
  isErasureRefused,
  isPortalSessionChanged,
  isRecentSignInRequired,
  isSignedOutOfPortal,
  PORTAL_APPLICATIONS_QUERY_KEY,
  PORTAL_ME_QUERY_KEY,
  type PortalMe,
} from "@/lib/portal";
import { clearPortalSessionRecord } from "@/lib/portal-session";

import type { Erased } from "./erasure-receipt";

export function PortalConfirmation({
  id,
  kind,
  me,
  organizationSlug,
  onErased,
}: {
  id: string;
  kind: "export" | "erasure";
  me: PortalMe;
  organizationSlug: string;
  onErased: (value: Erased) => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const navigate = useNavigate();
  const pending = useRef<AbortController | null>(null);
  // The parent is keyed by the displayed session. Cancel before a replacement can paint.
  useLayoutEffect(() => () => pending.current?.abort(), []);
  function leave(notice: "session-changed" | "session-ended") {
    endPortalSession(client);
    void navigate({
      to: "/privacy/$organizationSlug",
      params: { organizationSlug },
      search: { notice },
      replace: true,
    });
  }
  // An erasure whose answer was lost stays unknown, whatever a later offline attempt does.
  const [write] = useState(() => onlineWrites((error) => kind === "erasure" && !isErasureRefused(error)));
  const action = useMutation({
    retry: false,
    gcTime: 0,
    mutationFn: () =>
      write(async () => {
        const controller = new AbortController();
        pending.current = controller;
        const { signal } = controller;
        const reference = me.session_reference;
        // A scheduled or unconfirmed erasure may have withdrawn consent. A reset, not an
        // invalidation: the evaluations on screen go at once, even when the next read fails.
        const hideEvaluations = () => {
          if (kind === "erasure") void client.resetQueries({ queryKey: PORTAL_APPLICATIONS_QUERY_KEY });
        };
        let accepted = false;
        try {
          const outcome = await confirmPortalRequest(id, kind, reference, signal);
          signal.throwIfAborted();
          accepted = true;
          // Immediate erasure revokes this session, so a second overview cannot authenticate.
          if (outcome.kind === "erasure" && outcome.receipt.status === "completed") {
            clearPortalSessionRecord();
            onErased({ receipt: outcome.receipt, organizationName: me.controller.organization_name });
            endPortalSession(client);
            return;
          }
          const current = await fetchPortalOverview(signal);
          signal.throwIfAborted();
          if (current.session_reference !== reference) {
            leave("session-changed");
            return;
          }
          if (outcome.kind === "export") saveJsonFile(outcome.file.data, outcome.file.fileName);
          client.setQueryData(PORTAL_ME_QUERY_KEY, current);
          hideEvaluations();
        } catch (error) {
          if (signal.aborted) return;
          if (isPortalSessionChanged(error)) leave("session-changed");
          else if (isSignedOutOfPortal(error)) leave("session-ended");
          else {
            if (accepted || !isErasureRefused(error)) hideEvaluations();
            throw error;
          }
        } finally {
          pending.current = null;
        }
      }),
  });
  const hold = me.profile.legal_hold_until;
  return (
    <div className="mt-2">
      {kind === "export" ? (
        <Button
          size="sm"
          variant="outline"
          data-testid={`privacy-confirm-${id}`}
          disabled={action.isPending}
          onClick={() => action.mutate()}
        >
          {t("privacy.requests.confirmExport")}
        </Button>
      ) : (
        <AlertDialog>
          <AlertDialogTrigger asChild>
            <Button size="sm" variant="outline" disabled={action.isPending} data-testid={`privacy-confirm-${id}`}>
              {t("privacy.requests.confirmErasure")}
            </Button>
          </AlertDialogTrigger>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>{t("privacy.erase.confirmTitle")}</AlertDialogTitle>
              <AlertDialogDescription>
                {hold && Date.parse(hold) > Date.now()
                  ? t("privacy.erase.confirmScheduled")
                  : t("privacy.erase.confirmNow")}
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel data-testid="privacy-confirm-cancel">{t("privacy.erase.cancel")}</AlertDialogCancel>
              <AlertDialogAction data-testid="privacy-confirm-erase" onClick={() => action.mutate()}>
                {t("privacy.erase.confirm")}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      )}
      {action.isError ? (
        <p role="alert" data-testid="privacy-confirm-error" className="mt-2 max-w-xs text-sm whitespace-normal">
          {isNotSent(action.error)
            ? t("errors.notSent")
            : kind === "export"
              ? t("privacy.export.failed")
              : isRecentSignInRequired(action.error)
                ? t("privacy.erase.recentSignInDescription")
                : t("privacy.erase.unconfirmedDescription")}
        </p>
      ) : null}
    </div>
  );
}
