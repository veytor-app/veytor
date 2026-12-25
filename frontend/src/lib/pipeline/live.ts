import { useCallback, useEffect, useRef, useState } from "react";

import { useQueryClient } from "@tanstack/react-query";

import { buildUrl, isApiError } from "@/lib/api-client";
import { refreshActive } from "@/lib/background-reads";
import { bindToIdentity } from "@/lib/session";

import { pipelineKey } from "./api";
import { createBoardRefresh, hasPendingCard } from "./board-refresh";

/**
 * The IDs-only data of one pipeline event (spec §7.10): the job, the stages, and the applications
 * it names. It never carries a name, an email, a stage name, or who made the change.
 */
export type LiveEventData = { job_id: string; stage_ids: string[]; application_ids: string[] };

/** One frame of the board's stream; a control event (`resync`, `delayed`, `live`, `ended`, `reconnect`) has no data. */
export type LiveEvent = { kind: string; id: string; data: LiveEventData | null };

/**
 * What the board shows about its stream: `live` while frames flow, `delayed` when the server cannot
 * read new events yet (or polling stopped), `closed` when no stream is open (the browser retries),
 * and `ended` when the session or its permission is gone and no retry follows.
 */
export type LiveState = "connecting" | "live" | "delayed" | "closed" | "ended";

/** The events that name a change; every other event of the stream is a control event. */
const DATA_EVENTS: Record<string, true> = {
  application_created: true,
  applications_moved: true,
  stages_changed: true,
  panel_changed: true,
  scorecards_changed: true,
  candidates_changed: true,
};

/** The events the client listens to: every data event and every control event of §7.10. */
const EVENT_KINDS = [...Object.keys(DATA_EVENTS), "resync", "delayed", "live", "ended", "reconnect"];

/** The fallback poll while the board is not live (spec §7.10): every 15 seconds. */
export const POLL_INTERVAL_MS = 15_000;

/** How often the board reads its cards again while one of them is Pending. */
const PENDING_CARDS_MS = 30_000;

/**
 * The stream's URL for a board, after the position the board read covered. The ids are opaque:
 * the client never orders them or reads anything from them.
 */
export function eventsUrl(unit: string, job: string, after?: string): string {
  const url = new URL(
    buildUrl(
      import.meta.env.VITE_API_BASE_URL,
      `/v1/business-units/${unit}/jobs/${job}/pipeline/events`,
      window.location.origin,
    ),
  );
  if (after) url.searchParams.set("after", after);
  return url.toString();
}

/**
 * The board's live stream (spec §7.10, ADR 0009), one per open board. It opens after the board
 * read's `events_position`, refetches what a data event names (the board, the named columns and
 * applications, with the active search and filter), refetches the whole board and every loaded
 * column page on `resync`, holds events that arrive during a drag until it ends, polls every 15
 * seconds while the board is not live, and marks every read it starts as a background read so it
 * never extends the session's idle timeout. A stored score records no event, so while a loaded card
 * is Pending a visible tab also reads the cards every 30 seconds.
 *
 * The client never renders an event: it only refetches through the normal API, so the server
 * decides what each viewer sees.
 */
