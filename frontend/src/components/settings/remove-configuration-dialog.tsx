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
import { removeLlmCredentials } from "@/lib/llm-credentials";
import { onlineWrites, writeFailureKey } from "@/lib/not-sent";
import { removeSsoConfiguration } from "@/lib/sso";

type Section = "ai" | "sso";
/**
 * Confirms removing the configuration and its key. It stays open until the API answers, so a
 * failure is shown here, translated.
 */
export function RemoveConfigurationDialog({
  section,
  open,
  onClose,
  onRemoved,
}: {
  section: Section;
  open: boolean;
  onClose: () => void;
  onRemoved: () => void;
}) {
  return (
    <AlertDialog open={open} onOpenChange={(next) => (next ? undefined : onClose())}>
      {open ? <RemoveConfigurationContent section={section} onRemoved={onRemoved} /> : null}
    </AlertDialog>
  );
}

function RemoveConfigurationContent({ section, onRemoved }: { section: Section; onRemoved: () => void }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const prefix = section === "ai" ? "ai-settings" : "sso";
  const remove = section === "ai" ? removeLlmCredentials : removeSsoConfiguration;
  const [write] = useState(() => onlineWrites(isWriteOutcomeUnknown));
  const mutation = useMutation({ mutationFn: () => write(() => remove(queryClient)), onSuccess: onRemoved });
  const error = (() => {
    if (!mutation.isError) {
      return null;
    }
    return isApiError(mutation.error) && mutation.error.status === 403
      ? t(`settings.${section}.errors.forbidden`)
      : t(writeFailureKey(mutation.error, `settings.${section}.errors.failed` as const));
  })();

  return (
    <AlertDialogContent data-testid={`${prefix}-remove-dialog`}>
      <AlertDialogHeader>
        <AlertDialogTitle>{t(`settings.${section}.remove.title`)}</AlertDialogTitle>
        <AlertDialogDescription>{t(`settings.${section}.remove.description`)}</AlertDialogDescription>
      </AlertDialogHeader>
      {error ? (
        <p
          role="alert"
          data-testid={`${prefix}-remove-error`}
          className="text-destructive flex items-start gap-2 text-sm font-medium"
        >
          <CircleAlert size={16} strokeWidth={1.75} aria-hidden="true" className="mt-0.5 shrink-0" />
          {error}
        </p>
      ) : null}
      <AlertDialogFooter>
        <AlertDialogCancel data-testid={`${prefix}-remove-cancel`}>
          {t(`settings.${section}.remove.cancel`)}
        </AlertDialogCancel>
        <Button
          variant="destructive"
          disabled={mutation.isPending}
          onClick={() => mutation.mutate()}
          data-testid={`${prefix}-remove-confirm`}
        >
          {t(`settings.${section}.remove.confirm`)}
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
