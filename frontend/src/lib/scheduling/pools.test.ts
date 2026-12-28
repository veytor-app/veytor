import { onlineManager, QueryClient, QueryObserver } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import { ApiError, apiClient } from "@/lib/api-client";

import { type InterviewerPool, moveMember, poolChanges, poolDraft, poolErrors, poolsQuery } from "./pools";

const POOL: InterviewerPool = {
  id: "p",
  name: "Engineering",
  allocation: "round_robin",
  archived_at: null,
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-01T00:00:00Z",
  created_by: { kind: "user", id: "u" },
  members: [
    { position: 1, eligibility: "no_access", user: { id: "b", display_name: "B" } },
    { position: 0, eligibility: "eligible", user: { id: "a", display_name: "A" } },
  ],
};

describe("interviewer pool drafts", () => {
  it("lists members by position", () => {
    expect(poolDraft(POOL).members).toEqual(["a", "b"]);
  });

  it("moves a member one place and ignores a move past an end", () => {
    expect(moveMember(["a", "b", "c"], 2, -1)).toEqual(["a", "c", "b"]);
    expect(moveMember(["a", "b"], 0, -1)).toEqual(["a", "b"]);
  });

  it("sends only what changed", () => {
    const draft = poolDraft(POOL);
    expect(poolChanges(POOL, draft)).toEqual({});
    expect(poolChanges(POOL, { ...draft, name: "Design" })).toEqual({ name: "Design" });
    expect(poolChanges(POOL, { ...draft, members: ["b", "a"] })).toEqual({ member_user_ids: ["b", "a"] });
  });

  it("sends every field after a save with an unknown outcome, also the ones moved back", () => {
    expect(poolChanges(POOL, poolDraft(POOL), true)).toEqual({
      name: "Engineering",
      allocation: "round_robin",
      member_user_ids: ["a", "b"],
    });
  });

  it("puts a refusal on the name, the list, or the member at its position", () => {
    const error = new ApiError({
      type: "urn:talvoro:problem:validation-failed",
      title: "Validation Failed",
      status: 422,
      detail: "",
      errors: [
        { pointer: "/name", code: "pool.name_taken", message: "" },
        { pointer: "/member_user_ids", code: "pool.member_count", message: "" },
        { pointer: "/member_user_ids/1", code: "pool.member_without_access", message: "" },
      ],
    });
    expect(poolErrors(error, ["a", "b"])).toEqual({
      name: "pool.name_taken",
      members: "pool.member_count",
      member: { b: "pool.member_without_access" },
    });
  });
});

describe("interviewer pool reads", () => {
  it("marks the read that a reconnect starts as automatic", async () => {
    const get = vi.spyOn(apiClient, "GET").mockResolvedValue({ items: [] } as never);
    const cache = new QueryClient();
    cache.mount();
    const leave = new QueryObserver(cache, poolsQuery("unit", false)).subscribe(() => {});
    try {
      await expect.poll(() => cache.isFetching()).toBe(0);
      expect(get.mock.lastCall?.[1]).not.toHaveProperty("headers");

      onlineManager.setOnline(false);
      onlineManager.setOnline(true);

      await expect.poll(() => get.mock.calls.length).toBe(2);
      expect(get.mock.lastCall?.[1]).toHaveProperty("headers", { "X-Veytor-Background": "1" });
    } finally {
      leave();
      cache.unmount();
      cache.clear();
      get.mockRestore();
    }
  });
});
