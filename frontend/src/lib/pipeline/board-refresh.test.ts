import { QueryClient, QueryObserver } from "@tanstack/react-query";

import { afterEach, expect, it, vi } from "vitest";

import { ApiError, apiClient } from "@/lib/api-client";
import { applicationOffersQuery } from "@/lib/offers/api";

import { pipelineKey } from "./api";
import { createBoardRefresh, HUNG_REFRESH_POLLS, hasPendingCard, readPendingCards } from "./board-refresh";
import type { LiveEvent } from "./live";

const moved: LiveEvent = {
  kind: "applications_moved",
  id: "1",
  data: { job_id: "job", stage_ids: ["applied"], application_ids: ["a"] },
};

type Read = { resolve: () => void; reject: () => void };

const clients: QueryClient[] = [];
afterEach(() => {
  for (const client of clients.splice(0)) client.clear();
});

/** A board with one active query, its board read, which the test answers read by read. */
function openBoard() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  clients.push(client);
  const pending: Read[] = [];
  let started = 0;
  const observer = new QueryObserver(client, {
    queryKey: [...pipelineKey("unit"), "board", "job"],
    initialData: 0,
    staleTime: Number.POSITIVE_INFINITY,
    queryFn: () =>
      new Promise<number>((resolve, reject) => {
        const read = ++started;
        pending.push({ resolve: () => resolve(read), reject: () => reject(new Error("unavailable")) });
      }),
  });
  observer.subscribe(() => {});
  const onRead = vi.fn();
  const onFailed = vi.fn();
  const onDenied = vi.fn();
  const reads = createBoardRefresh({ onRead, onFailed, onDenied });
  const target = { client, unit: "unit", job: "job" };
  return {
    reads,
    target,
    onRead,
    onFailed,
    onDenied,
    started: () => started,
    poll: () => reads.poll(target, () => {}),
    /** Waits for the read with this number to start, so it can be answered. */
    async read(number: number) {
      await vi.waitFor(() => expect(started).toBeGreaterThanOrEqual(number));
      const read = pending[number - 1];
      if (!read) throw new Error(`Read ${number} did not start.`);
      return read;
    },
  };
}

it("reports a full pass while more passes are queued", async () => {
  const board = openBoard();
  const done = board.reads.refresh(board.target);
  board.poll();
  (await board.read(1)).resolve();
  const next = await board.read(2);
  expect(board.onRead).toHaveBeenCalledTimes(1);
  next.resolve();
  await done;
});

it("reports a full pass in a loop that an event started", async () => {
  const board = openBoard();
  const done = board.reads.refresh(board.target, moved);
  board.poll();
  (await board.read(1)).resolve();
  const next = await board.read(2);
  // The first pass read only what the event named.
  expect(board.onRead).not.toHaveBeenCalled();
  next.resolve();
  await done;
  expect(board.onRead).toHaveBeenCalledTimes(1);
});

it("does not take a read of what an event named for a full pass", async () => {
  const board = openBoard();
  const done = board.reads.refresh(board.target, moved);
  (await board.read(1)).resolve();
  await done;
  expect(board.onRead).not.toHaveBeenCalled();
});

it("reports a failed read and reads no further", async () => {
  const board = openBoard();
  const done = board.reads.refresh(board.target);
  board.poll();
  (await board.read(1)).reject();
  await done;
  expect(board.onFailed).toHaveBeenCalledTimes(1);
  expect(board.onRead).not.toHaveBeenCalled();
  expect(board.started()).toBe(1);
});

it("restarts a hung refresh after enough polls", async () => {
  const board = openBoard();
  const hung = board.reads.refresh(board.target);
  await board.read(1);
  for (let poll = 1; poll < HUNG_REFRESH_POLLS; poll++) board.poll();
  expect(board.started()).toBe(1);
  board.poll();
  (await board.read(2)).resolve();
  await hung;
  await vi.waitFor(() => expect(board.onRead).toHaveBeenCalledTimes(1));
  expect(board.onFailed).not.toHaveBeenCalled();
});

it("queues one more read for a stream error during a refresh, without restarting it", async () => {
  const board = openBoard();
  const done = board.reads.refresh(board.target);
  const first = await board.read(1);
  board.reads.fallback(board.target);
  board.reads.fallback(board.target);
  expect(board.started()).toBe(1);
  first.resolve();
  (await board.read(2)).resolve();
  await done;
  expect(board.started()).toBe(2);
});

it.each(["applications_moved", "candidates_changed", "resync"])(
  "reads an open application's offers again as a background read on %s",
  async (kind) => {
    const get = vi.spyOn(apiClient, "GET").mockResolvedValue({ items: [] } as never);
    const client = new QueryClient();
    clients.push(client);
    const observer = new QueryObserver(client, applicationOffersQuery("unit", "a"));
    observer.subscribe(() => {});
    await vi.waitFor(() => expect(client.isFetching()).toBe(0));
    get.mockClear();

    const reads = createBoardRefresh({ onRead: vi.fn(), onFailed: vi.fn(), onDenied: vi.fn() });
    await reads.refresh({ client, unit: "unit", job: "job" }, kind === "resync" ? undefined : { ...moved, kind });

    await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(1));
    expect(get.mock.calls[0]?.[1]).toMatchObject({ headers: { "X-Talvoro-Background": "1" } });
    get.mockRestore();
  },
);

