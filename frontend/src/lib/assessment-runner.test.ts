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
  it.each([true, false])("keeps the longer wait when the state refusal arrives first: %s", async (readFirst) => {
    const read = deferred();
    const submit = deferred();
    network
      .mockReturnValueOnce(read.promise)
      .mockReturnValueOnce(submit.promise)
      .mockResolvedValueOnce(json({ ...status, status: "submitted" }));
    await vi.advanceTimersByTimeAsync(21000);
    runner.submit();
    if (readFirst) {
      read.resolve(retry(2));
      await vi.advanceTimersByTimeAsync(1000);
      expect(network.mock.calls[2]?.[1]?.signal?.aborted).toBe(false);
      submit.resolve(retry(15));
    } else {
      submit.resolve(retry(15));
      await vi.advanceTimersByTimeAsync(1000);
      read.resolve(retry(2));
    }
    await vi.advanceTimersByTimeAsync(readFirst ? 14999 : 13999);
    expect(network).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(1);
    expect(runner.view.phase).toBe("submitted");
  });
  it.each(["submitted", "invalid", "started"])(
    "keeps a newer status read alive through a late refusal: %s",
    async (outcome) => {
      const late = deferred();
      const fresh = deferred();
      network
        .mockReturnValueOnce(late.promise)
        .mockReturnValueOnce(fresh.promise)
        .mockResolvedValueOnce(json({ ...status, status: "timed_out" }));
      runner.submit();
      await vi.advanceTimersByTimeAsync(11000);
      late.resolve(retry(9));
      await vi.advanceTimersByTimeAsync(0);
      expect(network.mock.calls[2]?.[1]?.signal?.aborted).toBe(false);
      fresh.resolve(outcome === "invalid" ? new Response(null, { status: 401 }) : json({ ...status, status: outcome }));
      await vi.advanceTimersByTimeAsync(8999);
      expect(network).toHaveBeenCalledTimes(3);
      expect(runner.view.phase).toBe(outcome === "started" ? "pending" : outcome);
      if (outcome === "started") {
        await vi.advanceTimersByTimeAsync(1);
        expect(runner.view.phase).toBe("timed_out");
      }
    },
  );
  it("requires fresh status when a wait starts after replay is queued and ends during suspension", async () => {
    const read = deferred();
    network
      .mockReturnValueOnce(read.promise)
      .mockResolvedValueOnce(retry(1))
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...status, status: "submitted" }));
    await vi.advanceTimersByTimeAsync(20000);
    runner.submit();
    await vi.advanceTimersByTimeAsync(1000);
    read.resolve(retry(2));
    const time = vi.spyOn(performance, "now").mockReturnValue(21000);
    await Promise.resolve();
    await Promise.resolve();
    time.mockReturnValue(24000);
    await vi.advanceTimersByTimeAsync(1);
    time.mockReturnValue(25000);
    await vi.advanceTimersByTimeAsync(1000);
    time.mockRestore();
    expect(network.mock.calls[4]?.[0]).toBe("/v1/assessments/current/submit-status");
    expect(runner.view.phase).toBe("submitted");
  });
  it.each(["status", "submit"])("honors a late %s Retry-After after the timeout callback", async (operation) => {
    const late = deferred();
    if (operation === "status") network.mockResolvedValueOnce(retry(1));
    network.mockReturnValueOnce(late.promise).mockResolvedValueOnce(json({ ...status, status: "submitted" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(operation === "status" ? 6000 : 10000);
    const calls = network.mock.calls.length;
    late.resolve(retry(9));
    await vi.advanceTimersByTimeAsync(8999);
    expect(network).toHaveBeenCalledTimes(calls);
    await vi.advanceTimersByTimeAsync(1);
    expect(runner.view.phase).toBe("submitted");
    expect(network.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
  });
  it("does not replay when an unreadable status is followed by revocation", async () => {
    network
      .mockResolvedValueOnce(retry(1))
      .mockResolvedValueOnce(new Response("broken"))
      .mockResolvedValueOnce(new Response(null, { status: 401 }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(3000);
    expect(runner.view.phase).toBe("invalid");
    expect(network.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
  });
  it("drops the pending body while a status read is stalled and keeps polling", async () => {
    const late = deferred();
    network
      .mockResolvedValueOnce(retry(28))
      .mockReturnValueOnce(late.promise)
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...status, status: "timed_out" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(30000);
    expect(runner.view.phase).toBe("pending");
    await vi.advanceTimersByTimeAsync(4000);
    expect(network.mock.calls[2]?.[1]?.signal?.aborted).toBe(true);
    late.resolve(json(status));
    await vi.advanceTimersByTimeAsync(1000);
    expect(network.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
    expect(runner.view.phase).toBe("timed_out");
  });

  it.each([
    { started_at: null },
    { started_at: "2026-01-01T00:03:00Z" },
    { answers: { one: { revision: 1, option_id: "a" } } },
    { answers: { missing: { revision: 1, text: "test" } } },
    {
      items: [{ id: "one", type: "single_choice", prompt: "Question", options: [{ id: "a", label: "First" }] }],
      answers: { one: { revision: 1, option_id: "b" } },
    },
    {
      items: [{ id: "one", type: "multiple_choice", prompt: "Question", options: [{ id: "a", label: "First" }] }],
      answers: { one: { revision: 1, option_ids: ["a", "a"] } },
    },
    {
      assessment: { ...state.assessment, kind: "disc" },
      items: [{ id: "one", statements: ["a", "b", "c", "d"] }],
      answers: { one: { revision: 1, most: "a", least: "e" } },
    },
  ])("refuses malformed state %j", async (patch) => {
    runner.close();
    network.mockResolvedValueOnce(json({ ...state, ...patch }));
    runner = new Runner(
      "link",
      () => true,
      () => {},
      () => {},
    );
    runner.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(runner.view.state).toBeUndefined();
    runner.edit("one", { text: "First" });
    runner.submit();
    expect(network).toHaveBeenCalledTimes(2);
  });
  it("tightens payload expiry from an outstanding save during recovery", async () => {
    const save = deferred();
    network
      .mockReturnValueOnce(save.promise)
      .mockResolvedValueOnce(retry(2))
      .mockResolvedValueOnce(retry(2))
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...status, status: "timed_out" }));
    runner.edit("one", { text: "Last answer" });
    await vi.advanceTimersByTimeAsync(500);
    runner.submit();
    save.resolve(json({ ...status, revision: 1, saved_at: now, server_now: "2026-01-01T00:02:29Z" }));
    await vi.advanceTimersByTimeAsync(8000);
    expect(network.mock.calls.filter(([, init]) => init?.method === "POST").map(([, init]) => init?.body)).toEqual([
      '{"answers":{"one":{"text":"Last answer","revision":1}}}',
    ]);
    expect(runner.view.phase).toBe("timed_out");
  });
  it("keeps answers hidden when a suspended recheck fails past display expiry", async () => {
    const read = deferred();
    network.mockReturnValueOnce(read.promise).mockResolvedValueOnce(json(state));
    await vi.advanceTimersByTimeAsync(20000);
    const time = vi.spyOn(performance, "now").mockReturnValue(30001);
    read.resolve(retry(5));
    await vi.advanceTimersByTimeAsync(0);
    expect(runner.view.state).toBeUndefined();
    runner.submit();
    expect(network).toHaveBeenCalledTimes(2);
    time.mockRestore();
  });
  it("uses status only when a recheck delay spans zero and payload expiry", async () => {
    network
      .mockResolvedValueOnce(json({ ...state, server_now: "2026-01-01T00:01:59Z" }))
      .mockResolvedValueOnce(retry(35))
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...status, status: "timed_out" }));
    await vi.advanceTimersByTimeAsync(40000);
    expect(runner.view.phase).toBe("pending");
    expect(network).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(17000);
    expect(network.mock.calls.slice(3).map(([url]) => url)).toEqual([
      "/v1/assessments/current/submit-status",
      "/v1/assessments/current/submit-status",
    ]);
    expect(runner.view.phase).toBe("timed_out");
  });
  it.each([new Response("broken"), json({ ...status, deadline_at: "2026-01-01T00:03:00Z" })])(
    "keeps recovery pending without replay for unreadable or inconsistent status",
    async (response) => {
      network
        .mockRejectedValueOnce(new Error())
        .mockResolvedValueOnce(new Response(null, { status: 422 }))
        .mockResolvedValueOnce(response)
        .mockResolvedValueOnce(json({ ...status, status: "submitted" }));
      runner.edit("one", { text: "Submit only" });
      runner.submit();
      await vi.advanceTimersByTimeAsync(1000);
      expect(runner.view.phase).toBe("pending");
      await vi.advanceTimersByTimeAsync(3000);
      expect(network.mock.calls.filter(([, init]) => init?.method === "POST").map(([, init]) => init?.body)).toEqual([
        '{"answers":{"one":{"text":"Submit only","revision":1}}}',
      ]);
      expect(runner.view.phase).toBe("submitted");
    },
  );
  it.each(["age", "cutoff"])("rechecks the %s bound after scheduling replay", async (bound) => {
    network
      .mockResolvedValueOnce(retry(1))
      .mockResolvedValueOnce(json({ ...status, server_now: bound === "age" ? now : "2026-01-01T00:02:27Z" }))
      .mockResolvedValueOnce(json({ ...status, status: "timed_out" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(1000);
    const time = vi.spyOn(performance, "now").mockReturnValue(bound === "age" ? 6000 : 4000);
    await vi.advanceTimersByTimeAsync(1);
    time.mockReturnValue(bound === "age" ? 7000 : 5000);
    await vi.advanceTimersByTimeAsync(1000);
    time.mockRestore();
    expect(network.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
    expect(runner.view.phase).toBe("timed_out");
  });
  it("honors a delayed status refusal even when the request has expired", async () => {
    const late = deferred();
    network
      .mockResolvedValueOnce(retry(1))
      .mockReturnValueOnce(late.promise)
      .mockResolvedValueOnce(json({ ...status, status: "submitted" }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(1000);
    const time = vi.spyOn(performance, "now").mockReturnValue(6000);
    late.resolve(retry(9));
    await vi.advanceTimersByTimeAsync(8999);
    expect(network).toHaveBeenCalledTimes(3);
    time.mockReturnValue(15000);
    await vi.advanceTimersByTimeAsync(1);
    time.mockRestore();
    expect(runner.view.phase).toBe("submitted");
  });

  const invited = { ...state, status: "invited", started_at: null, deadline_at: null, items: null, answers: null };
  const notice = { version: 2, sha256: "updated", text: "Updated" };
  const changed = () =>
    Response.json(
      {
        status: 409,
        type: "urn:talvoro:problem:notice-changed",
        title: "Changed",
        detail: "Changed",
        notice,
      },
      { status: 409 },
    );
  it("replaces an outstanding recheck when the notice conflict arrives first", async () => {
    runner.close();
    const start = deferred();
    const stale = deferred();
    const fresh = deferred();
    network
      .mockReset()
      .mockResolvedValueOnce(json(invited))
      .mockReturnValueOnce(start.promise)
      .mockReturnValueOnce(stale.promise)
      .mockReturnValueOnce(fresh.promise);
    runner = new Runner(
      "link",
      () => true,
      () => {},
      () => {},
    );
    runner.open();
    await vi.advanceTimersByTimeAsync(19000);
    runner.start();
    await vi.advanceTimersByTimeAsync(2000);
    start.resolve(changed());
    await vi.advanceTimersByTimeAsync(0);
    expect(network.mock.calls[3]?.[1]?.method).toBe("GET");
    stale.resolve(json(invited));
    await vi.advanceTimersByTimeAsync(0);
    expect(runner.view.state?.notice).toEqual(notice);
    fresh.resolve(json({ ...invited, notice }));
    await vi.advanceTimersByTimeAsync(0);
    expect(runner.view.noticeChanged).toBe(true);
    runner.start();
    expect(network.mock.calls[4]?.[1]?.body).toBe('{"notice_version":2,"notice_sha256":"updated"}');
  });
  it.each(["started", "notice-changed"])("reconciles a late start result: %s", async (outcome) => {
    runner.close();
    const late = deferred();
    network
      .mockReset()
      .mockResolvedValueOnce(json(invited))
      .mockReturnValueOnce(late.promise)
      .mockResolvedValueOnce(json(invited))
      .mockResolvedValueOnce(json(state));
    runner = new Runner(
      "link",
      () => true,
      () => {},
      () => {},
    );
    runner.open();
    await vi.advanceTimersByTimeAsync(19000);
    runner.start();
    await vi.advanceTimersByTimeAsync(1000);
    expect(runner.view.starting).toBe(true);
    runner.start();
    expect(network).toHaveBeenCalledTimes(3);
    late.resolve(outcome === "started" ? json(state) : changed());
    await vi.advanceTimersByTimeAsync(0);
    if (outcome === "started") {
      expect(runner.view.phase).toBe("started");
      expect(network.mock.calls[3]?.[1]?.method).toBe("GET");
    } else {
      expect(runner.view.state?.notice).toEqual(notice);
      expect(runner.view.noticeChanged).toBe(true);
      runner.start();
      expect(network.mock.calls[3]?.[1]?.body).toBe('{"notice_version":2,"notice_sha256":"updated"}');
    }
  });
  it.each([true, false])("keeps save acknowledgement across an unavailable read (PUT first %s)", async (first) => {
    const save = deferred();
    const read = deferred();
    network.mockReturnValueOnce(save.promise).mockReturnValueOnce(read.promise).mockResolvedValueOnce(json(state));
    await vi.advanceTimersByTimeAsync(19000);
    runner.edit("one", { text: "First" });
    await vi.advanceTimersByTimeAsync(1000);
    const acknowledge = () => save.resolve(json({ ...status, revision: 1, saved_at: now }));
    if (first) acknowledge();
    read.resolve(retry(2));
    await vi.advanceTimersByTimeAsync(0);
    if (!first) acknowledge();
    await vi.advanceTimersByTimeAsync(2000);
    expect(runner.view.saves?.one).toBe("saved");
    expect(network).toHaveBeenCalledTimes(4);
  });
  it("coalesces edits during Retry-After and resumes after a failed recheck", async () => {
    network
      .mockResolvedValueOnce(retry(3))
      .mockResolvedValueOnce(retry(4))
      .mockResolvedValueOnce(json(state))
      .mockResolvedValueOnce(json({ ...status, saved_at: now, revision: 3 }));
    await vi.advanceTimersByTimeAsync(19000);
    runner.edit("one", { text: "First" });
    await vi.advanceTimersByTimeAsync(100);
    runner.edit("one", { text: "Second" });
    runner.edit("one", { text: "Third" });
    await vi.advanceTimersByTimeAsync(4899);
    expect(network).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(1);
    expect(network.mock.calls[4]?.[1]?.body).toBe('{"text":"Third","revision":3}');
    expect(runner.view.saves?.one).toBe("saved");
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
    network.mockResolvedValueOnce(retry(30));
    runner.edit("one", { text: "Still pending" });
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
    expect(network).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(5000);
    const body = '{"answers":{"one":{"text":"Still pending","revision":1}}}';
    expect(network.mock.calls[2]?.[1]?.body).toBe(body);
    expect(network.mock.calls[4]?.[1]?.body).toBe(body);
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
    network.mockResolvedValueOnce(retry(30));
    runner.edit("one", { text: "Submit only" });
    network
      .mockRejectedValueOnce(new Error())
      .mockResolvedValueOnce(json(status))
      .mockResolvedValueOnce(json({ ...state, status: "submitted", items: null, answers: null }));
    runner.submit();
    await vi.advanceTimersByTimeAsync(2000);
    expect(network.mock.calls[3]?.[0]).toBe("/v1/assessments/current/submit-status");
    const body = '{"answers":{"one":{"text":"Submit only","revision":1}}}';
    expect(network.mock.calls[2]?.[1]?.body).toBe(body);
    expect(network.mock.calls[4]?.[1]?.body).toBe(body);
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
