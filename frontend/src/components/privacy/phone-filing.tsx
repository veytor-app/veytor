import { useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { useTranslation } from "react-i18next";

import { AuthNotice } from "@/components/auth/auth-card";
import { Button } from "@/components/ui/button";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import {
  createReviewRequest,
  isPortalSessionChanged,
  isReviewOutcomeUncertain,
  isSignedOutOfPortal,
  newIdempotencyKey,
  refreshPhoneOverview,
} from "@/lib/portal";

type Kind = "export" | "erasure";

/** Mounted once per displayed session. Keep independent keys across uncertain retries. */
export function PhoneFiling({
  organizationSlug,
  sessionReference,
}: {
  organizationSlug: string;
  sessionReference: string;
}) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const client = useQueryClient();
  const keys = useRef(new Map<Kind, string>());
  // A request whose answer was lost stays unconfirmed, whatever a later offline attempt does.
  // One memory per kind: an export that succeeds says nothing about a lost erasure.
  const [writes] = useState<Record<Kind, ReturnType<typeof onlineWrites>>>(() => ({
    export: onlineWrites(isReviewOutcomeUncertain),
    erasure: onlineWrites(isReviewOutcomeUncertain),
  }));
  const filing = useMutation({
    retry: false,
    mutationFn: (kind: Kind) =>
      writes[kind](() => {
        const key = keys.current.get(kind) ?? newIdempotencyKey();
        keys.current.set(kind, key);
        return createReviewRequest({ kind, session_reference: sessionReference }, key);
      }),
    onSuccess: (_, kind) => {
      keys.current.delete(kind);
      return refreshPhoneOverview(client);
    },
  });
  function file(kind: Kind) {
    filing.mutate(kind, {
      onError: (error) => {
        if (isPortalSessionChanged(error) || isSignedOutOfPortal(error)) {
          void navigate({
            to: "/privacy/$organizationSlug",
            params: { organizationSlug },
            search: { notice: isPortalSessionChanged(error) ? "session-changed" : "session-ended" },
            replace: true,
          });
        }
      },
    });
  }
  return (
    <div className="grid gap-3" data-testid="phone-filing">
      <p className="text-muted-foreground text-sm">{t("privacy.phone.identityCheck")}</p>
      <div className="flex flex-wrap gap-2">
        {(["export", "erasure"] as const).map((kind) => (
          <Button
            key={kind}
            variant="outline"
            disabled={filing.isPending}
            data-testid={`phone-file-${kind}`}
            onClick={() => file(kind)}
          >
            {kind === "export" ? t("privacy.phone.askExport") : t("privacy.phone.askErasure")}
          </Button>
        ))}
      </div>
      {filing.isError && !isPortalSessionChanged(filing.error) && !isSignedOutOfPortal(filing.error) && (
        <div role="alert">
          <AuthNotice testId="phone-file-error" tone="error">
            {t(isNotSent(filing.error) ? "errors.notSent" : "privacy.phone.fileError")}
          </AuthNotice>
        </div>
      )}
    </div>
  );
}
