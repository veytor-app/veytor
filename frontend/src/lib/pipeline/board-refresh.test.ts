import { QueryClient, QueryObserver } from "@tanstack/react-query";

import { afterEach, expect, it, vi } from "vitest";

import { ApiError, apiClient } from "@/lib/api-client";
import { applicationOffersQuery } from "@/lib/offers/api";

import { pipelineKey } from "./api";
import { createBoardRefresh, HUNG_REFRESH_POLLS, hasPendingCard } from "./board-refresh";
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
