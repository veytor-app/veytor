import { describe, expect, it } from "vitest";

import { ApiError } from "@/lib/api-client";

import { awaitsRun, endsAdd } from "./rediscovery";

const refusal = (status: number) => new ApiError({ type: "about:blank", title: "Refused", status });

describe("awaitsRun", () => {
  it("reads again while the run is pending, also after a failure that may pass", () => {
    expect(awaitsRun("pending", null)).toBe(true);
    expect(awaitsRun("pending", refusal(503))).toBe(true);
    expect(awaitsRun("succeeded", null)).toBe(false);
    expect(awaitsRun(undefined, null)).toBe(false);
  });

  it("stops on a refusal, though the cached run is still pending", () => {
    for (const status of [401, 403, 404]) expect(awaitsRun("pending", refusal(status))).toBe(false);
  });
});

describe("endsAdd", () => {
  it("ends an add whose suggestion is gone or already decided", () => {
    expect(endsAdd(refusal(404))).toBe(true);
    expect(endsAdd(refusal(409))).toBe(true);
  });

  it("leaves a failure that a retry can pass", () => {
    expect(endsAdd(refusal(503))).toBe(false);
    expect(endsAdd(new TypeError("Failed to fetch"))).toBe(false);
    expect(endsAdd(null)).toBe(false);
  });
});
