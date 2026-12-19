import { useEffect, useRef } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { Download } from "lucide-react";
import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import { Button } from "@/components/ui/button";
import { saveJsonFile } from "@/lib/download";
import {
  endPortalSession,
  fetchPortalExport,
  fetchPortalMe,
  isPortalSessionChanged,
  isSignedOutOfPortal,
} from "@/lib/portal";

type ExportOutcome = { kind: "saved"; fileName: string } | { kind: "cancelled" } | { kind: "session-changed" };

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
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const pending = useRef<AbortController | null>(null);

  // Runs when the page unmounts or its overview's session changes: the export on its way is for a
  // page that is gone, so it stops and saves nothing.
  // biome-ignore lint/correctness/useExhaustiveDependencies: the reference only scopes the cleanup to its session.
  useEffect(() => () => pending.current?.abort(), [sessionReference]);

  function leave(notice: "session-changed" | "session-ended") {
    endPortalSession(queryClient);
    void navigate({
      to: "/privacy/$organizationSlug",
      params: { organizationSlug },
      search: { notice },
      replace: true,
    });
  }

  const download = useMutation<ExportOutcome>({
    mutationFn: async () => {
      const controller = new AbortController();
      pending.current = controller;
      try {
        const file = await fetchPortalExport(sessionReference, controller.signal);
        const current = await fetchPortalMe(controller.signal);
        if (controller.signal.aborted) {
          return { kind: "cancelled" };
        }
        if (current.session_reference !== sessionReference) {
          return { kind: "session-changed" };
        }
        saveJsonFile(file.data, file.fileName);
        return { kind: "saved", fileName: file.fileName };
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
        leave("session-changed");
      }
    },
    onError: (error) => {
      if (isPortalSessionChanged(error)) {
        leave("session-changed");
      } else if (isSignedOutOfPortal(error)) {
        leave("session-ended");
      }
    },
  });

  const saved = download.data?.kind === "saved" ? download.data : null;
  const failed = download.isError && !isPortalSessionChanged(download.error) && !isSignedOutOfPortal(download.error);

  return (
    <section
      aria-labelledby="privacy-export-title"
      data-testid="privacy-export"
      className="bg-card text-card-foreground flex flex-col gap-3 rounded-md border p-5"
    >
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div className="flex min-w-0 flex-1 flex-col gap-1">
          <h2 id="privacy-export-title" className="font-display text-base font-semibold tracking-tight">
            {t("privacy.export.title")}
          </h2>
          <p className="text-muted-foreground text-sm">{t("privacy.export.description")}</p>
        </div>
        <Button
          variant="outline"
          data-testid="privacy-export-download"
          disabled={download.isPending}
          onClick={() => download.mutate()}
        >
          <Download size={16} strokeWidth={1.75} aria-hidden="true" />
          {download.isPending ? t("privacy.export.downloading") : t("privacy.export.download")}
        </Button>
      </div>
      <div role="status" aria-live="polite">
        {saved ? (
          <AuthNotice testId="privacy-export-done">
            <p>{t("privacy.export.done", { file: saved.fileName })}</p>
          </AuthNotice>
        ) : null}
      </div>
      <div role="alert" aria-live="assertive">
        {failed ? (
          <AuthNotice testId="privacy-export-error" tone="error">
            <p>{t("privacy.export.failed")}</p>
          </AuthNotice>
        ) : null}
      </div>
    </section>
  );
}
