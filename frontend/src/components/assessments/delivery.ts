import { useEffect, useRef, useState } from "react";

import type { StaffAssessmentsProps, Submission } from "./contract";

const recheck = 20_000;
const lifetime = 30_000;

export function useSubmissions(read: StaffAssessmentsProps["read"]) {
  const [items, setItems] = useState<Submission[]>();
  const [error, setError] = useState<unknown>();
  const [expiresAt, setExpiresAt] = useState(0);
  const reload = useRef<() => void>(undefined);

  useEffect(() => {
    let request: AbortController | undefined;
    let nextRead: number;
    let expiry: number;
    function invalidate() {
      clearTimeout(nextRead);
      clearTimeout(expiry);
      request?.abort();
      setExpiresAt(0);
    }
    function check() {
      clearTimeout(nextRead);
      request?.abort();
      if (document.hidden) return;
      const controller = new AbortController();
      request = controller;
      const dispatched = performance.now();
      nextRead = window.setTimeout(check, lifetime);
      void read(controller.signal).then(
        ({ items }) => {
          if (controller.signal.aborted || document.hidden) return;
          const age = performance.now() - dispatched;
          if (age >= lifetime) {
            check();
            return;
          }
          setItems(items);
          setError(undefined);
          clearTimeout(nextRead);
          clearTimeout(expiry);
          setExpiresAt(dispatched + lifetime);
          expiry = window.setTimeout(() => setExpiresAt(0), lifetime - age);
          nextRead = window.setTimeout(check, Math.max(0, recheck - age));
        },
        (failure: unknown) => {
          if (!controller.signal.aborted) setError(failure);
        },
      );
    }

    function refresh() {
      invalidate();
      check();
    }
    reload.current = refresh;
    refresh();
    document.addEventListener("visibilitychange", refresh);
    window.addEventListener("pagehide", invalidate);
    const restore = (event: PageTransitionEvent) => {
      if (event.persisted) refresh();
    };
    window.addEventListener("pageshow", restore);
    return () => {
      reload.current = undefined;
      invalidate();
      document.removeEventListener("visibilitychange", refresh);
      window.removeEventListener("pagehide", invalidate);
      window.removeEventListener("pageshow", restore);
    };
  }, [read]);

  return {
    items,
    error,
    fresh: performance.now() < expiresAt,
    reload: (voided?: Submission) => {
      if (voided) {
        setItems((current) => current?.map((item) => (item.id === voided.id ? voided : item)));
      }
      reload.current?.();
    },
  };
}
