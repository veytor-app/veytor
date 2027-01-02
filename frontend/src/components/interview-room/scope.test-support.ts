// The shape of the room entry's attempt scope, for tests and fixtures.
import type { AttemptScope } from "./port";

export function createAttemptScope(): AttemptScope & { stop: () => void } {
  const controller = new AbortController();
  const { signal } = controller;
  return {
    signal,
    stop: () => controller.abort(),
    registerCleanup(cancel) {
      if (signal.aborted) cancel();
      else signal.addEventListener("abort", cancel, { once: true });
      return () => signal.removeEventListener("abort", cancel);
    },
    async accept(pending, apply) {
      let value: Awaited<typeof pending>;
      try {
        value = await pending;
      } catch (error) {
        if (!signal.aborted) throw error;
        return;
      }
      if (!signal.aborted) apply(value);
    },
  };
}
