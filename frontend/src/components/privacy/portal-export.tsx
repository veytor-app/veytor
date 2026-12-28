import { useEffect, useRef } from "react";

import { useMutation } from "@tanstack/react-query";

import { Download } from "lucide-react";
import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import { Button } from "@/components/ui/button";
import { saveJsonFile } from "@/lib/download";
import { type ExportGap, exportGap } from "@/lib/export-completeness";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { fetchPortalExport, fetchPortalMe, isPortalSessionChanged, isSignedOutOfPortal } from "@/lib/portal";

import { IncompleteExport } from "./incomplete-export";
import { RightRow } from "./right-row";
import { useLeavePortal } from "./use-leave-portal";

type ExportOutcome =
  | { kind: "saved"; fileName: string; gap: ExportGap | null }
  | { kind: "cancelled" }
  | { kind: "session-changed" };

/**
 * "Download my data" (spec §7.5, §9 R1): the candidate's export, as a file.
 *
 * - The request names the session of the overview this page was rendered from.
 * - It is cancelled when the page unmounts, and when the overview's session changes under it.
 * - The session is read again before the file is saved. The file is saved only when it is still
 *   the one that asked; otherwise the answer is dropped and the page shows the changed-session
 *   state, which offers no retry: the next export needs a fresh overview and a new action.
 * - The mutation keeps the file name, never the document.
 */
export function PortalExport({
  organizationSlug,
  sessionReference,
}: {
  organizationSlug: string;
  sessionReference: string;
}) {
  const { t } = useTranslation();

  const leavePortal = useLeavePortal(organizationSlug);
  const pending = useRef<AbortController | null>(null);

  // Runs when the page unmounts or its overview's session changes: the export on its way is for a
  // page that is gone, so it stops and saves nothing.
  // biome-ignore lint/correctness/useExhaustiveDependencies: the reference only scopes the cleanup to its session.
  useEffect(() => () => pending.current?.abort(), [sessionReference]);

  const download = useMutation<ExportOutcome, Error, AbortController>({
    mutationFn: async (controller) => {
      assertOnline();
      try {
        if (controller.signal.aborted) {
          return { kind: "cancelled" };
        }
        const file = await fetchPortalExport(sessionReference, controller.signal);
        const current = await fetchPortalMe(controller.signal);
        if (controller.signal.aborted) {
          return { kind: "cancelled" };
        }
        if (current.session_reference !== sessionReference) {
          return { kind: "session-changed" };
        }
        saveJsonFile(file.data, file.fileName);
        return { kind: "saved", fileName: file.fileName, gap: exportGap(file.data) };
      } catch (error) {
        if (controller.signal.aborted) {
          return { kind: "cancelled" };
        }
        throw error;
      } finally {
        if (pending.current === controller) {
          pending.current = null;
        }
      }
    },
    gcTime: 0,
    onSuccess: (outcome) => {
      if (outcome.kind === "session-changed") {
        leavePortal("session-changed");
      }
    },
    onError: (error) => {
      if (isPortalSessionChanged(error)) {
        leavePortal("session-changed");
      } else if (isSignedOutOfPortal(error)) {
        leavePortal("session-ended");
      }
    },
  });

  const saved = download.data?.kind === "saved" ? download.data : null;
  const failed = download.isError && !isPortalSessionChanged(download.error) && !isSignedOutOfPortal(download.error);

  return (
    <RightRow
      testId="privacy-export"
      title={t("privacy.export.title")}
      description={t("privacy.export.description")}
      action={
        <Button
          variant="outline"
          data-testid="privacy-export-download"
          disabled={download.isPending}
          onClick={() => {
            const controller = new AbortController();
            pending.current = controller;
            download.mutate(controller);
          }}
        >
          <Download size={16} strokeWidth={1.75} aria-hidden="true" />
          {download.isPending ? t("privacy.export.downloading") : t("privacy.export.download")}
        </Button>
      }
    >
      <div className="empty:hidden" role="status" aria-live="polite">
        {saved ? (
          <AuthNotice testId="privacy-export-done">
            <p>{t("privacy.export.done", { file: saved.fileName })}</p>
            {saved.gap ? (
              <p>
                <IncompleteExport audience="candidate" gap={saved.gap} />
              </p>
            ) : null}
          </AuthNotice>
        ) : null}
      </div>
      <div className="empty:hidden" role="alert" aria-live="assertive">
        {failed ? (
          <AuthNotice testId="privacy-export-error" tone="error">
            <p>{t(isNotSent(download.error) ? "errors.notSent" : "privacy.export.failed")}</p>
          </AuthNotice>
        ) : null}
      </div>
    </RightRow>
  );
}
