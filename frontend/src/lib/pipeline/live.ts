import { useCallback, useEffect, useRef, useState } from "react";

import { useQueryClient } from "@tanstack/react-query";

import { buildUrl } from "@/lib/api-client";
import { backgroundReads } from "@/lib/background-reads";

import { pipelineKey } from "./api";
import { scorecardsKey } from "./scorecards";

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
 * never extends the session's idle timeout.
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

  const refetchBoard = useCallback(
    () => client.refetchQueries({ queryKey: [...pipelineKey(unit), "board", job], type: "active" }),
    [client, unit, job],
  );
  const refetchColumns = useCallback(
    (stages?: string[]) =>
      stages
        ? Promise.all(
            stages.map((stage) =>
              client.refetchQueries({ queryKey: [...pipelineKey(unit), "column", job, stage], type: "active" }),
            ),
          )
        : client.refetchQueries({ queryKey: [...pipelineKey(unit), "column", job], type: "active" }),
    [client, unit, job],
  );
  const refetchStages = useCallback(
    () => client.refetchQueries({ queryKey: [...pipelineKey(unit), "stages", job], type: "active" }),
    [client, unit, job],
  );

  /** Every read the client starts on its own is a background read: it never extends the session. */
  const background = useCallback((work: () => Promise<unknown>) => {
    void backgroundReads(work);
  }, []);

  const apply = useCallback(
    (event: LiveEvent) => {
      switch (event.kind) {
        case "resync":
          // The client may have missed events: the whole board and every loaded column page again.
          background(() => Promise.all([refetchBoard(), refetchColumns(), refetchStages()]));
          return;
        case "delayed":
          setState("delayed");
          return;
        case "live":
          setState("live");
          return;
        case "ended":
          // The session or its permission is gone: no retry. The board re-checks it through the
          // normal API, so an expired session shows the sign-in page.
          held.current = [];
          source.current?.close();
          source.current = null;
          setState("ended");
          background(() => refetchBoard());
          return;
        case "reconnect":
          // The server is shutting down; the browser reconnects to the next instance by itself.
          return;
        default: {
          const { data } = event;
          if (!data) return;
          background(async () => {
            const reads: Promise<unknown>[] = [refetchBoard()];
            if (event.kind === "stages_changed") reads.push(refetchStages());
            if (data.stage_ids.length) reads.push(refetchColumns(data.stage_ids));
            // A candidate's change can take their card out of a filtered column: every loaded page.
            if (event.kind === "candidates_changed") reads.push(refetchColumns());
            for (const application of data.application_ids) {
              if (
                event.kind === "panel_changed" ||
                event.kind === "scorecards_changed" ||
                event.kind === "candidates_changed"
              ) {
                reads.push(client.refetchQueries({ queryKey: scorecardsKey(unit, application), type: "active" }));
              }
              reads.push(
                client.refetchQueries({
                  queryKey: [...pipelineKey(unit), "application", application],
                  type: "active",
                }),
              );
            }
            await Promise.all(reads);
          });
        }
      }
    },
    [background, client, refetchBoard, refetchColumns, refetchStages, unit],
  );

  /** Applies the events a drag held back; the board calls it when the drop is done. */
  const flush = useCallback(() => {
    const events = held.current;
    held.current = [];
    for (const event of events) apply(event);
  }, [apply]);

  useEffect(() => {
    if (!hasPosition) return;
    const events = new EventSource(eventsUrl(unit, job, firstPosition.current), { withCredentials: true });
    source.current = events;
    events.onopen = () => setState("live");
    let retry: ReturnType<typeof setTimeout> | undefined;
    events.onerror = () => {
      if (source.current !== events) return;
      setState("closed");
      // A non-200 response such as 429 permanently closes this EventSource.
      if (events.readyState === EventSource.CLOSED) {
        retry = setTimeout(() => setAttempt(attempt + 1), POLL_INTERVAL_MS);
      }
    };
    const receive = (message: MessageEvent<string>) => {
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
  }, [apply, attempt, hasPosition, job, unit]);

  useEffect(() => {
    if (state !== "delayed" && state !== "closed") return;
    const timer = setInterval(() => {
      if (holdRef.current()) {
        held.current.push({ kind: "resync", id: "", data: null });
        return;
      }
      background(() => Promise.all([refetchBoard(), refetchColumns()]));
    }, POLL_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [background, refetchBoard, refetchColumns, state]);

  return { state, flush };
}
