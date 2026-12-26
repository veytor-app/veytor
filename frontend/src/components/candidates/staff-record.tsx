import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { apiClient, isApiError } from "@/lib/api-client";
import {
  CANDIDATES_QUERY_KEY,
  type Candidate,
  candidateWriteMutationKey,
  isCandidateWriteOutcomeUnknown,
  PRIVACY_REQUESTS_QUERY_KEY,
} from "@/lib/candidates";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { CONSENT_PURPOSES } from "@/lib/portal";
import { recordedRequestBody, withdrawalBody } from "@/lib/recorded-request";
import { bindToIdentity } from "@/lib/session";

type Action = "request" | "withdrawal";
type Snapshot = { action: Action; seen: Candidate };
const selectStyle = "bg-background border-input h-9 w-full min-w-0 rounded-md border px-3 text-sm";

export function StaffRecord({ candidate, writing }: { candidate: Candidate; writing: boolean }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [result, setResult] = useState<"saved" | "withdrawn" | "changed" | null>(null);
  const mutation = useMutation({
    mutationKey: candidateWriteMutationKey(candidate.business_unit_id, candidate.id),
    retry: false,
    mutationFn: async ({ seen, action, data }: Snapshot & { data: FormData }) => {
      const sameIdentity = bindToIdentity();
      const path = { business_unit_id: seen.business_unit_id, candidate_id: seen.id };
      assertOnline();
      try {
        if (action === "request") {
          const body = recordedRequestBody(data, seen);
          if (!body) throw new Error("Invalid request");
          await apiClient.POST("/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-requests", {
            params: { path },
            body,
          });
        } else {
          const body = withdrawalBody(data);
          const purpose = CONSENT_PURPOSES.find(
            (key) => key === data.get("purpose") && seen.consents[key].status === "active",
          );
          if (!body || !purpose) throw new Error("Invalid withdrawal");
          await apiClient.POST(
            "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/consents/{purpose}/withdrawal",
            { params: { path: { ...path, purpose } }, body },
          );
        }
      } finally {
        await sameIdentity(() =>
          Promise.all([
            client.invalidateQueries({ queryKey: [...CANDIDATES_QUERY_KEY, seen.business_unit_id] }),
            client.invalidateQueries({ queryKey: PRIVACY_REQUESTS_QUERY_KEY }),
          ]),
        );
      }
    },
    onSuccess: (_, { action }) => {
      setSnapshot(null);
      setResult(action === "request" ? "saved" : "withdrawn");
    },
    onError: (error) => {
      if (isApiError(error) && error.status === 409 && error.type === "urn:talvoro:problem:candidate.phone_changed") {
        setSnapshot(null);
        setResult("changed");
      }
    },
  });
  const unknown = isCandidateWriteOutcomeUnknown(mutation.error);
  const today = new Date().toISOString().slice(0, 10);
  const request = snapshot?.action === "request";
  const field = request ? "kind" : "purpose";
  const disabled = writing || mutation.isPending || unknown;
  return (
    <div className="grid gap-2 border-t pt-3 text-sm">
      <div className="flex flex-wrap gap-2">
        {(["request", "withdrawal"] as const).map((action) =>
          action === "withdrawal" &&
          !CONSENT_PURPOSES.some((key) => candidate.consents[key].status === "active") ? null : (
            <Button
              key={action}
              type="button"
              variant="outline"
              size="sm"
              disabled={writing}
              data-testid={`staff-record-${action}`}
              onClick={() => {
                mutation.reset();
                setResult(null);
                setSnapshot({ action, seen: candidate });
              }}
            >
              {t(`privacy.staffRecord.${action}`)}
            </Button>
          ),
        )}
      </div>
      {result && (
        <p role="status" data-testid="staff-record-result">
          {result === "changed" ? t("privacy.staffPhone.changed") : t(`privacy.staffRecord.${result}`)}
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
              className="grid min-w-0 gap-3 p-6"
              onSubmit={(event) => {
                event.preventDefault();
                if (!disabled) mutation.mutate({ ...snapshot, data: new FormData(event.currentTarget) });
              }}
            >
              <DialogTitle>{t(`privacy.staffRecord.${snapshot.action}`)}</DialogTitle>
              <DialogDescription className="font-mono text-xs break-all">{snapshot.seen.id}</DialogDescription>
              <Label htmlFor="record-choice">{t(`privacy.staffRecord.${field}`)}</Label>
              <select
                className={selectStyle}
                id="record-choice"
                data-testid={`staff-record-${field}`}
                name={field}
                required
                defaultValue=""
              >
                <option value="" disabled>
                  {t("privacy.staffRecord.select")}
                </option>
                {request
                  ? (["export", "erasure", "human_review", "dispute"] as const).map((kind) => (
                      <option key={kind} value={kind}>
                        {t(`candidates.requests.kinds.${kind}`)}
                      </option>
                    ))
                  : CONSENT_PURPOSES.filter((key) => snapshot.seen.consents[key].status === "active").map((key) => (
                      <option key={key} value={key}>
                        {t(`privacy.purposes.${key}.title`)}
                      </option>
                    ))}
              </select>
              <Label htmlFor="record-via">{t("privacy.staffRecord.via")}</Label>
              <select
                className={selectStyle}
                id="record-via"
                name="received_via"
                required
                defaultValue=""
                data-testid="staff-record-via"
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
              <Label htmlFor="record-date">{t("privacy.staffRecord.date")}</Label>
              <Input
                className="font-mono tabular-nums"
                type="date"
                name="received_on"
                required
                id="record-date"
                data-testid="staff-record-date"
                min={snapshot.seen.created_at.slice(0, 10)}
                max={today}
                defaultValue={today}
              />
              {request && (
                <>
                  <Label htmlFor="record-summary">{t("privacy.staffRecord.summary")}</Label>
                  <Input id="record-summary" name="message" maxLength={2000} data-testid="staff-record-summary" />
                </>
              )}
              <Label className="items-start leading-5">
                <Checkbox required name="identity_checked" data-testid="staff-record-identity" />
                {t("privacy.staffPhone.identity")}
              </Label>
              {request && snapshot.seen.phone && (
                <Label className="items-start leading-5">
                  <Checkbox name="phone_checked" data-testid="staff-record-phone" />
                  <span>
                    {t("privacy.staffPhone.phone")} <bdi className="font-mono">{snapshot.seen.phone}</bdi>
                  </span>
                </Label>
              )}
              {mutation.isError && (
                <p role="alert" data-testid="staff-record-error">
                  {t(
                    unknown
                      ? "candidates.writeOutcomeUnknown"
                      : isNotSent(mutation.error)
                        ? "errors.notSent"
                        : "privacy.staffRecord.failed",
                  )}
                </p>
              )}
              <Button type="submit" disabled={disabled} data-testid="staff-record-submit">
                {t(`privacy.staffRecord.${snapshot.action}`)}
              </Button>
            </form>
          </DialogContent>
        )}
      </Dialog>
    </div>
  );
}
