import { QueryClient } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import { type ApiClient, ApiError, apiClient, isWriteOutcomeUnknown } from "./api-client";
import { createApiKey, isCreateOutcomeUnknown } from "./api-keys";
import { isSubmitOutcomeUnknown } from "./fast-apply";
import { transitionJob } from "./jobs/workflow";
import { createMcpKey, McpKeyCreateOutcomeUnknownError } from "./mcp-keys";
import { isErasureRefused } from "./portal";
import { uploadErrorKey } from "./resume-matching";

// A `408` can follow a write that was stored, so no write may treat it as a refusal.
const timeout = new ApiError({ type: "about:blank", title: "Request Timeout", status: 408 });
const failing = { POST: () => Promise.reject(timeout) } as unknown as ApiClient;

describe("a 408 answer to a write", () => {
  it("leaves the outcome unknown", () => {
    expect(isWriteOutcomeUnknown(timeout)).toBe(true);
    expect(uploadErrorKey(timeout)).toBe("candidates.resume.upload.unknownOutcome");
    expect(isSubmitOutcomeUnknown(timeout)).toBe(true);
    expect(isErasureRefused(timeout)).toBe(false);
  });

  it("does not say that an API key or an MCP key was refused", async () => {
    const apiKey = await createApiKey(
      new QueryClient(),
      { name: "CI", grant: { role: "admin" }, expires_at: null },
      () => undefined,
      failing,
    ).catch((error: unknown) => error);
    expect(isCreateOutcomeUnknown(apiKey)).toBe(true);

    const mcpKey = createMcpKey(new QueryClient(), { name: "CI" } as never, () => undefined, failing);
    await expect(mcpKey).rejects.toBeInstanceOf(McpKeyCreateOutcomeUnknownError);
  });

  it("reads the job again after a status change", async () => {
    const post = vi.spyOn(apiClient, "POST").mockRejectedValueOnce(timeout);
    const queryClient = new QueryClient();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");

    await expect(transitionJob(queryClient, "unit", "job", { action: "submit" })).rejects.toBe(timeout);

    expect(invalidate).toHaveBeenCalled();
    expect(post).toHaveBeenCalledOnce();
  });
});
