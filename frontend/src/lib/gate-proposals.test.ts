import { describe, expect, it } from "vitest";

import { ApiError } from "./api-client";
import { proposalFailure } from "./gate-proposals";
import { createI18n } from "./i18n";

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

describe("the message after a cancellation", () => {
  // The server answers `204` also when the proposal was already confirmed.
  it.each(["en-US", "pt-BR"] as const)("does not claim in %s that the proposal was cancelled", (locale) => {
    const t = createI18n(locale).t;
    const text = t("settings.mcp.decisions.noLongerWaiting", { name: "Job" });
    expect(text).toContain("Job");
    expect(text).not.toMatch(/cancel/i);
  });
});
