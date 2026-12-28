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
import { type ExportGap, exportGap } from "@/lib/export-completeness";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import {
  confirmPortalRequest,
  endPortalSession,
  fetchPortalOverview,
  isPortalSessionChanged,
  isRecentSignInRequired,
  isSignedOutOfPortal,
  PORTAL_ME_QUERY_KEY,
  type PortalMe,
} from "@/lib/portal";

import type { ErasureConfirmation } from "./use-erasure-confirmation";

export function PortalConfirmation({
  id,
  kind,
  me,
  organizationSlug,
  erasure,
  onExported,
}: {
  id: string;
  kind: "export" | "erasure";
  me: PortalMe;
  organizationSlug: string;
  erasure: ErasureConfirmation;
  /** What the downloaded file left out. The row that asked for it is gone once it is completed. */
  onExported: (gap: ExportGap | null) => void;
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
  const [write] = useState(() => onlineWrites(() => false));
  const exporting = useMutation({
    retry: false,
    gcTime: 0,
    mutationFn: () =>
      write(async () => {
        const controller = new AbortController();
        pending.current = controller;
        const { signal } = controller;
        const reference = me.session_reference;
        try {
          const outcome = await confirmPortalRequest(id, "export", reference, signal);
          signal.throwIfAborted();
          const current = await fetchPortalOverview(signal);
          signal.throwIfAborted();
          if (current.session_reference !== reference) {
            leave("session-changed");
            return;
          }
          if (outcome.kind === "export") {
            saveJsonFile(outcome.file.data, outcome.file.fileName);
            onExported(exportGap(outcome.file.data));
          }
          client.setQueryData(PORTAL_ME_QUERY_KEY, current);
        } catch (error) {
          if (signal.aborted) return;
          if (isPortalSessionChanged(error)) leave("session-changed");
          else if (isSignedOutOfPortal(error)) leave("session-ended");
          else throw error;
        } finally {
          pending.current = null;
        }
      }),
  });
  // An erasure's state is the overview's, which outlives this row; an export's is the row's own.
  const erasing = kind === "erasure";
  const isPending = erasing ? erasure.action.isPending : exporting.isPending;
  const error = erasing ? (erasure.action.variables?.id === id ? erasure.action.error : null) : exporting.error;
  const erase = () =>
    erasure.action.mutate({
      id,
      session: me.session_reference,
      organizationName: me.controller.organization_name,
    });
  const hold = me.profile.legal_hold_until;
  return (
    <div className="mt-2">
      {kind === "export" ? (
        <Button
          size="sm"
          variant="outline"
          data-testid={`privacy-confirm-${id}`}
          disabled={isPending}
          onClick={() => exporting.mutate()}
        >
          {t("privacy.requests.confirmExport")}
        </Button>
      ) : (
        <AlertDialog>
          <AlertDialogTrigger asChild>
            <Button size="sm" variant="outline" disabled={isPending} data-testid={`privacy-confirm-${id}`}>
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
              <AlertDialogAction data-testid="privacy-confirm-erase" onClick={erase}>
                {t("privacy.erase.confirm")}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      )}
      {error ? (
        <p role="alert" data-testid="privacy-confirm-error" className="mt-2 max-w-xs text-sm whitespace-normal">
          {isNotSent(error)
            ? t("errors.notSent")
            : kind === "export"
              ? t("privacy.export.failed")
              : isRecentSignInRequired(error)
                ? t("privacy.erase.recentSignInDescription")
                : t("privacy.erase.unconfirmedDescription")}
        </p>
      ) : null}
    </div>
  );
}
