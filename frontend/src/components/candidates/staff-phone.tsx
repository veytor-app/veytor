import { useState } from "react";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { apiClient, isApiError } from "@/lib/api-client";
import {
  type Candidate,
  candidateQueryOptions,
  candidateWriteMutationKey,
  isCandidateWriteOutcomeUnknown,
} from "@/lib/candidates";
import { codeChannel } from "@/lib/code-channel";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { bindToIdentity } from "@/lib/session";

type Action = "confirm" | "recover";
type Snapshot = { action: Action; candidate: Candidate };

export function StaffPhone({ candidate, writing }: { candidate: Candidate; writing: boolean }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const channel = useQuery({ ...codeChannel, enabled: !!candidate.phone });
  const lane = channel.data?.lanes.recovery;
  const left = lane ? Math.max(0, lane.allowance - lane.sent) : null;
  const available = !!channel.data?.channel_configured && !channel.isError && left !== null && left > 0;
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [message, setMessage] = useState<"changed" | "confirmed" | "queued" | null>(null);
  const mutation = useMutation({
    mutationKey: candidateWriteMutationKey(candidate.business_unit_id, candidate.id),
    retry: false,
    mutationFn: async ({
      action,
      candidate: seen,
      received_on,
      received_via,
    }: Snapshot & { received_on: string; received_via: string }) => {
      const sameIdentity = bindToIdentity();
      const params = { path: { business_unit_id: seen.business_unit_id, candidate_id: seen.id } };
      assertOnline();
      const body = {
        received_on,
        received_via,
        identity_checked: true,
        phone_checked: true,
        phone_revision: seen.phone_revision,
      };
      try {
        if (action === "confirm")
          await apiClient.POST("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/phone-enrollment", {
            params,
            body,
          });
        else
          await apiClient.POST("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/recovery-code", {
            params,
            body,
          });
      } finally {
        await sameIdentity(() =>
          Promise.all([
            client.invalidateQueries({ queryKey: candidateQueryOptions(seen.business_unit_id, seen.id).queryKey }),
            client.invalidateQueries({ queryKey: codeChannel.queryKey }),
          ]),
        );
      }
    },
    onSuccess: (_, { action }) => {
      setSnapshot(null);
      setMessage(action === "recover" ? "queued" : "confirmed");
    },
    onError: (error) => {
      if (isApiError(error) && error.status === 409 && error.type === "urn:talvoro:problem:candidate.phone_changed") {
        setSnapshot(null);
        setMessage("changed");
      }
    },
  });
  const unknown = isCandidateWriteOutcomeUnknown(mutation.error);
  const spent = isApiError(mutation.error) && mutation.error.type === "urn:talvoro:problem:recovery-unavailable";
  const today = new Date().toISOString().slice(0, 10);
  if (!candidate.phone && !snapshot)
    return message === "changed" ? (
      <p role="status" data-testid="staff-phone-result">
        {t("privacy.staffPhone.changed")}
      </p>
    ) : null;
  return (
    <div className="grid gap-2 border-t pt-3 text-sm" data-testid="staff-phone">
      <div className="flex flex-wrap gap-2">
        {(["confirm", "recover"] as const).map((action) => (
          <Button
            key={action}
            type="button"
            variant="outline"
            size="sm"
            data-testid={`staff-phone-${action}`}
            disabled={writing || (action === "recover" && !available)}
            onClick={() => {
              mutation.reset();
              setMessage(null);
              setSnapshot({ action, candidate });
            }}
          >
            {t(`privacy.staffPhone.${action}`)}
          </Button>
        ))}
      </div>
      <p className="text-muted-foreground" data-testid="staff-phone-left">
        {available
          ? t("privacy.staffPhone.left", { left })
          : channel.isPending
            ? t("privacy.channel.loading")
            : t(left === 0 ? "privacy.staffPhone.spent" : "privacy.staffPhone.off")}
      </p>
      {message && (
        <p role="status" data-testid="staff-phone-result">
          {t(`privacy.staffPhone.${message}`)}
        </p>
      )}
      <Dialog
        open={!!snapshot}
        onOpenChange={(open) => {
          if (!open && !mutation.isPending) setSnapshot(null);
        }}
      >
        {snapshot && (
          <DialogContent className="top-1/2 max-h-[calc(100dvh-2rem)] -translate-y-1/2 overflow-y-auto">
            <form
              className="grid gap-4 p-6"
              onSubmit={(event) => {
                event.preventDefault();
                const data = new FormData(event.currentTarget);
                if (
                  writing ||
                  mutation.isPending ||
                  unknown ||
                  spent ||
                  !data.has("identity") ||
                  !data.has("phone") ||
                  (snapshot.action === "recover" && !available)
                )
                  return;
                mutation.mutate({
                  ...snapshot,
                  received_on: String(data.get("date")),
                  received_via: String(data.get("via")),
                });
              }}
            >
              <DialogTitle>{t(`privacy.staffPhone.${snapshot.action}`)}</DialogTitle>
              <DialogDescription className="font-mono tabular-nums" dir="ltr">
                {snapshot.candidate.phone}
              </DialogDescription>
              <Label htmlFor="staff-phone-via">{t("privacy.staffPhone.via")}</Label>
              <select
                className="bg-background border-input h-9 rounded-md border px-3 text-sm"
                id="staff-phone-via"
                name="via"
                required
                defaultValue=""
                data-testid="staff-phone-via"
              >
                <option value="" disabled>
                  {t("candidates.notice.selectMethod")}
                </option>
                {(["in_person", "phone_call", "letter", "other"] as const).map((method) => (
                  <option key={method} value={method}>
                    {t(`candidates.notice.methods.${method}`)}
                  </option>
                ))}
              </select>
              <Label htmlFor="staff-phone-date">{t("privacy.staffPhone.date")}</Label>
              <Input
                id="staff-phone-date"
                type="date"
                name="date"
                required
                defaultValue={today}
                min={snapshot.candidate.created_at.slice(0, 10)}
                max={today}
                data-testid="staff-phone-date"
                className="font-mono tabular-nums"
              />
              {(["identity", "phone"] as const).map((field) => (
                <Label key={field} className="items-start leading-5">
                  <Checkbox required name={field} data-testid={`staff-phone-${field}`} />
                  {t(`privacy.staffPhone.${field}`)}
                </Label>
              ))}
              {mutation.isError && (
                <p role="alert" data-testid="staff-phone-error">
                  {t(
                    unknown
                      ? "candidates.writeOutcomeUnknown"
                      : spent
                        ? "privacy.staffPhone.spent"
                        : isNotSent(mutation.error)
                          ? "errors.notSent"
                          : "privacy.staffPhone.failed",
                  )}
                </p>
              )}
              <Button
                type="submit"
                data-testid="staff-phone-submit"
                disabled={
                  writing || mutation.isPending || unknown || spent || (snapshot.action === "recover" && !available)
                }
              >
                {t(`privacy.staffPhone.${snapshot.action}`)}
              </Button>
            </form>
          </DialogContent>
        )}
      </Dialog>
    </div>
  );
}
