import { useCallback, useLayoutEffect, useRef, useState } from "react";

import { type UseMutationResult, useMutation, useQueryClient } from "@tanstack/react-query";

import { onlineWrites } from "@/lib/not-sent";
import {
  confirmPortalRequest,
  type ErasureReceipt,
  endPortalSession,
  fetchPortalOverview,
  isErasureRefused,
  isPortalSessionChanged,
  isSignedOutOfPortal,
  PORTAL_APPLICATIONS_QUERY_KEY,
  PORTAL_ME_QUERY_KEY,
} from "@/lib/portal";
import { clearPortalSessionRecord } from "@/lib/portal-session";

import type { Erased } from "./erasure-receipt";
import { useLeavePortal } from "./use-leave-portal";

/** One confirmed erasure request: the session it was confirmed in, and the name its receipt shows. */
type Attempt = { id: string; session: string; organizationName: string };

/** An erasure whose answer was lost stays unknown, whatever a later offline attempt does. */
const erasureWrites = () => onlineWrites((error) => !isErasureRefused(error));

export type ErasureConfirmation = {
  action: UseMutationResult<void, Error, Attempt>;
  /** A scheduled erasure the API accepted, until an overview that lists it has been read. */
  accepted: { receipt: ErasureReceipt; overviewGone: boolean } | null;
  /**
   * An attempt's answer was lost, and no overview read since has answered: it may have erased the
   * data and ended the session.
   */
  lost: boolean;
  /** A later attempt answered that the session is over or replaced: nothing more can be learned here. */
  ended: boolean;
  clear: () => void;
};

/**
 * Confirming an erasure request from the overview. It lives above the overview's switch: the
 * erasure ends the session, so an overview read can answer `401` before the confirmation's own
 * answer arrives, or after it is lost, and the page that replaces the overview must still know.
 * A different session in the overview cancels the confirmation and forgets it.
 */
export function useErasureConfirmation(
  organizationSlug: string,
  sessionReference: string | undefined,
  onErased: (value: Erased) => void,
  overviewReadAt: number | undefined,
): ErasureConfirmation {
  const client = useQueryClient();
  const leavePortal = useLeavePortal(organizationSlug);
  const pending = useRef<AbortController | null>(null);
  const [accepted, setAccepted] = useState<ErasureConfirmation["accepted"]>(null);
  const [lostAt, setLostAt] = useState<number | null>(null);
  const lost = lostAt !== null;
  // A read after the loss that still answers shows that the session outlived it.
  if (lost && overviewReadAt !== undefined && overviewReadAt > lostAt) setLostAt(null);
  const [ended, setEnded] = useState(false);
  const [write, setWrite] = useState(erasureWrites);
  const action = useMutation({
    retry: false,
    gcTime: 0,
    mutationFn: ({ id, session, organizationName }: Attempt) =>
      write(async () => {
        const controller = new AbortController();
        pending.current = controller;
        const { signal } = controller;
        let receipt: ErasureReceipt | undefined;
        // A scheduled or unconfirmed erasure may have withdrawn consent. A reset, not an
        // invalidation: the evaluations on screen go at once, even when the next read fails.
        const hideEvaluations = () => void client.resetQueries({ queryKey: PORTAL_APPLICATIONS_QUERY_KEY });
        try {
          const outcome = await confirmPortalRequest(id, "erasure", session, signal);
          signal.throwIfAborted();
          if (outcome.kind !== "erasure") return;
          receipt = outcome.receipt;
          // This answer settles what an earlier, lost attempt left unknown.
          setLostAt(null);
          // Immediate erasure revokes this session, so a second overview cannot authenticate.
          if (receipt.status === "completed") {
            clearPortalSessionRecord();
            onErased({ receipt, organizationName });
            endPortalSession(client);
            return;
          }
          setAccepted({ receipt, overviewGone: false });
          const current = await fetchPortalOverview(signal);
          signal.throwIfAborted();
          // Another session's overview shows without the session notice, which would deny the change.
          client.setQueryData(PORTAL_ME_QUERY_KEY, current);
          setAccepted(null);
          hideEvaluations();
        } catch (error) {
          if (signal.aborted) return;
          if (receipt) {
            // Accepted: whatever happened to the read that followed, the erasure is not undone.
            if (isSignedOutOfPortal(error)) setAccepted({ receipt, overviewGone: true });
            else {
              hideEvaluations();
              void client.invalidateQueries({ queryKey: PORTAL_ME_QUERY_KEY });
            }
          } else if (isSignedOutOfPortal(error) || isPortalSessionChanged(error)) {
            // After a lost attempt, that attempt may be what ended the session.
            if (lost) setEnded(true);
            else leavePortal(isPortalSessionChanged(error) ? "session-changed" : "session-ended");
          } else {
            if (!isErasureRefused(error)) {
              // A read already under way may have been answered before the erasure ran.
              await client.cancelQueries({ queryKey: PORTAL_ME_QUERY_KEY });
              if (signal.aborted) return;
              setLostAt(Date.now());
              hideEvaluations();
            }
            throw error;
          }
        } finally {
          pending.current = null;
        }
      }),
  });

  const { reset, variables } = action;
  const clear = useCallback(() => {
    pending.current?.abort();
    setAccepted(null);
    setLostAt(null);
    setEnded(false);
    reset();
    // The next session starts with nothing unknown.
    setWrite(() => erasureWrites());
  }, [reset]);
  const replaced = !!variables && !!sessionReference && variables.session !== sessionReference;
  // Cancel before a replacement can paint.
  useLayoutEffect(() => {
    if (replaced) clear();
  }, [replaced, clear]);
  useLayoutEffect(() => () => pending.current?.abort(), []);

  return { action, accepted, lost, ended, clear };
}