export function useBoardLive({
  unit,
  job,
  position,
  hold,
}: {
  unit: string;
  job: string;
  /** The board read's `events_position`; the stream starts after it, once per board. */
  position: string | undefined;
  /** A drag in progress holds events; they apply after it ends. */
  hold: () => boolean;
}) {
  const client = useQueryClient();
  const [state, setState] = useState<LiveState>("connecting");
  const source = useRef<EventSource | null>(null);
  const [attempt, setAttempt] = useState(0);
  const held = useRef<LiveEvent[]>([]);
  const holdRef = useRef(hold);
  holdRef.current = hold;
  // The stream opens once per board, after the first board read's position; later reads (a filter,
  // an event's refetch) carry new positions but never reopen it: a reconnect resumes from the
  // browser's Last-Event-ID.
  const firstPosition = useRef<string | undefined>(undefined);
  if (firstPosition.current === undefined && position !== undefined) firstPosition.current = position;
  const hasPosition = position !== undefined;

  const [checking, setChecking] = useState(false);
  const [failed, setFailed] = useState(false);
  const [denied, setDenied] = useState<number>();
  const [reads] = useState(() =>
    createBoardRefresh({
      onRead: () => setFailed(false),
      onFailed: () => setFailed(true),
      onDenied: (status) => {
        source.current?.close();
        source.current = null;
        setDenied(status);
        setState("ended");
      },
    }),
  );
  const refresh = useCallback(
    (event?: LiveEvent) => reads.refresh({ client, unit, job }, event),
    [client, job, reads, unit],
  );

  const apply = useCallback(
    (event: LiveEvent) => {
      switch (event.kind) {
        case "delayed":
        case "live":
          setState(event.kind);
          return;
        case "ended":
          held.current = [];
          source.current?.close();
          source.current = null;
          reads.stop();
          setState("closed");
          setChecking(true);
          return;
        case "reconnect":
          setState("closed");
          return;
        case "resync":
          void refresh();
          return;
        default:
          if (event.data) void refresh(event);
      }
    },
    [reads, refresh],
  );

  /** Applies the events a drag held back; the board calls it when the drop is done. */
  const flush = useCallback(() => {
    const events = held.current;
    held.current = [];
    for (const event of events) apply(event);
  }, [apply]);

  const fallback = useCallback(() => reads.fallback({ client, unit, job }), [client, job, reads, unit]);

  useEffect(() => {
    if (!hasPosition || denied || checking) return;
    const events = new EventSource(eventsUrl(unit, job, firstPosition.current), { withCredentials: true });
    source.current = events;
    events.onopen = () => {
      if (source.current === events) setState("live");
    };
    let retry: ReturnType<typeof setTimeout> | undefined;
    events.onerror = () => {
      if (source.current !== events) return;
      setState("closed");
      if (!holdRef.current()) fallback();
      // A non-200 response such as 429 permanently closes this EventSource.
      if (events.readyState === EventSource.CLOSED) {
        retry = setTimeout(() => setAttempt(attempt + 1), POLL_INTERVAL_MS);
      }
    };
    const receive = (message: MessageEvent<string>) => {
      if (source.current !== events) return;
      const id = message.lastEventId;
      // EventSource repeats the previous ID on frames without an id field.
      // Invalidation is idempotent, so apply every frame in a coalesced batch.
      const kind = message.type;
      const data = DATA_EVENTS[kind] ? (JSON.parse(message.data) as LiveEventData) : null;
      const event = { kind, id, data };
      if ((data || kind === "resync") && holdRef.current()) held.current.push(event);
      else apply(event);
    };
    for (const kind of EVENT_KINDS) events.addEventListener(kind, receive as EventListener);
    return () => {
      clearTimeout(retry);
      events.close();
      if (source.current === events) source.current = null;
    };
  }, [apply, attempt, checking, denied, fallback, hasPosition, job, unit]);

  // An expired guard stops delivery immediately, including late callbacks.
  // A fresh authorized snapshot is required before starting another stream.
  useEffect(() => {
    if (!checking || denied || !hasPosition) return;
    const identity = bindToIdentity();
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const authorize = async () => {
      try {
        const snapshots = await refreshActive(client, [...pipelineKey(unit), "board", job]);
        if (!snapshots.length) throw new Error("No active board");
        identity(() => {
          if (!active) return;
          // No cursor forces a resync also for composite snapshots and loaded pages.
          firstPosition.current = "";
          setChecking(false);
          setAttempt((value) => value + 1);
        });
      } catch (error) {
        identity(() => {
          if (!active) return;
          if (isApiError(error) && [401, 403, 404].includes(error.status)) {
            setDenied(error.status);
            setState("ended");
          } else {
            timer = setTimeout(() => void authorize(), POLL_INTERVAL_MS);
          }
        });
      }
    };
    void authorize();
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [checking, client, denied, hasPosition, job, unit]);

  useEffect(() => {
    if (checking || state === "ended" || (!failed && state !== "delayed" && state !== "closed")) return;
    const poll = () => {
      if (holdRef.current()) {
        held.current.push({ kind: "resync", id: "", data: null });
        return;
      }
      reads.poll({ client, unit, job }, poll);
    };
    const timer = setInterval(poll, POLL_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [checking, client, failed, job, reads, state, unit]);

  useEffect(() => {
    if (checking || denied) return;
    const timer = setInterval(() => {
      const target = { client, unit, job };
      if (document.visibilityState !== "visible" || holdRef.current() || !hasPendingCard(target)) return;
      void reads.cards(target);
    }, PENDING_CARDS_MS);
    return () => clearInterval(timer);
  }, [checking, client, denied, job, reads, unit]);

  return { state: failed && state === "live" ? ("delayed" as const) : state, flush, denied };
}
