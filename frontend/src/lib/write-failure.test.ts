import { describe, expect, it } from "vitest";

import { apiKeyGeneralError } from "@/components/api-keys/api-key-errors";
import { teamErrorKey } from "@/components/team/team-errors";

import { ApiError, NETWORK_ERROR_TYPE } from "./api-client";
import { isCareerWriteOutcomeUnknown } from "./career-site";
import { NotSentError } from "./not-sent";
import { reviewErrorKey, selectResumeErrorKey } from "./resume-matching";

const problem = (status: number, type: string) => new ApiError({ type, title: "Failed", status });
const lost = problem(0, NETWORK_ERROR_TYPE);
const busy = problem(503, "urn:talvoro:problem:service-unavailable");
const offline = new NotSentError("Offline");
const i18n = { exists: () => false, t: () => "" } as unknown as Parameters<typeof teamErrorKey>[0];

describe("the text for a write that failed", () => {
  it.each([
    ["team actions", (error: unknown) => teamErrorKey(i18n, error, "settings.team.errors.lastOwner")],
    ["a resume choice", selectResumeErrorKey],
    ["a document review", reviewErrorKey],
    ["revoking an API key", (error: unknown) => apiKeyGeneralError(error, "revoke").key],
  ])("%s: a lost answer is unconfirmed, and offline nothing was sent", (_name, keyOf) => {
    expect(keyOf(lost)).toBe("errors.unconfirmed");
    expect(keyOf(offline)).toBe("errors.notSent");
    expect(keyOf(busy)).not.toBe("errors.unconfirmed");
  });

  it("does not doubt a failed AI provider, which stored nothing", () => {
    expect(isCareerWriteOutcomeUnknown(problem(502, "urn:talvoro:problem:upstream-failed"))).toBe(false);
    expect(isCareerWriteOutcomeUnknown(problem(502, "about:blank"))).toBe(true);
  });
});
