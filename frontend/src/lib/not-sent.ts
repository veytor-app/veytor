import { onlineManager } from "@tanstack/react-query";

import { isWriteOutcomeUnknown } from "./api-client";

/** The browser was already offline when an action was started, so nothing left it. */
export class NotSentError extends Error {
  override readonly name = "NotSentError";
}

export function isNotSent(error: unknown): error is NotSentError {
  return error instanceof NotSentError;
}

/**
 * The first step of a write: offline, it fails before anything is sent.
 *
 * `unknown` is the error of an earlier attempt whose outcome nobody knows. A later offline attempt
 * settles nothing about it, so that error is thrown again and its message stays.
 */
export function assertOnline(unknown?: unknown): void {
  if (!onlineManager.isOnline()) throw unknown ?? new NotSentError("Offline: nothing was sent");
}

/**
 * For a write that can be tried again: offline it sends nothing, and after an attempt whose outcome
 * `isUnknown`, that attempt stays the thing to say until one succeeds.
 */
export function onlineWrites(isUnknown: (error: unknown) => boolean) {
  let unknown: unknown;
  return async <Result>(write: () => Promise<Result>): Promise<Result> => {
    assertOnline(unknown);
    try {
      const result = await write();
      unknown = undefined;
      return result;
    } catch (error) {
      if (isUnknown(error)) unknown = error;
      throw error;
    }
  };
}

/** The text for a failed write that has no refusal of its own: `failed` only when nothing was stored. */
export function writeFailureKey<Key>(error: unknown, failed: Key) {
  if (isNotSent(error)) return "errors.notSent";
  // The server may have stored the change, so the page never says that it failed.
  return isWriteOutcomeUnknown(error) ? "errors.unconfirmed" : failed;
}
