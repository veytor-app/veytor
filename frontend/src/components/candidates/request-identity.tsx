import { useState } from "react";

import { useIsMutating, useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { apiClient, isApiError } from "@/lib/api-client";
import {
  type Candidate,
  candidateQueryOptions,
  candidateWriteMutationKey,
  isCandidateWriteOutcomeUnknown,
  PRIVACY_REQUESTS_QUERY_KEY,
  type PrivacyRequest,
} from "@/lib/candidates";
import { assertOnline, isNotSent } from "@/lib/not-sent";
import { identityCheckBody } from "@/lib/recorded-request";
import { bindToIdentity } from "@/lib/session";

export function RequestIdentity({ candidate, request }: { candidate: Candidate; request: PrivacyRequest }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [seen, setSeen] = useState<Candidate | null>(null);
  const mutationKey = candidateWriteMutationKey(candidate.business_unit_id, candidate.id);
  const writing = useIsMutating({ mutationKey }) > 0;
  const mutation = useMutation({
    mutationKey,
    retry: false,
    mutationFn: async (body: NonNullable<ReturnType<typeof identityCheckBody>>) => {
      const same = bindToIdentity();
      const { business_unit_id, id, candidate_id } = request;
      assertOnline();
      try {
        await apiClient.POST("/v1/business-units/{business_unit_id}/privacy-requests/{id}/identity-check", {
          params: { path: { business_unit_id, id } },
          body,
        });
      } finally {
        await same(() =>
          Promise.all([
            client.invalidateQueries({ queryKey: PRIVACY_REQUESTS_QUERY_KEY }),
            client.invalidateQueries({ queryKey: candidateQueryOptions(business_unit_id, candidate_id).queryKey }),
          ]),
        );
      }
    },
    onSuccess: () => setSeen(null),
  });
  const changed =
    isApiError(mutation.error) &&
    mutation.error.status === 409 &&
    mutation.error.type === "urn:talvoro:problem:candidate.phone_changed";
  const unknown = isCandidateWriteOutcomeUnknown(mutation.error);
  return (
    <>
      <Button
        size="sm"
        variant="outline"
        disabled={writing}
        data-testid="request-identity"
        onClick={() => {
          mutation.reset();
          setSeen(candidate);
        }}
      >
        {t("privacy.staffRecord.check")}
      </Button>
      <Dialog
        open={!!seen}
        onOpenChange={(open) => {
          if (!open && !mutation.isPending) setSeen(null);
        }}
      >
        {seen && (
          <DialogContent className="top-1/2 max-h-[calc(100dvh-2rem)] -translate-y-1/2 gap-4 overflow-y-auto p-6">
            <DialogTitle>{t("privacy.staffRecord.check")}</DialogTitle>
            <DialogDescription className="font-mono break-all">{request.id}</DialogDescription>
            <form
              className="grid gap-4"
              onSubmit={(event) => {
                event.preventDefault();
                const body = identityCheckBody(new FormData(event.currentTarget), seen);
                if (body && !writing && !changed && !unknown && !mutation.isPending) mutation.mutate(body);
              }}
            >
              <Label htmlFor="request-via">{t("privacy.staffPhone.via")}</Label>
              <select
                id="request-via"
                data-testid="request-via"
                name="received_via"
                required
                defaultValue=""
                className="bg-card border-input shadow-control h-11 rounded-md border px-4 text-sm"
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
              <Label className="items-start leading-5">
                <Checkbox name="identity_checked" required data-testid="request-identity-checked" />
                {t("privacy.staffPhone.identity")}
              </Label>
              {seen.phone && (
                <Label className="items-start leading-5">
                  <Checkbox name="phone_checked" data-testid="request-phone-checked" />
                  <span>
                    {t("privacy.staffPhone.phone")} <bdi className="font-mono">{seen.phone}</bdi>
                  </span>
                </Label>
              )}
              {mutation.isError && (
                <p role="alert" data-testid="request-check-error">
                  {t(
                    changed
                      ? "privacy.staffPhone.changed"
                      : unknown
                        ? "candidates.writeOutcomeUnknown"
                        : isNotSent(mutation.error)
                          ? "errors.notSent"
                          : "privacy.staffPhone.failed",
                  )}
                </p>
              )}
              <Button
                type="submit"
                disabled={writing || mutation.isPending || changed || unknown}
                data-testid="request-check-submit"
              >
                {t("privacy.staffRecord.check")}
              </Button>
            </form>
          </DialogContent>
        )}
      </Dialog>
    </>
  );
}
