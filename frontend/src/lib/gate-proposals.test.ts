import { describe, expect, it } from "vitest";

import { ApiError } from "./api-client";
import { proposalFailure } from "./gate-proposals";

function refusal(status: number, type = "conflict", code?: string) {
  return new ApiError({ type: `urn:talvoro:problem:${type}`, title: type, status, ...(code ? { code } : {}) });
}

describe("proposalFailure", () => {
  it("reads a 409 from its code, never from its text", () => {
    expect(proposalFailure(refusal(409, "conflict", "proposal-stale"))).toBe("stale");
    expect(proposalFailure(refusal(409, "conflict", "proposal-expired"))).toBe("expired");
    expect(proposalFailure(refusal(409, "conflict", "proposal-used"))).toBe("used");
    expect(proposalFailure(refusal(409, "job-state-conflict"))).toBe("changed");
  });

  it("separates refusals that are final from those the person can send again", () => {
    expect(proposalFailure(refusal(403, "self-approval-not-allowed"))).toBe("selfApproval");
    expect(proposalFailure(refusal(403, "forbidden"))).toBe("forbidden");
    expect(proposalFailure(refusal(404, "not-found"))).toBe("gone");
    expect(proposalFailure(refusal(422, "job-not-ready"))).toBe("retry");
    expect(proposalFailure(refusal(503, "service-unavailable"))).toBe("retry");
  });

  it("calls a lost answer unknown", () => {
    expect(proposalFailure(refusal(0, "network"))).toBe("unknown");
    expect(proposalFailure(refusal(500, "internal"))).toBe("unknown");
  });
});
