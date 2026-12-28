import { useState } from "react";

import { useMutation } from "@tanstack/react-query";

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
import { onlineWrites } from "@/lib/not-sent";

import { type ConflictKey, teamErrorKey } from "./team-errors";

/** A Team action that needs a confirmation: deactivate, reactivate, or revoke. */
export type ConfirmRequest = {
  /** Keeps one dialog's state apart from the next one's. */
  key: string;
  title: string;
  description: string;
  confirm: string;
  /** What a `409 conflict` means for this action. */
  conflict: ConflictKey;
  destructive?: boolean;
  run: () => Promise<unknown>;
};

/**
 * Confirms a Team action. It stays open until the API answers, so a refusal (the last owner,
 * oneself) is shown here, translated.
 */
export function ConfirmDialog({ request, onClose }: { request: ConfirmRequest | null; onClose: () => void }) {
  return (
    <AlertDialog open={request !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      {request ? <ConfirmDialogContent key={request.key} request={request} onClose={onClose} /> : null}
    </AlertDialog>
  );
}

function ConfirmDialogContent({ request, onClose }: { request: ConfirmRequest; onClose: () => void }) {
  const { t, i18n } = useTranslation();
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const mutation = useMutation({ mutationFn: () => write(request.run), onSuccess: onClose });
  const error = mutation.isError ? t(teamErrorKey(i18n, mutation.error, request.conflict)) : null;

  return (
    <AlertDialogContent data-testid="team-confirm-dialog">
      <AlertDialogHeader>
        <AlertDialogTitle>{request.title}</AlertDialogTitle>
        <AlertDialogDescription>{request.description}</AlertDialogDescription>
      </AlertDialogHeader>
      {error ? (
        <p
          role="alert"
          data-testid="team-confirm-error"
          className="text-destructive flex items-start gap-2 text-sm font-medium"
        >
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
          {error}
        </p>
      ) : null}
      <AlertDialogFooter>
        <AlertDialogCancel data-testid="team-confirm-cancel">{t("settings.team.confirm.cancel")}</AlertDialogCancel>
        <Button
          variant={request.destructive ? "destructive" : "default"}
          disabled={mutation.isPending}
          onClick={() => mutation.mutate()}
          data-testid="team-confirm-submit"
        >
          {request.confirm}
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
