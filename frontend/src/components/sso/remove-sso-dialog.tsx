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
import { isApiError } from "@/lib/api-client";
import { removeSsoConfiguration } from "@/lib/sso";

/** Confirms removing the SSO configuration and its secret. A failure is shown here, translated. */
export function RemoveSsoDialog({
  open,
  onClose,
  onRemoved,
}: {
  open: boolean;
  onClose: () => void;
  onRemoved: () => void;
}) {
  return (
    <AlertDialog open={open} onOpenChange={(next) => (next ? undefined : onClose())}>
      {open ? <RemoveSsoContent onRemoved={onRemoved} /> : null}
    </AlertDialog>
  );
}

function RemoveSsoContent({ onRemoved }: { onRemoved: () => void }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const mutation = useMutation({ mutationFn: () => removeSsoConfiguration(queryClient), onSuccess: onRemoved });
  const error = (() => {
    if (!mutation.isError) {
      return null;
    }
    return isApiError(mutation.error) && mutation.error.status === 403
      ? t("settings.sso.errors.forbidden")
      : t("settings.sso.errors.failed");
  })();

  return (
    <AlertDialogContent data-testid="sso-remove-dialog">
      <AlertDialogHeader>
        <AlertDialogTitle>{t("settings.sso.remove.title")}</AlertDialogTitle>
        <AlertDialogDescription>{t("settings.sso.remove.description")}</AlertDialogDescription>
      </AlertDialogHeader>
      {error ? (
        <p
          role="alert"
          data-testid="sso-remove-error"
          className="text-destructive flex items-start gap-2 text-sm font-medium"
        >
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
          {error}
        </p>
      ) : null}
      <AlertDialogFooter>
        <AlertDialogCancel data-testid="sso-remove-cancel">{t("settings.sso.remove.cancel")}</AlertDialogCancel>
        <Button
          variant="destructive"
          disabled={mutation.isPending}
          onClick={() => mutation.mutate()}
          data-testid="sso-remove-confirm"
        >
          {t("settings.sso.remove.confirm")}
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
