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
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { isWriteOutcomeUnknown } from "@/lib/api-client";
import { cancelImport, IMPORTS_QUERY_KEY } from "@/lib/imports";

/**
 * "Cancel import" before a commit, "Stop import" during one. Both are the same operation; the
 * batch's `available_actions` says which one the page offers.
 */
export function BatchActionDialog({
  businessUnitId,
  importId,
  kind,
  size = "default",
}: {
  businessUnitId: string;
  importId: string;
  kind: "cancel" | "stop";
  size?: "default" | "xs";
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const action = useMutation({
    mutationFn: () => cancelImport(businessUnitId, importId),
    onSettled: () => queryClient.invalidateQueries({ queryKey: [...IMPORTS_QUERY_KEY, businessUnitId] }),
  });
  const unknown = isWriteOutcomeUnknown(action.error);
  return (
    <div className="flex flex-col items-end gap-1">
      <AlertDialog>
        <AlertDialogTrigger asChild>
          <Button variant="outline" size={size} disabled={action.isPending} data-testid={`import-${kind}`}>
            {t(`imports.${kind}.action`)}
          </Button>
        </AlertDialogTrigger>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t(`imports.${kind}.title`)}</AlertDialogTitle>
            <AlertDialogDescription>{t(`imports.${kind}.description`)}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t(`imports.${kind}.keep`)}</AlertDialogCancel>
            <AlertDialogAction onClick={() => action.mutate()} data-testid={`import-${kind}-confirm`}>
              {t(`imports.${kind}.confirm`)}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      {action.isError ? (
        <p
          role={unknown ? "status" : "alert"}
          className={unknown ? "text-muted-foreground text-sm" : "text-destructive text-sm"}
          data-testid={`import-${kind}-error`}
        >
          {unknown ? t(`imports.${kind}.unknown`) : t(`imports.${kind}.failed`)}
        </p>
      ) : null}
    </div>
  );
}
