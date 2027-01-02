import { expect, it } from "vitest";

import { createApiClient } from "./api-client";
import { createAttemptScope, interviewRoomApi } from "./interview-room";

it("stops capture before opt-out and ignores a late answer", async () => {
  const scope = createAttemptScope();
  const events: string[] = [];
  scope.registerCleanup(() => events.push("released"));
  let resolveAnswer!: (value: string) => void;
  const answer = new Promise<string>((resolve) => {
    resolveAnswer = resolve;
  });
  const pending = scope.accept(answer, (value) => events.push(value));
  scope.stop();
  events.push("opted out");
  resolveAnswer("late answer");
  await pending;
  scope.stop();
  expect(events).toEqual(["released", "opted out"]);
  expect(scope.signal.aborted).toBe(true);
});

it("sends only the displayed recording notice and keeps the invitation in the authorization header", async () => {
  const requests: Request[] = [];
  const client = createApiClient({
    origin: "https://example.test",
    fetch: async (request) => {
      requests.push(request);
      return Response.json({ status: "opted_out" });
    },
  });
  const api = interviewRoomApi("synthetic", client);
  await api.consent({ version: 4, sha256: "a".repeat(64), text: "Recording notice" });
  await api.optOut();
  expect(requests.map((request) => request.url)).toEqual([
    "https://example.test/v1/interview-room/consent",
    "https://example.test/v1/interview-room/opt-out",
  ]);
  for (const request of requests) {
    expect(request.headers.get("Authorization")).toBe("Interview synthetic");
    expect(request.method).toBe("POST");
  }
  expect(await requests[0]?.json()).toEqual({ notice_version: 4, notice_sha256: "a".repeat(64) });
  expect(requests[1]?.body).toBeNull();
});
