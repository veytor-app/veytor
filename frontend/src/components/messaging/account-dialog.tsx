import { useEffect, useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { FormAlert } from "@/components/forms/form-alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { isApiError, isWriteOutcomeUnknown } from "@/lib/api-client";
import {
  type AccountFormValues,
  accountFormValues,
  createAccountBody,
  createMessagingAccount,
  type MessagingAccount,
  messagingFailureKey,
  type OneTimeValues,
  updateAccountBody,
  updateMessagingAccount,
} from "@/lib/messaging";
import { onlineWrites } from "@/lib/not-sent";
import { getIdentityEpoch, subscribeIdentityEpoch } from "@/lib/session";

import { applyAccountErrors } from "./account-errors";
import { AccountFields } from "./account-form";
import { OneTimePanel } from "./one-time-values";

/** `null` closes the dialog, `"new"` creates, an account edits it. */
export type AccountDialogTarget = MessagingAccount | "new" | null;

export function AccountDialog({ target, onClose }: { target: AccountDialogTarget; onClose: () => void }) {
  return (
    <Dialog open={target !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      {/* Remounted for each opening, so no secret or one-time value survives it. */}
      {target === null ? null : (
        <AccountDialogContent
          key={target === "new" ? "new" : target.id}
          account={target === "new" ? undefined : target}
          onClose={onClose}
        />
      )}
    </Dialog>
  );
}

function AccountDialogContent({ account, onClose }: { account: MessagingAccount | undefined; onClose: () => void }) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  // The record the edit started from: a background read of the list never moves it.
  const [started] = useState(account);
  const [created, setCreated] = useState<OneTimeValues | null>(null);
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const form = useForm<AccountFormValues>({ defaultValues: accountFormValues(started) });

  // A change of account in another tab closes the dialog, which drops what it holds.
  const openedFor = useRef(getIdentityEpoch());
  const close = useRef(onClose);
  useEffect(() => {
    close.current = onClose;
  });
  useEffect(
    () =>
      subscribeIdentityEpoch(() => {
        if (getIdentityEpoch() !== openedFor.current) close.current();
      }),
    [],
  );

  // No variables and no result: the secrets and the verify token stay out of the mutation cache.
  const mutation = useMutation({
    gcTime: 0,
    mutationFn: async () => {
      const values = form.getValues();
      if (started) {
        const body = updateAccountBody(started, values);
        if (Object.keys(body).length > 0) await write(() => updateMessagingAccount(queryClient, started.id, body));
        return;
      }
      await write(() =>
        createMessagingAccount(queryClient, createAccountBody(values), (shown) => {
          if (getIdentityEpoch() === openedFor.current) setCreated(shown);
        }),
      );
    },
    onSuccess: () => {
      if (started) onClose();
      else form.reset(accountFormValues());
    },
    onError: (error) => {
      if (isApiError(error)) applyAccountErrors(form, i18n, error);
    },
  });

  // The one-time values leave the screen only by the button that says so.
  const locked = mutation.isPending || created !== null;
  const guard = (event: { preventDefault: () => void }) => {
    if (locked) event.preventDefault();
  };

  return (
    <DialogContent
      data-testid="messaging-account-dialog"
      className="gap-4"
      onEscapeKeyDown={guard}
      onInteractOutside={guard}
    >
      <div className="flex flex-col gap-2 px-6 pt-6">
        <DialogTitle>
          {created
            ? t("settings.messaging.created.title")
            : started
              ? t("settings.messaging.form.editTitle")
              : t("settings.messaging.form.addTitle")}
        </DialogTitle>
        <DialogDescription>
          {created
            ? t(`settings.messaging.created.description.${created.kind}`)
            : t("settings.messaging.form.description")}
        </DialogDescription>
      </div>
      {created ? (
        <OneTimePanel values={created} onDone={onClose} />
      ) : (
        <form
          noValidate
          data-testid="messaging-account-form"
          className="flex flex-col gap-4 px-6 pb-6"
          onSubmit={form.handleSubmit(() => {
            if (!mutation.isPending) mutation.mutate();
          })}
        >
          <AccountFields form={form} account={started} />
          {mutation.isError ? (
            <FormAlert testId="messaging-account-error">
              {t(messagingFailureKey(mutation.error, started ? "change" : "create"))}
            </FormAlert>
          ) : null}
          <div className="flex justify-end gap-2 pt-2">
            {/* A write under way cannot be cancelled, and closing would lose the verify token. */}
            <Button
              type="button"
              variant="outline"
              disabled={mutation.isPending}
              onClick={onClose}
              data-testid="messaging-account-cancel"
            >
              {t("settings.messaging.form.cancel")}
            </Button>
            <Button type="submit" disabled={mutation.isPending} data-testid="messaging-account-save">
              {started ? t("settings.messaging.form.save") : t("settings.messaging.form.create")}
            </Button>
          </div>
        </form>
      )}
    </DialogContent>
  );
}
