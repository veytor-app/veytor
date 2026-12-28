import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { CircleAlert } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import { type ApiKey, revokeApiKey } from "@/lib/api-keys";
import { onlineWrites } from "@/lib/not-sent";

import { apiKeyGeneralError } from "./api-key-errors";

/**
 * Confirms revoking a key (spec §11 S8b AC 1). It stays open until the API answers, so a refusal
 * is shown here, translated. Revoking is idempotent, so confirming an already revoked key is safe.
 */
export function RevokeApiKeyDialog({ apiKey, onClose }: { apiKey: ApiKey | null; onClose: () => void }) {
  return (
    <AlertDialog open={apiKey !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      {apiKey ? <RevokeApiKeyDialogContent key={apiKey.id} apiKey={apiKey} onClose={onClose} /> : null}
    </AlertDialog>
  );
}

function RevokeApiKeyDialogContent({ apiKey, onClose }: { apiKey: ApiKey; onClose: () => void }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationFn: () => write(() => revokeApiKey(queryClient, apiKey.id)),
    onSuccess: onClose,
  });
  const { key, seconds } = apiKeyGeneralError(mutation.error, "revoke");
  const error = mutation.isError ? t(key, { seconds: seconds ?? 0 }) : null;

  return (
    <AlertDialogContent data-testid="api-key-revoke-dialog">
      <AlertDialogHeader>
        <AlertDialogTitle>{t("settings.apiKeys.revokeDialog.title", { name: apiKey.name })}</AlertDialogTitle>
        <AlertDialogDescription>{t("settings.apiKeys.revokeDialog.description")}</AlertDialogDescription>
      </AlertDialogHeader>
      {error ? (
        <p
          role="alert"
          data-testid="api-key-revoke-error"
          className="text-destructive flex items-start gap-2 text-sm font-medium"
        >
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
          {error}
        </p>
      ) : null}
      <AlertDialogFooter>
        <AlertDialogCancel data-testid="api-key-revoke-cancel">
          {t("settings.apiKeys.revokeDialog.cancel")}
        </AlertDialogCancel>
        <Button
          variant="destructive"
          disabled={mutation.isPending}
          onClick={() => mutation.mutate()}
          data-testid="api-key-revoke-confirm"
        >
          {t("settings.apiKeys.revokeDialog.confirm")}
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
