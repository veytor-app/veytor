import { useEffect, useState } from "react";

import { useBlocker } from "@tanstack/react-router";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { useActiveBusinessUnit } from "@/lib/active-business-unit";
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

/** Unsaved edits that belong to one business unit. */
export type UnsavedInUnit = { unitId: string; epoch: number };

/** The two answers when another business unit was picked over unsaved edits. */
export type UnitSwitch = { stay: () => void; leave: () => void };

/** Tells the holder about unsaved edits. Also cleared when the editor goes away, so it never holds back a switch. */
export function useReportUnsaved(
  unsaved: boolean,
  unitId: string,
  openedBy: number,
  onUnsavedChange: (unsaved: UnsavedInUnit | null) => void,
) {
  useEffect(() => {
    if (!unsaved) return;
    onUnsavedChange({ unitId, epoch: openedBy });
    return () => onUnsavedChange(null);
  }, [unsaved, unitId, openedBy, onUnsavedChange]);
}

/**
 * Keeps the edited unit on screen when another one is picked, until the question is answered. A unit
 * that can no longer be selected (archived or lost) releases the hold: nobody can stay on it.
 */
export function useUnitHold() {
  const { unit, units, select } = useActiveBusinessUnit();
  const [unsaved, setUnsaved] = useState<UnsavedInUnit | null>(null);
  const edited =
    unsaved && unit && unsaved.unitId !== unit.id && unsaved.epoch === getIdentityEpoch()
      ? units.find(({ id }) => id === unsaved.unitId)
      : undefined;
  const unitSwitch: UnitSwitch | null = edited
    ? { stay: () => select(edited.id), leave: () => setUnsaved(null) }
    : null;
  return { unit: edited ?? unit, unitSwitch, onUnsavedChange: setUnsaved };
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
