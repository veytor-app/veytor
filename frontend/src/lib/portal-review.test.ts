import { describe, expect, it } from "vitest";

import { ApiError, createApiClient } from "./api-client";
import { createReviewRequest, isReviewOutcomeUncertain } from "./portal";

function problem(type: string, status: number) {
  return new ApiError({ type: `urn:talvoro:problem:${type}`, title: "Problem", status });
}

describe("review submissions", () => {
  it("sends the displayed overview's reference in the body and the submission's key in the header", async () => {
    const seen: Request[] = [];
    const client = createApiClient({
      baseUrl: "http://api.test",
      fetch: async (request) => {
        seen.push(request.clone());
        return Response.json({ id: "2f6c8f0e-8a0a-4b77-9d0e-0d0d6a9f2c11" }, { status: 201 });
      },
    });
    await createReviewRequest(
      { session_reference: "ref-shown", kind: "dispute", message: "Wrong city", ai_audit_entry_id: null },
      "5d0b2f3e-3f5c-4d55-9a3c-6f0f6f5a2b10",
      client,
    );

    expect(seen).toHaveLength(1);
    expect(seen[0]?.headers.get("Idempotency-Key")).toBe("5d0b2f3e-3f5c-4d55-9a3c-6f0f6f5a2b10");
    expect(await seen[0]?.json()).toMatchObject({ session_reference: "ref-shown", kind: "dispute" });
  });

  it("locks the form only when the write may have been saved", () => {
    expect(isReviewOutcomeUncertain(problem("outcome-unknown", 503))).toBe(true);
    expect(isReviewOutcomeUncertain(new ApiError({ type: "urn:talvoro:problem:network", title: "x", status: 0 }))).toBe(
      true,
    );
    expect(isReviewOutcomeUncertain(problem("internal", 500))).toBe(true);
    expect(isReviewOutcomeUncertain(problem("service-unavailable", 503))).toBe(false);
    expect(isReviewOutcomeUncertain(problem("validation-failed", 422))).toBe(false);
    expect(isReviewOutcomeUncertain(problem("portal-session-changed", 409))).toBe(false);
  });
});
