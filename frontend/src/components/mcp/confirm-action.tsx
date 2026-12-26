import { type ReactNode, useState } from "react";

import { useMutation } from "@tanstack/react-query";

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
import { isCandidateWriteOutcomeUnknown } from "@/lib/candidates";
import { isNotSent, onlineWrites } from "@/lib/not-sent";
import { cn } from "@/lib/utils";

import { ErrorText } from "./shared";

export type ConfirmRequest = {
  testId: string;
  title: string;
  description: ReactNode;
  /**
   * What the person is deciding on, read before they confirm; it scrolls when it is long.
   * Confirm stays unavailable until the content reports that it is ready.
   */
  body?: { label: string; content: (setReady: (ready: boolean) => void) => ReactNode };
  confirm: string;
  destructive?: boolean;
  run: () => Promise<unknown>;
  /** The translated message for a refusal; the dialog stays open and shows it. */
  errorMessage: (error: unknown) => string;
  /** A refusal that needs more than one line: shown in place of the message. */
  errorDetail?: (error: unknown) => ReactNode;
};

export function ConfirmAction({ request, onClose }: { request: ConfirmRequest | null; onClose: () => void }) {
  return (
    <AlertDialog open={request !== null} onOpenChange={(open) => (open ? undefined : onClose())}>
      {request ? <Content request={request} onClose={onClose} /> : null}
    </AlertDialog>
  );
}

function Content({ request, onClose }: { request: ConfirmRequest; onClose: () => void }) {
  const { t } = useTranslation();
  // An action whose outcome is unknown keeps its message through a later offline attempt.
  const [write] = useState(() => onlineWrites(isCandidateWriteOutcomeUnknown));
  const [ready, setReady] = useState(request.body === undefined);
  const mutation = useMutation({
    mutationFn: () => write(request.run),
    onSuccess: onClose,
    // Offline, fail at once: a paused rotation would be sent later, and its one-time secret lost.
    networkMode: "always",
  });

  const detail = mutation.isError ? request.errorDetail?.(mutation.error) : null;

  return (
    <AlertDialogContent
      data-testid={request.testId}
      className={cn("max-h-[calc(100dvh-2rem)] overflow-y-auto", request.body && "data-[size=default]:sm:max-w-3xl")}
    >
      <AlertDialogHeader>
        <AlertDialogTitle>{request.title}</AlertDialogTitle>
        <AlertDialogDescription>{request.description}</AlertDialogDescription>
      </AlertDialogHeader>
      {request.body ? (
        <section
          // biome-ignore lint/a11y/noNoninteractiveTabindex: a scrollable region must be reachable by keyboard.
          tabIndex={0}
          aria-label={request.body.label}
          data-testid={`${request.testId}-body`}
          className="focus-visible:ring-ring max-h-[50vh] min-h-24 min-w-0 overflow-y-auto rounded-md border p-3 text-left outline-hidden focus-visible:ring-2"
        >
          {request.body.content(setReady)}
        </section>
      ) : null}
      {detail}
      {mutation.isError && !detail ? (
        <ErrorText testId={`${request.testId}-error`}>
          {isNotSent(mutation.error) ? t("errors.notSent") : request.errorMessage(mutation.error)}
        </ErrorText>
      ) : null}
      <AlertDialogFooter>
        <AlertDialogCancel data-testid={`${request.testId}-cancel`}>{t("settings.mcp.cancel")}</AlertDialogCancel>
        <Button
          variant={request.destructive ? "destructive" : "default"}
          disabled={mutation.isPending || !ready}
          onClick={() => mutation.mutate()}
          data-testid={`${request.testId}-confirm`}
        >
          {request.confirm}
        </Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  );
}