/** An open drawer whose fit read answers `status`. */
async function openDrawerFit(status: number) {
  const board = openBoard();
  const fit = new QueryObserver(board.target.client, {
    queryKey: [...pipelineKey("unit"), "application", "a", "fit"],
    queryFn: () => Promise.reject(new ApiError({ type: "about:blank", title: "unavailable", status })),
  });
  fit.subscribe(() => {});
  await vi.waitFor(() => expect(fit.getCurrentResult().isError).toBe(true));
  const done = board.reads.refresh(board.target);
  (await board.read(1)).resolve();
  await done;
  return board;
}

it("leaves a failed fit read to the drawer", async () => {
  const board = await openDrawerFit(500);
  expect(board.onFailed).not.toHaveBeenCalled();
  expect(board.onRead).toHaveBeenCalledTimes(1);
});

it("ends the board when the fit read finds the session gone", async () => {
  const board = await openDrawerFit(401);
  expect(board.onDenied).toHaveBeenCalledWith(401);
});

it("still marks the board as failed when its own read fails", async () => {
  const board = openBoard();
  const done = board.reads.refresh(board.target);
  (await board.read(1)).reject();
  await done;
  expect(board.onFailed).toHaveBeenCalledTimes(1);
});

it("reads the cards without restarting a running refresh", async () => {
  const board = openBoard();
  const done = board.reads.refresh(board.target);
  await board.read(1);
  await board.reads.cards(board.target);
  expect(board.started()).toBe(1);
  (await board.read(1)).resolve();
  await done;
  const cards = board.reads.cards(board.target);
  (await board.read(2)).resolve();
  await cards;
});

it("finds a Pending card among the loaded columns", () => {
  const { target } = openBoard();
  const key = [...pipelineKey("unit"), "column", "job", "applied"];
  const column = (status: string) => ({ pages: [{ items: [{ fit: { status } }] }] });
  const observer = new QueryObserver(target.client, {
    queryKey: key,
    staleTime: Number.POSITIVE_INFINITY,
    initialData: column("pending"),
  });
  observer.subscribe(() => {});
  expect(hasPendingCard(target)).toBe(true);
  target.client.setQueryData(key, column("scored"));
  expect(hasPendingCard(target)).toBe(false);
});

it.each([
  ["a visible tab with no drag", "visible", false, 1],
  ["a hidden tab", "hidden", false, 0],
  ["a drag in progress", "visible", true, 0],
])("reads Pending cards on the timer: %s", (_, visibilityState, held, reads) => {
  vi.stubGlobal("document", { visibilityState });
  const { target } = openBoard();
  const observer = new QueryObserver(target.client, {
    queryKey: [...pipelineKey("unit"), "column", "job", "applied"],
    staleTime: Number.POSITIVE_INFINITY,
    initialData: { pages: [{ items: [{ fit: { status: "pending" } }] }] },
  });
  observer.subscribe(() => {});
  const cards = vi.fn();
  readPendingCards({ cards }, target, () => held);
  expect(cards).toHaveBeenCalledTimes(reads);
  vi.unstubAllGlobals();
});

/** A board whose other queries are open too, with the reads each one sends. */
function openPanels(board: ReturnType<typeof openBoard>) {
  const sent: Record<string, number> = {};
  const release: (() => void)[] = [];
  for (const key of [
    ["stages", "job"],
    ["column", "job", "applied"],
    ["application", "a"],
  ]) {
    const name = key[0] as string;
    const observer = new QueryObserver(board.target.client, {
      queryKey: [...pipelineKey("unit"), ...key],
      initialData: 0,
      staleTime: Number.POSITIVE_INFINITY,
      queryFn: () => {
        sent[name] = (sent[name] ?? 0) + 1;
        return new Promise<number>((resolve) => release.push(() => resolve(1)));
      },
    });
    observer.subscribe(() => {});
  }
  return {
    sent,
    release: () => {
      for (const resolve of release.splice(0)) resolve();
    },
  };
}

it("reads the cards alone, and keeps the targets of an event that arrives meanwhile", async () => {
  const board = openBoard();
  const panels = openPanels(board);
  const done = board.reads.cards(board.target);
  const first = await board.read(1);
  void board.reads.refresh(board.target, moved);
  first.resolve();
  panels.release();
  (await board.read(2)).resolve();
  await vi.waitFor(() => expect(panels.sent.column).toBe(2));
  panels.release();
  await done;
  // The event reads the open drawer as it always does; the stages, which only a full pass reads, stay.
  expect(panels.sent).toEqual({ column: 2, application: 1 });
});

it("does not read the cards while the stages are being read", async () => {
  const board = openBoard();
  const panels = openPanels(board);
  void board.target.client.refetchQueries({ queryKey: [...pipelineKey("unit"), "stages", "job"] });
  await board.reads.cards(board.target);
  expect(board.started()).toBe(0);
  panels.release();
});
