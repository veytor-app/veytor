import { useRef, useState } from "react";

import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useTranslation } from "react-i18next";

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import {
  type JobMatchSettings,
  matchSettingsKey,
  matchSettingsScope,
  saveCandidateVisibility,
  UnconfirmedSaveError,
} from "@/lib/match-ranking";
import { isNotSent, onlineWrites } from "@/lib/not-sent";

/** Whether candidates see the criteria of their evaluation (spec §7.10), saved on its own. */
export function CandidateVisibilitySetting({
  unit,
  job,
  visible,
  canManage,
}: {
  unit: string;
  job: string;
  /** The stored value. */
  visible: boolean;
  canManage: boolean;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [confirming, setConfirming] = useState(false);
  const toggle = useRef<HTMLButtonElement>(null);
  // A save with no known outcome stays unknown, whatever a later offline attempt does.
  const [write] = useState(() => onlineWrites((error) => error instanceof UnconfirmedSaveError));
  const save = useMutation({
    networkMode: "always",
    scope: matchSettingsScope(job),
    mutationFn: (next: boolean) => write(() => saveCandidateVisibility(unit, job, next)),
    onSuccess: async (saved) => {
      // A read that started before the save must not put the switch back.
      await client.cancelQueries({ queryKey: matchSettingsKey(unit, job) });
      client.setQueryData<JobMatchSettings>(matchSettingsKey(unit, job), saved);
    },
    // A save that failed on the way back may still be stored.
    onError: () => void client.invalidateQueries({ queryKey: matchSettingsKey(unit, job) }),
  });

  return (
    <div className="flex flex-col gap-1 border-t pt-3">
      <div className="flex items-start justify-between gap-3">
        <Label htmlFor="match-candidate-visibility" className="leading-snug">
          {t("jobs.matching.visibility.label")}
        </Label>
        <Switch
          ref={toggle}
          id="match-candidate-visibility"
          checked={visible}
          disabled={!canManage}
          // Not `disabled` while saving: that would drop the keyboard focus.
          aria-disabled={save.isPending || undefined}
          className="aria-disabled:cursor-not-allowed aria-disabled:opacity-50"
          aria-describedby="match-candidate-visibility-help"
          onCheckedChange={(next) => {
            if (save.isPending) return;
            if (next) setConfirming(true);
            else save.mutate(false);
          }}
          data-testid="match-candidate-visibility"
        />
      </div>
      <p id="match-candidate-visibility-help" className="text-muted-foreground text-xs">
        {t("jobs.matching.visibility.help")}
      </p>
      {save.isPending ? (
        <p role="status" className="text-muted-foreground text-xs">
          {t("jobs.matching.visibility.saving")}
        </p>
      ) : null}
      {save.isError ? (
        <p role="alert" className="text-destructive text-sm" data-testid="match-candidate-visibility-error">
          {t(
            isNotSent(save.error)
              ? "errors.notSent"
              : save.error instanceof UnconfirmedSaveError
                ? "jobs.matching.visibility.unconfirmed"
                : "jobs.matching.visibility.failed",
          )}
        </p>
      ) : null}
      <AlertDialog open={confirming} onOpenChange={setConfirming}>
        <AlertDialogContent
          data-testid="match-candidate-visibility-dialog"
          // The dialog has no trigger of its own to give the focus back to.
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            toggle.current?.focus();
          }}
        >
          <AlertDialogHeader>
            <AlertDialogTitle>{t("jobs.matching.visibility.confirmTitle")}</AlertDialogTitle>
            <AlertDialogDescription>{t("jobs.matching.visibility.confirmWhat")}</AlertDialogDescription>
          </AlertDialogHeader>
          <p className="text-muted-foreground text-sm">{t("jobs.matching.visibility.confirmWhen")}</p>
          <AlertDialogFooter>
            <AlertDialogCancel data-testid="match-candidate-visibility-cancel">
              {t("jobs.matching.visibility.cancel")}
            </AlertDialogCancel>
            <AlertDialogAction onClick={() => save.mutate(true)} data-testid="match-candidate-visibility-confirm">
              {t("jobs.matching.visibility.confirm")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}
