// Binds the attempt host to the live room: every operation goes through the entry's consent slot.
import { type ApiClient, isApiError } from "@/lib/api-client";

import { AttemptHost, type AttemptPort } from "./attempt-host";
import type { AttemptSlot } from "./entry";

const webm = "audio/webm";

type RequestOptions = { headers: HeadersInit; signal: AbortSignal };

/** The room operations of spec §7.6 on the generated `/v1/interview-room` paths. */
export function liveAttemptPort({ request, refresh }: Pick<AttemptSlot, "request" | "refresh">): AttemptPort {
  async function send<T>(operation: (client: ApiClient, options: RequestOptions) => Promise<T>) {
    try {
      return await request(operation);
    } catch (error) {
      // Consent lapsed: the entry reads the room again and asks for it.
      if (isApiError(error) && error.status === 409 && error.type === "urn:talvoro:problem:consent-required") refresh();
      throw error;
    }
  }
  return {
    start: (mode) =>
      send((client, options) => client.POST("/v1/interview-room/attempts", { ...options, body: { mode } })),
    answer: (attempt_id, { audio, ...fields }) => {
      const form = new FormData();
      form.set("client_turn_id", fields.client_turn_id);
      form.set("question_id", fields.question_id);
      form.set("start_ms", String(fields.start_ms));
      form.set("end_ms", String(fields.end_ms));
      form.set("audio", new Blob([audio], { type: webm }), "answer.webm");
      return send((client, options) =>
        client.POST("/v1/interview-room/attempts/{attempt_id}/answers", {
          ...options,
          params: { path: { attempt_id } },
          // The generated type of a binary part is `string`; the serializer sends the form itself.
          body: { ...fields, audio: "" },
          bodySerializer: () => form,
        }),
      );
    },
    end: (attempt_id) =>
      send((client, options) =>
        client.POST("/v1/interview-room/attempts/{attempt_id}/end", { ...options, params: { path: { attempt_id } } }),
      ),
    upload: async (attempt_id, recording) => {
      await send((client, { headers, signal }) =>
        client.PUT("/v1/interview-room/attempts/{attempt_id}/recording", {
          signal,
          headers: { ...headers, "Content-Type": webm },
          params: { path: { attempt_id } },
          body: "",
          bodySerializer: () => recording,
        }),
      );
    },
    read: () => send((client, options) => client.GET("/v1/interview-room", options)),
  };
}

/** The attempts of a room whose recording consent is active. */
export function LiveAttempt({ slot }: { slot: AttemptSlot }) {
  const { room, signal, accept, registerCleanup } = slot;
  return (
    <AttemptHost
      locale={room.locale}
      attempts={room.attempts}
      currentAttempt={room.current_attempt ?? null}
      status={room.status}
      scope={{ signal, accept, registerCleanup }}
      port={liveAttemptPort(slot)}
      onInvalidLink={slot.refresh}
    />
  );
}
