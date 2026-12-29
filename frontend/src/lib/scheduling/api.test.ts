import { describe, expect, it, vi } from "vitest";

import { ApiError, apiClient, createApiClient } from "@/lib/api-client";

import { calendarResult, invitationState, schedulingErrorKey, shareSchedulingLink, webUrl } from "./api";

function problem(status: number, name: string, extra: object = {}) {
  return new ApiError({ type: `urn:talvoro:problem:${name}`, title: name, status, ...extra });
}

describe("self-scheduling helpers", () => {
  it("opens only web addresses", () => {
    expect(webUrl("https://meet.example.test/room")).toBe("https://meet.example.test/room");
    expect(webUrl("javascript:alert(1)")).toBeUndefined();
    expect(webUrl(null)).toBeUndefined();
  });

  it("reads only the documented redirect results", () => {
    expect(calendarResult("already_connected")).toBe("already_connected");
    expect(calendarResult("<script>")).toBeUndefined();
  });

  it("says that an invitation that reached nobody was not sent", () => {
    expect(invitationState({ invitation_channel: "email", invitation_delivery: "sent" })).toBe("email");
    expect(invitationState({ invitation_channel: "email", invitation_delivery: "failed" })).toBe("notSent");
    expect(invitationState({ invitation_channel: "none", invitation_delivery: "no_channel" })).toBe("notSent");
    expect(invitationState({ invitation_channel: "sms", invitation_delivery: "recipient_changed" })).toBe("notSent");
    expect(invitationState({ invitation_channel: "shared", invitation_delivery: "shared" })).toBe("shared");
  });

  it("names the refusals, and never calls a lost answer safe to repeat", () => {
    const linkExists = problem(422, "validation-failed", {
      errors: [{ pointer: "", code: "scheduling.link_exists", message: "" }],
    });
    expect(schedulingErrorKey(linkExists)).toBe("interviews.scheduling.errors.linkExists");
    expect(schedulingErrorKey(problem(409, "application-held"))).toBe("interviews.scheduling.errors.held");
    expect(schedulingErrorKey(problem(500, "internal"))).toBe("interviews.scheduling.errors.outcomeUnknown");
  });

  it("keeps the reason per interviewer of a calendar-not-connected refusal", async () => {
    const user = { id: "u", display_name: "Sam" };
    const client = createApiClient({
      fetch: async () =>
        Response.json(
          {
            type: "urn:talvoro:problem:calendar-not-connected",
            title: "Calendar Not Connected",
            status: 409,
            interviewers: [{ user, eligibility: "not_connected" }, { user: null }],
          },
          { status: 409, headers: { "content-type": "application/problem+json" } },
        ),
    });
    await expect(client.GET("/v1/me/calendar-connection")).rejects.toMatchObject({
      interviewers: [{ user, eligibility: "not_connected" }],
    });
  });

  it("returns the shared link to its caller and nowhere else", async () => {
    const post = vi.spyOn(apiClient, "POST").mockResolvedValue({ url: "https://example.test/s" } as never);
    await expect(shareSchedulingLink("unit", "link")).resolves.toEqual({ url: "https://example.test/s" });
    expect(post).toHaveBeenCalledOnce();
    post.mockRestore();
  });
});
