import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { RunnerState } from "./assessment-api";
import { Runner } from "./assessment-runner";

const now = "2026-01-01T00:00:00Z";
const deadline = "2026-01-01T00:02:00Z";
const state: RunnerState = {
  status: "started",
  server_now: now,
  started_at: now,
  deadline_at: deadline,
  expires_at: deadline,
  organization_name: "Company",
  business_unit_name: "Unit",
  job_title: "Engineer",
  locale: "en-US",
  assessment: {
    kind: "technical",
    title: "Test",
    instructions: "Answer",
    time_limit_minutes: 2,
    item_count: 1,
    instrument: null,
  },
  notice: { version: 1, sha256: "hash", text: "Notice" },
  items: [{ id: "one", type: "free_text", prompt: "Question", options: [] }],
  answers: {},
};
const status = { status: "started", server_now: now, deadline_at: deadline };
const json = (value: unknown) => Response.json(value);
const retry = (seconds: number) =>
  Response.json(
    { type: "urn:talvoro:problem:service-unavailable", status: 503, title: "Unavailable", detail: "Retry" },
    {
      status: 503,
      headers: {
        "Retry-After": String(seconds),
        "Content-Type": "application/problem+json",
        "Cache-Control": "private, no-store",
      },
    },
  );
function deferred() {
  let resolve!: (value: Response) => void;
  const promise = new Promise<Response>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
const network = vi.fn<typeof fetch>();
let runner: Runner;
beforeEach(async () => {
  vi.useFakeTimers({ toFake: ["performance", "setTimeout", "clearTimeout"] });
  network.mockReset().mockResolvedValueOnce(json(state));
  vi.stubGlobal("fetch", network);
  runner = new Runner(
    "link",
    () => true,
    () => {},
    () => {},
  );
  runner.open();
  await vi.advanceTimersByTimeAsync(0);
});
afterEach(() => {
  runner.close();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
describe("public runner", () => {
  it("checks replay eligibility again when its dispatch timer runs", async () => {
    network
      .mockResolvedValueOnce(retry(1))
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...status, status: "timed_out" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(1000);
    const time = vi.spyOn(performance, "now").mockReturnValue(6000);
    await vi.advanceTimersByTimeAsync(1);
    time.mockRestore();
    await vi.advanceTimersByTimeAsync(1000);
    expect(network.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
    expect(runner.view.phase).toBe("timed_out");
  });
  it("keeps 40 credentials independent across revalidation, edits and submit", async () => {
    network.mockReset().mockImplementation(async (url, init) => {
      const token = new Headers(init?.headers).get("Authorization");
      if (String(url).endsWith("/submit")) return json({ ...state, status: "submitted", items: null, answers: null });
      if (init?.method === "PUT") return json({ ...status, revision: 1, saved_at: now });
      return json({
        ...state,
        organization_name: token,
        server_now: new Date(Date.parse(now) + performance.now()).toISOString(),
      });
    });
    const runners = Array.from(
      { length: 40 },
      (_, index) =>
        new Runner(
          String(index),
          () => true,
          () => {},
          () => {},
        ),
    );
    for (const session of runners) session.open();
    await vi.advanceTimersByTimeAsync(0);
    for (const session of runners) session.edit("one", { text: "First" });
    await vi.advanceTimersByTimeAsync(119000);
    runners.forEach((session, index) => {
      expect(session.view.state?.organization_name).toBe(`Assessment ${index}`);
      expect(session.view.state?.answers?.one).toEqual({ text: "First", revision: 1 });
      session.submit();
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(runners.every((session) => session.view.phase === "submitted")).toBe(true);
  });
  it("does not replay a committed submit even when the response was unreadable", async () => {
    network
      .mockResolvedValueOnce(new Response("broken"))
      .mockResolvedValueOnce(json({ ...status, status: "submitted" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(1000);
    expect(runner.view.phase).toBe("submitted");
    expect(network).toHaveBeenCalledTimes(3);
  });
  it("keeps the original payload for recovery after display expiry", async () => {
    network
      .mockResolvedValueOnce(retry(15))
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...state, status: "submitted", items: null, answers: null }));
    await vi.advanceTimersByTimeAsync(19000);
    runner.submit();
    await vi.advanceTimersByTimeAsync(11000);
    expect(runner.view.state).toBeUndefined();
    runner.edit("one", { text: "Late" });
    runner.submit();
    expect(network).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(5000);
    expect(network.mock.calls[3]?.[1]?.body).toBe(network.mock.calls[1]?.[1]?.body);
    expect(runner.view.phase).toBe("submitted");
  });
  it("discards an expired payload even when a later sample would allow replay", async () => {
    network
      .mockResolvedValueOnce(retry(31))
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...status, status: "timed_out" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(32000);
    expect(network.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
    expect(runner.view.phase).toBe("timed_out");
  });
  it("aborts stalled submit bodies and uses status to settle the result", async () => {
    const late = deferred();
    network
      .mockResolvedValueOnce(
        new Response(
          new ReadableStream({
            start(controller) {
              void late.promise.then(() => controller.close());
            },
          }),
        ),
      )
      .mockResolvedValueOnce(json({ ...status, status: "submitted" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(11000);
    expect(network.mock.calls[1]?.[1]?.signal?.aborted).toBe(true);
    expect(runner.view.phase).toBe("submitted");
    late.resolve(json(state));
    await vi.advanceTimersByTimeAsync(0);
    expect(runner.view.phase).toBe("submitted");
  });
  it("clears pending recovery on revocation", async () => {
    network.mockResolvedValueOnce(retry(1)).mockResolvedValueOnce(new Response(null, { status: 401 }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(1000);
    expect(runner.view.phase).toBe("invalid");
    await vi.advanceTimersByTimeAsync(30000);
    expect(network).toHaveBeenCalledTimes(3);
  });
  it("ignores a successful response from a closed visible interval", async () => {
    const late = deferred();
    network.mockReturnValueOnce(late.promise);
    await vi.advanceTimersByTimeAsync(20000);
    runner.close();
    late.resolve(json(state));
    await vi.advanceTimersByTimeAsync(0);
    expect(runner.view.state).toBeUndefined();
  });
  it("uses only the link header and a fresh network read", () => {
    expect(network).toHaveBeenCalledWith(
      "/v1/assessments/current",
      expect.objectContaining({
        headers: expect.objectContaining({ Authorization: "Assessment link" }),
        cache: "no-store",
        credentials: "omit",
        redirect: "error",
      }),
    );
    expect(runner.view.state?.status).toBe("started");
  });
  it("stops displaying at 30 seconds even if the check at 20 seconds is still outstanding", async () => {
    const late = deferred();
    network.mockReturnValueOnce(late.promise).mockResolvedValueOnce(retry(10));
    await vi.advanceTimersByTimeAsync(20000);
    expect(network).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(10000);
    expect(runner.view.state).toBeUndefined();
    late.resolve(json(state));
    await vi.advanceTimersByTimeAsync(0);
    expect(runner.view.state).toBeUndefined();
  });
  it("retries a save with the same revision and ignores a stale reload", async () => {
    network
      .mockResolvedValueOnce(retry(2))
      .mockResolvedValueOnce(json({ ...status, revision: 1, saved_at: now }))
      .mockResolvedValueOnce(json(state));
    runner.edit("one", { text: "First" });
    await vi.advanceTimersByTimeAsync(1999);
    expect(network).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(18001);
    expect(network.mock.calls[2]?.[1]?.body).toBe(network.mock.calls[1]?.[1]?.body);
    expect(runner.view.state?.answers?.one).toEqual({ text: "First", revision: 1 });
  });
  it("reconciles a lost submit before replaying the same bytes", async () => {
    network
      .mockRejectedValueOnce(new Error())
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...state, status: "submitted", items: null, answers: null }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(2000);
    expect(network.mock.calls[2]?.[0]).toBe("/v1/assessments/current/submit-status");
    expect(network.mock.calls[3]?.[1]?.body).toBe(network.mock.calls[1]?.[1]?.body);
    expect(runner.view.phase).toBe("submitted");
  });
  it("keeps a committed outcome when an older state read arrives", async () => {
    const late = deferred();
    network
      .mockReturnValueOnce(late.promise)
      .mockResolvedValueOnce(retry(1))
      .mockResolvedValueOnce(json({ ...status, status: "submitted" }));
    await vi.advanceTimersByTimeAsync(20000);
    runner.submit();
    await vi.advanceTimersByTimeAsync(1000);
    late.resolve(json(state));
    await vi.advanceTimersByTimeAsync(0);
    expect(runner.view.phase).toBe("submitted");
    expect(network).toHaveBeenCalledTimes(4);
  });
  it.each([5000, 4000])("rejects an aged status or a cutoff reached in transit (%i ms)", async (age) => {
    const late = deferred();
    network
      .mockResolvedValueOnce(retry(1))
      .mockReturnValueOnce(late.promise)
      .mockResolvedValueOnce(json({ ...status, status: "timed_out" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(1000 + age);
    late.resolve(json({ ...status, server_now: age === 4000 ? "2026-01-01T00:02:26Z" : now }));
    await vi.advanceTimersByTimeAsync(3000);
    expect(network.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
    expect(runner.view.phase).toBe("timed_out");
  });
});
