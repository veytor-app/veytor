import { useEffect, useRef, useState } from "react";

import type { StaffAssessmentsProps, Submission } from "./contract";

const lifetime = 30_000;

export function useSubmissions(read: StaffAssessmentsProps["read"]) {
  const [items, setItems] = useState<Submission[]>();
  const [error, setError] = useState<unknown>();
  const [fresh, setFresh] = useState(false);
  const reload = useRef<() => void>(undefined);

  useEffect(() => {
    let request: AbortController | undefined;
    let timer: number;
    function invalidate() {
      clearTimeout(timer);
      request?.abort();
      setFresh(false);
    }
    function refresh() {
      invalidate();
      if (document.hidden) return;
      const controller = new AbortController();
      request = controller;
      const dispatched = performance.now();
      timer = window.setTimeout(refresh, lifetime);
      void read(controller.signal).then(
        ({ items }) => {
          if (controller.signal.aborted || document.hidden) return;
          if (performance.now() - dispatched >= lifetime) {
            refresh();
            return;
          }
          setItems(items);
          setError(undefined);
          setFresh(true);
        },
        (failure: unknown) => {
          if (!controller.signal.aborted) setError(failure);
        },
      );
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

  return { items, error, fresh, reload: () => reload.current?.() };
}
