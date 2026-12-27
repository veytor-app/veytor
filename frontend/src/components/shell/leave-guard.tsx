import { useState } from "react";

import { useBlocker } from "@tanstack/react-router";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { getIdentityEpoch } from "@/lib/session";

/**
 * Holds back leaving a page with unsaved edits: navigation in the app, reload and closing the tab.
 * A change of session is not a choice to leave, so it goes on without a question.
 */
export function useLeaveGuard(unsaved: boolean) {
  const [openedBy] = useState(getIdentityEpoch);
  const mayLose = () => unsaved && openedBy === getIdentityEpoch();
  const blocker = useBlocker({
    shouldBlockFn: ({ current, next }) => mayLose() && current.pathname !== next.pathname,
    enableBeforeUnload: mayLose,
    withResolver: true,
  });
  return { blocker, openedBy };
}

/** The question before unsaved edits are dropped. */
export function LeaveDialog({
  open,
  onStay,
  onLeave,
  title,
  description,
  stayLabel,
  leaveLabel,
  testId,
}: {
  open: boolean;
  onStay: () => void;
  onLeave: () => void;
  title: string;
  description: string;
  stayLabel: string;
  leaveLabel: string;
  testId: string;
}) {
  return (
    <Dialog open={open} onOpenChange={(next) => !next && onStay()}>
      <DialogContent className="top-1/2 -translate-y-1/2 p-5" data-testid={testId}>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{description}</DialogDescription>
        <div className="mt-4 flex flex-wrap justify-end gap-2">
          <Button variant="outline" onClick={onStay} data-testid={`${testId}-stay`}>
            {stayLabel}
          </Button>
          <Button variant="destructive" onClick={onLeave} data-testid={`${testId}-confirm`}>
            {leaveLabel}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
