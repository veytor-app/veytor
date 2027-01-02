import { describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api-client";
import { interviewRoomApi } from "@/lib/interview-room";

import { liveAttemptPort } from "./live";

const clip = {
  client_turn_id: "00000000-0000-4000-8000-000000000001",
  question_id: "00000000-0000-4000-8000-000000000002",
  start_ms: 10,
  end_ms: 20,
  audio: new Blob(["clip"], { type: "audio/webm;codecs=opus" }),
};

function setup(respond: () => Response = () => Response.json({})) {
  const requests: Request[] = [];
  const api = interviewRoomApi(
    "synthetic",
    createApiClient({
      origin: "https://example.test",
      fetch: async (request) => {
        requests.push(request);
        return respond();
      },
    }),
  );
  const refresh = vi.fn();
  const signal = new AbortController().signal;
  const port = liveAttemptPort({ request: (operation) => api.request(signal, operation), refresh });
  return { port, requests, refresh };
}

const problem = (status: number, name: string) => () =>
  new Response(JSON.stringify({ type: `urn:talvoro:problem:${name}`, title: name, status }), {
    status,
    headers: { "Content-Type": "application/problem+json" },
  });

describe("live attempt port", () => {
  it("sends an answer as the five contract parts", async () => {
    const { port, requests } = setup();
    await port.answer("a1", clip);
    const [request] = requests;
    expect(request?.url).toBe("https://example.test/v1/interview-room/attempts/a1/answers");
    expect(request?.headers.get("Authorization")).toBe("Interview synthetic");
    expect(request?.headers.get("Content-Type")).toMatch(/^multipart\/form-data; boundary=/);
    const form = await request?.formData();
    expect([...(form?.keys() ?? [])]).toEqual(["client_turn_id", "question_id", "start_ms", "end_ms", "audio"]);
    expect(form?.get("start_ms")).toBe("10");
    const audio = form?.get("audio") as File;
    expect(audio.type).toBe("audio/webm");
    expect(await audio.text()).toBe("clip");
  });

  it("puts the recording itself as WebM", async () => {
    const { port, requests } = setup(() => new Response(null, { status: 204 }));
    await port.upload("a1", new Blob(["recording"]));
    const [request] = requests;
    expect(request?.method).toBe("PUT");
    expect(request?.url).toBe("https://example.test/v1/interview-room/attempts/a1/recording");
    expect(request?.headers.get("Content-Type")).toBe("audio/webm");
    expect(request?.headers.get("Authorization")).toBe("Interview synthetic");
    expect(await request?.text()).toBe("recording");
  });

  const operations = {
    start: (port: ReturnType<typeof setup>["port"]) => port.start("official"),
    answer: (port: ReturnType<typeof setup>["port"]) => port.answer("a1", clip),
    end: (port: ReturnType<typeof setup>["port"]) => port.end("a1"),
    upload: (port: ReturnType<typeof setup>["port"]) => port.upload("a1", new Blob(["x"])),
    read: (port: ReturnType<typeof setup>["port"]) => port.read(),
  };

  it.each(Object.entries(operations))("reads the room again when consent lapsed on %s", async (_, operation) => {
    const { port, refresh } = setup(problem(409, "consent-required"));
    await expect(operation(port)).rejects.toMatchObject({ status: 409 });
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it.each([
    [409, "interview-state-conflict"],
    [401, "unauthorized"],
    [503, "unavailable"],
  ] as const)("leaves a %s %s to the host", async (status, name) => {
    const { port, refresh } = setup(problem(status, name));
    await expect(port.start("practice")).rejects.toMatchObject({ status });
    expect(refresh).not.toHaveBeenCalled();
  });
});
