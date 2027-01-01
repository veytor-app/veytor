import { type ApiClient, ApiError, createApiClient, INVALID_RESPONSE_TYPE } from "./api-client";
import type { components } from "./api-types.gen";

export type InterviewRoom = components["schemas"]["InterviewRoom"];
type Notice = components["schemas"]["RoomNotice"];

/** One lifetime for a mounted attempt, including media and outstanding answers. */
export function createAttemptScope() {
  const controller = new AbortController();
  const { signal } = controller;
  return {
    signal,
    stop: () => controller.abort(),
    registerCleanup(cancel: () => void) {
      if (signal.aborted) cancel();
      else signal.addEventListener("abort", cancel, { once: true });
      return () => signal.removeEventListener("abort", cancel);
    },
    async accept<T>(pending: Promise<T>, apply: (value: T) => void) {
      let value: T;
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

/** A public invitation has its own credentials and must not trigger staff session redirects. */
export function interviewRoomApi(
  token: string,
  client: ApiClient = createApiClient({ baseUrl: import.meta.env.VITE_API_BASE_URL }),
) {
  const headers = { Authorization: `Interview ${token}` };
  return {
    /** The attempt host supplies a typed operation. Credentials stay in this closure. */
    request<T>(
      signal: AbortSignal,
      operation: (client: ApiClient, options: { headers: HeadersInit; signal: AbortSignal }) => Promise<T>,
    ) {
      signal.throwIfAborted();
      return operation(client, { headers, signal });
    },
    async load(signal: AbortSignal) {
      const room = await client.GET("/v1/interview-room", { headers, signal });
      const notices = room?.notices;
      if (
        !room?.locale ||
        !room.job_title ||
        !room.organization_name ||
        (room.consent !== "active" && room.consent !== "none") ||
        ![notices?.privacy, notices?.ai_disclosure, notices?.interview_recording].every(
          (notice) => notice?.text?.trim() && Number.isInteger(notice.version) && notice.sha256,
        )
      ) {
        throw new ApiError({ type: INVALID_RESPONSE_TYPE, title: "Incomplete interview room", status: 502 });
      }
      return room;
    },
    consent: (notice: Notice, signal?: AbortSignal) =>
      client.POST("/v1/interview-room/consent", {
        headers,
        signal,
        body: { notice_version: notice.version, notice_sha256: notice.sha256 },
      }),
    optOut: (signal?: AbortSignal) => client.POST("/v1/interview-room/opt-out", { headers, signal }),
  };
}
