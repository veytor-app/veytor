import { useRef, useState } from "react";

import { onlineManager, useIsMutating, useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { apiClient } from "@/lib/api-client";
import {
  CANDIDATES_QUERY_KEY,
  type Candidate,
  candidateWriteMutationKey,
  PRIVACY_REQUESTS_QUERY_KEY,
  type PrivacyRequest,
} from "@/lib/candidates";
import { saveJsonFile } from "@/lib/download";
import { type ExportGap, exportGap } from "@/lib/export-completeness";
import { erasureOutcome, matchesStaffExport } from "@/lib/recorded-request";
import { bindToIdentity } from "@/lib/session";

import { CandidateName } from "./candidate-name";

export type Completion = "completed" | "scheduled" | "downloaded" | "uncertain" | "notSent";

export function RequestCompletion({
  candidate,
  request,
  onResult,
}: {
  candidate: Candidate;
  request: PrivacyRequest;
  onResult: (result: Completion | null, gap?: ExportGap | null) => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const client = useQueryClient();
  const { business_unit_id, candidate_id, id, kind } = request;
  const mutationKey = candidateWriteMutationKey(business_unit_id, candidate_id);
  const writing = useIsMutating({ mutationKey }) > 0;
  // A completion whose outcome nobody knows stays unknown through a later offline attempt.
  const lost = useRef(false);
  const mutation = useMutation({
    mutationKey,
    retry: false,
    mutationFn: async () => {
      const same = bindToIdentity();
      const params = { path: { business_unit_id, candidate_id } };
      if (!onlineManager.isOnline()) {
        same(() => onResult(lost.current ? "uncertain" : "notSent"));
        setOpen(false);
        return;
      }
      try {
        if (kind === "export") {
          const file = await apiClient.POST("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export", {
            params,
            body: { privacy_request_id: id },
          });
          if (!matchesStaffExport(file, params.path)) throw new Error("Unexpected export");
          same(() => {
            saveJsonFile(file, `candidate-${id}.json`);
            onResult("downloaded", exportGap(file));
          });
        } else if (kind === "erasure") {
          const receipt = await apiClient.POST(
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure",
            { params, body: { confirm: true } },
          );
          const outcome = erasureOutcome(receipt, id);
          lost.current = outcome === "uncertain";
          same(() => onResult(outcome));
        }
      } catch {
        lost.current = true;
        same(() => onResult("uncertain"));
      } finally {
        setOpen(false);
        await same(() =>
          Promise.all([
            client.invalidateQueries({ queryKey: PRIVACY_REQUESTS_QUERY_KEY }),
            client.invalidateQueries({ queryKey: [...CANDIDATES_QUERY_KEY, business_unit_id] }),
          ]),
        );
      }
    },
  });
  const erase = kind === "erasure";
  const action = t(erase ? "privacy.staffRecord.erase" : "privacy.staffRecord.download");
  return (
    <>
      <Button
        size="sm"
        variant="outline"
        disabled={writing}
        data-testid="request-complete"
        onClick={() => {
          onResult(null);
          setOpen(true);
        }}
      >
        {action}
      </Button>
      <Dialog
        open={open}
        onOpenChange={(value) => {
          if (!mutation.isPending) setOpen(value);
        }}
      >
        <DialogContent className="gap-4 p-6">
          <DialogTitle>{action}</DialogTitle>
          <DialogDescription>
            {t(erase ? "privacy.staffRecord.eraseWarning" : "privacy.staffRecord.downloadWarning")}
          </DialogDescription>
          <div className="flex min-w-0 flex-col gap-1">
            {candidate.full_name != null && (
              <p className="font-semibold break-words">
                <CandidateName candidate={candidate} testId="request-complete-name" />
              </p>
            )}
            <p className="font-mono text-sm break-all" data-testid="request-complete-reference">
              {id}
            </p>
          </div>
          <div className="flex flex-wrap justify-end gap-2">
            <Button
              variant="outline"
              disabled={mutation.isPending}
              onClick={() => setOpen(false)}
              data-testid="request-complete-cancel"
            >
              {t("privacy.staffRecord.cancel")}
            </Button>
            <Button
              variant={erase ? "destructive" : "default"}
              disabled={writing}
              onClick={() => mutation.mutate()}
              data-testid="request-complete-confirm"
            >
              {action}
            </Button>
          </div>
        </DialogContent>
      </Dialog>
    </>
  );
}
