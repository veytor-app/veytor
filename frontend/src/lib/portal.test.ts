import { describe, expect, it } from "vitest";

import { ApiError } from "./api-client";
import { isPortalLinkConsumed, isPortalOutcomeUnknown, isRetryablePortalFailure, newIdempotencyKey } from "./portal";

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
