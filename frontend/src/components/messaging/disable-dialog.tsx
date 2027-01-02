import { useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import { FormAlert } from "@/components/forms/form-alert";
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
import { disableMessagingAccount, type MessagingAccount, messagingFailureKey } from "@/lib/messaging";
import { onlineWrites } from "@/lib/not-sent";

export function DisableAccountDialog({ account, onClose }: { account: MessagingAccount | null; onClose: () => void }) {
  return (
    <AlertDialog open={account !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      {account ? <DisableContent key={account.id} account={account} onClose={onClose} /> : null}
    </AlertDialog>
  );
}

function DisableContent({ account, onClose }: { account: MessagingAccount; onClose: () => void }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const mutation = useMutation({
    mutationFn: () => write(() => disableMessagingAccount(queryClient, account.id)),
    onSuccess: onClose,
  });

  return (
    <AlertDialogContent data-testid="messaging-disable-dialog">
      <AlertDialogHeader>
        <AlertDialogTitle>
          {t("settings.messaging.disableDialog.title", { name: account.display_name })}
        </AlertDialogTitle>
        <AlertDialogDescription>{t("settings.messaging.disableDialog.description")}</AlertDialogDescription>
      </AlertDialogHeader>
      {mutation.isError ? (
        <FormAlert testId="messaging-disable-error">{t(messagingFailureKey(mutation.error))}</FormAlert>
      ) : null}
      <AlertDialogFooter>
        <AlertDialogCancel data-testid="messaging-disable-cancel">
          {t("settings.messaging.disableDialog.cancel")}
        </AlertDialogCancel>
        <Button
          variant="destructive"
          disabled={mutation.isPending}
          onClick={() => mutation.mutate()}
          data-testid="messaging-disable-confirm"
        >
          {t("settings.messaging.disableDialog.confirm")}
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
