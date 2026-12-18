import { describe, expect, it } from "vitest";

import { ApiError } from "./api-client";
import {
  currentPortalMe,
  eraseMyData,
  isErasureRefused,
  isPortalLinkConsumed,
  isPortalOutcomeUnknown,
  isRecentSignInRequired,
  isRetryablePortalFailure,
  newIdempotencyKey,
  type PortalMe,
} from "./portal";

function problem(type: string, status: number) {
  return new ApiError({ type: `urn:talvoro:problem:${type}`, title: "Problem", status });
}

describe("portal outcomes", () => {
  it("tells a retryable rollback from a spent link and an unknown commit", () => {
    const rollback = problem("service-unavailable", 503);
    const consumed = problem("portal-link-consumed", 503);
    const unknown = problem("outcome-unknown", 503);

    expect(isRetryablePortalFailure(rollback)).toBe(true);
    expect(isRetryablePortalFailure(consumed)).toBe(false);
    expect(isRetryablePortalFailure(unknown)).toBe(false);
    expect(isPortalLinkConsumed(consumed)).toBe(true);
    expect(isPortalLinkConsumed(rollback)).toBe(false);
    expect(isPortalOutcomeUnknown(unknown)).toBe(true);
    expect(isPortalOutcomeUnknown(rollback)).toBe(false);
    expect(isRetryablePortalFailure(new Error("network"))).toBe(false);
  });

  it("makes a new UUID key for every submission", () => {
    const key = newIdempotencyKey();
    expect(key).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
    expect(newIdempotencyKey()).not.toBe(key);
  });
});

describe("portal overview and erasure", () => {
  const me = { session_reference: "ref-1" } as PortalMe;

  it("shows an overview only after a read of the current session, and a failed read hides it", () => {
    expect(currentPortalMe({ isError: false, isFetchedAfterMount: false, data: me })).toBeUndefined();
    expect(currentPortalMe({ isError: false, isFetchedAfterMount: true, data: me })).toBe(me);
    expect(currentPortalMe({ isError: true, isFetchedAfterMount: true, data: me })).toBeUndefined();
    expect(currentPortalMe({ isError: false, isFetchedAfterMount: true, data: undefined })).toBeUndefined();
  });

  it("sends the displayed overview's reference with the confirmation", async () => {
    const calls: unknown[] = [];
    const client = {
      POST: async (path: string, init: unknown) => {
        calls.push([path, init]);
        return { request_id: "r", status: "completed" };
      },
    };
    // biome-ignore lint/suspicious/noExplicitAny: a stub of the client's one method
    await eraseMyData("ref-1", client as any);

    expect(calls).toEqual([["/v1/portal/erasure", { body: { confirm: true, session_reference: "ref-1" } }]]);
  });

  it("tells a definitive refusal from a lost answer", () => {
    expect(isRecentSignInRequired(problem("recent-sign-in-required", 403))).toBe(true);
    expect(isRecentSignInRequired(problem("portal-session-changed", 409))).toBe(false);
    expect(isErasureRefused(problem("recent-sign-in-required", 403))).toBe(true);
    expect(isErasureRefused(problem("internal", 500))).toBe(false);
    expect(isErasureRefused(new Error("network"))).toBe(false);
  });
});
