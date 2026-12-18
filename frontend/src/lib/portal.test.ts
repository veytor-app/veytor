import { describe, expect, it } from "vitest";

import { ApiError } from "./api-client";
import {
  EXPORT_FALLBACK_FILE_NAME,
  exportFileName,
  fetchPortalExport,
  isPortalLinkConsumed,
  isPortalOutcomeUnknown,
  isRetryablePortalFailure,
  newIdempotencyKey,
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

describe("portal export", () => {
  const document = { format: "talvoro.candidate-export", version: 1 };

  function exportResponse(disposition?: string): Response {
    return new Response(JSON.stringify(document), {
      status: 200,
      headers: { "content-type": "application/json", ...(disposition ? { "content-disposition": disposition } : {}) },
    });
  }

  it("takes a plain file name from the API's Content-Disposition", () => {
    expect(exportFileName('attachment; filename="veytor-candidate-export.json"')).toBe("veytor-candidate-export.json");
    expect(exportFileName("attachment; filename=export_1.json")).toBe("export_1.json");
  });

  it("refuses a path, a traversal, or no name", () => {
    expect(exportFileName('attachment; filename="../../etc/passwd"')).toBe("passwd");
    expect(exportFileName('attachment; filename=".."')).toBeNull();
    expect(exportFileName('attachment; filename=" x.json"')).toBeNull();
    expect(exportFileName("attachment")).toBeNull();
    expect(exportFileName(null)).toBeNull();
  });

  it("sends the displayed session reference as a header and returns the file name from the response", async () => {
    let sent: Request | undefined;
    const file = await fetchPortalExport("ref-shown", undefined, async (request) => {
      sent = request;
      return exportResponse('attachment; filename="named-by-api.json"');
    });
    expect(sent?.headers.get("talvoro-portal-session-reference")).toBe("ref-shown");
    expect(new URL(sent?.url ?? "").pathname).toBe("/v1/portal/export");
    expect(file).toEqual({ data: document, fileName: "named-by-api.json" });
  });

  it("falls back to the default name when the response names none", async () => {
    const file = await fetchPortalExport("ref", undefined, async () => exportResponse());
    expect(file.fileName).toBe(EXPORT_FALLBACK_FILE_NAME);
  });
});
