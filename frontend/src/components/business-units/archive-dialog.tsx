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
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import { type BusinessUnit, CONFLICT_TYPE, setBusinessUnitArchived } from "@/lib/business-units";
import { onlineWrites, writeFailureKey } from "@/lib/not-sent";

export type ArchiveRequest = { unit: BusinessUnit; archive: boolean };

/**
 * Confirms archiving or unarchiving a unit (spec §11 S5 AC 3). It stays open until the API
 * answers, so a refusal (the last active unit, a name now in use) is shown here, translated.
 */
export function ArchiveDialog({ request, onClose }: { request: ArchiveRequest | null; onClose: () => void }) {
  return (
    <AlertDialog open={request !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      {request ? <ArchiveDialogContent key={request.unit.id} request={request} onClose={onClose} /> : null}
    </AlertDialog>
  );
}

function ArchiveDialogContent({ request, onClose }: { request: ArchiveRequest; onClose: () => void }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { unit, archive } = request;
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationFn: () => write(() => setBusinessUnitArchived(queryClient, unit.id, archive)),
    onSuccess: onClose,
  });
  const copy = archive
    ? {
        title: t("settings.businessUnits.archiveDialog.title", { name: unit.name }),
        description: t("settings.businessUnits.archiveDialog.description"),
        confirm: t("settings.businessUnits.archiveDialog.confirm"),
        cancel: t("settings.businessUnits.archiveDialog.cancel"),
        conflict: t("settings.businessUnits.errors.lastActive"),
      }
    : {
        title: t("settings.businessUnits.unarchiveDialog.title", { name: unit.name }),
        description: t("settings.businessUnits.unarchiveDialog.description"),
        confirm: t("settings.businessUnits.unarchiveDialog.confirm"),
        cancel: t("settings.businessUnits.unarchiveDialog.cancel"),
        conflict: t("settings.businessUnits.errors.nameTaken"),
      };
  const error = mutation.isError
    ? isApiError(mutation.error) && mutation.error.type === CONFLICT_TYPE
      ? copy.conflict
      : t(writeFailureKey(mutation.error, "settings.businessUnits.errors.failed" as const))
    : null;

  return (
    <AlertDialogContent data-testid="business-unit-archive-dialog">
      <AlertDialogHeader>
        <AlertDialogTitle>{copy.title}</AlertDialogTitle>
        <AlertDialogDescription>{copy.description}</AlertDialogDescription>
      </AlertDialogHeader>
      {error ? (
        <p
          role="alert"
          data-testid="business-unit-archive-error"
          className="text-destructive flex items-start gap-2 text-sm font-medium"
        >
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
          {error}
        </p>
      ) : null}
      <AlertDialogFooter>
        <AlertDialogCancel data-testid="business-unit-archive-cancel">{copy.cancel}</AlertDialogCancel>
        <Button
          disabled={mutation.isPending}
          onClick={() => mutation.mutate()}
          data-testid="business-unit-archive-confirm"
        >
          {copy.confirm}
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
