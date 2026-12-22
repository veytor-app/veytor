import { MutationObserver, QueryClient, QueryObserver } from "@tanstack/react-query";

import { describe, expect, it } from "vitest";

import { ceilingMutation, codeChannel, publicWarning } from "./code-channel";

describe("public code allowance", () => {
  it.each([
    [4, 10, null],
    [5, 10, "half"],
    [7, 10, "half"],
    [8, 10, "critical"],
    [10, 10, "spent"],
    [11, 10, "spent"],
    [8, 11, "half"],
  ] as const)("reports %i of %i", (sent, allowance, expected) => {
    expect(publicWarning({ sent, allowance })).toBe(expected);
  });
});

it("never publishes a delayed ceiling response to the next organization", async () => {
  const client = new QueryClient();
  const key: readonly string[] = codeChannel.queryKey;
  const lane = { sent: 0, allowance: 10 };
  const first = {
    daily_ceiling: 100,
    deferred_privacy_notices: 17,
    day: "2026-12-21",
    channel_configured: true,
    phone_form: true,
    phone_sign_in: true,
    today_ceiling: 100,
    lanes: { public: lane, confirm: lane, notice: lane, recovery: lane },
  };
  const second = { ...first, today_ceiling: 20, daily_ceiling: 20, deferred_privacy_notices: 0 };
  let release!: () => void;
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  let notify!: () => void;
  const started = new Promise<void>((resolve) => {
    notify = resolve;
  });
  const mutation = new MutationObserver(client, {
    ...ceilingMutation(client),
    mutationFn: async () => {
      notify();
      await held;
      return first;
    },
  });
  const saving = mutation.mutate({ today: false, value: 100 });
  await started;
  client.clear();
  client.setQueryData(key, second);
  const seen: unknown[] = [];
  const observer = new QueryObserver(client, { queryKey: key, staleTime: Infinity, queryFn: async () => second });
  const unsubscribe = observer.subscribe(({ data }) => seen.push(data));
  release();
  await saving;
  unsubscribe();
  expect(seen.length).toBeGreaterThan(0);
  for (const value of seen) expect(value).toEqual(second);
  expect(client.getQueryData(key)).toEqual(second);
});
