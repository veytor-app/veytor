import { QueryClient, QueryObserver } from "@tanstack/react-query";

import { afterEach, expect, it, vi } from "vitest";

import { ApiError } from "./api-client";
import { createI18n } from "./i18n";
import {
  attachRecording,
  createInterview,
  currentRead,
  deniesTranscript,
  interviewError,
  interviewQuery,
  isPanelInterviewer,
  isResubmitUnsafe,
  recheckInterview,
  requestSynthesis,
  scorecardDraft,
  synthesisAccess,
  synthesisQuery,
  transcriptQuery,
} from "./recorded-interviews";

afterEach(() => vi.unstubAllGlobals());

function heldResponse() {
  let resolve!: (response: Response) => void;
  const promise = new Promise<Response>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

it("requires the named interviewer to have a panel row for this application and stage", () => {
  const user = { id: "manager", name: "Manager" };
  const interview = { application_id: "application", stage_id: "stage", interviewer: user };
  const scorecards = {
    application_id: "application",
    candidate: { id: "candidate", full_name: null },
    job: { id: "job", title: "Role" },
    stages: [
      {
        stage_id: "stage",
        template: null,
        locked: false,
        submissions: [],
        panel: [{ user, status: "requested" as const, requested_at: "2026-12-30", submitted_at: null }],
      },
    ],
  };
  expect(isPanelInterviewer(interview, user.id, scorecards)).toBe(true);
  expect(isPanelInterviewer(interview, user.id, { ...scorecards, stages: [] })).toBe(false);
  expect(isPanelInterviewer({ ...interview, stage_id: "other" }, user.id, scorecards)).toBe(false);
  expect(isPanelInterviewer({ ...interview, application_id: "other" }, user.id, scorecards)).toBe(false);
  expect(isPanelInterviewer(interview, "another", scorecards)).toBe(false);

  const other = { ...interview, interviewer: { id: "other", name: "Other" } };
  const requested = synthesisAccess(other, user.id, scorecards);
  expect(requested.locked).toBe(true);
  expect(synthesisAccess(interview, user.id, scorecards).locked).toBe(false);
  expect(synthesisAccess({ ...other, stage_id: "other" }, user.id, scorecards).locked).toBe(false);
  expect(synthesisAccess({ ...other, application_id: "other" }, user.id, scorecards).locked).toBe(false);
  expect(synthesisAccess(other, "another", scorecards).locked).toBe(false);
  const outside = synthesisAccess(other, user.id, { ...scorecards, stages: [] });
  expect(outside.locked).toBe(false);
  expect(outside.key).not.toBe(requested.key);
  expect(synthesisAccess(interview, user.id, scorecards).key).not.toBe(
    synthesisAccess(interview, user.id, { ...scorecards, stages: [] }).key,
  );
});

it("prefills only the requested panelist’s current template and leaves missing ratings blank", () => {
  const user = { id: "panelist", name: "Reviewer" };
  const attributes = [{ id: "one", name: "Teamwork", description: "", criterion_id: null }];
  const stage = {
    stage_id: "stage",
    locked: true,
    submissions: [],
    panel: [{ user, status: "requested" as const, requested_at: "2026-12-30", submitted_at: null }],
    template: { id: "template", stage_id: "stage", attributes, created_at: "", updated_at: "" },
  };
  const synthesis = {
    id: "draft",
    status: "completed" as const,
    template: attributes,
    truncated: false,
    completed_at: "",
    created_at: "",
    dropped_items: 0,
    model: null,
    prompt_version: "",
    disclaimer: "",
    items: [
      {
        attribute_id: "one",
        suggested_rating: null,
        evidence: [
          { polarity: "supporting" as const, statement: "Worked together.", citations: [] },
          { polarity: "contradicting" as const, statement: "Missed a handoff.", citations: [] },
        ],
      },
    ],
  };
  expect(scorecardDraft(synthesis, stage, user.id)).toEqual({
    one: { name: "Teamwork", rating: undefined, note: "Worked together. Missed a handoff." },
  });
  expect(scorecardDraft(synthesis, stage, "other")).toBeUndefined();
  expect(
    scorecardDraft(
      synthesis,
      { ...stage, panel: [{ user, requested_at: "2026-12-30", submitted_at: "2026-12-31", status: "submitted" }] },
      user.id,
    ),
  ).toBeUndefined();
  expect(scorecardDraft(synthesis, { ...stage, template: null }, user.id)).toBeUndefined();
  expect(scorecardDraft({ ...synthesis, status: "pending" }, stage, user.id)).toBeUndefined();
});

it.each(["detail", "transcript", "synthesis"])(
  "withholds cached %s while rechecking access and after denial",
  async (kind) => {
    const client = new QueryClient({ defaultOptions: { queries: { staleTime: 30_000, retry: false } } });
    const status = kind === "detail" ? 403 : 410;
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(Response.json({ private: "previous read" }))
      .mockResolvedValueOnce(Response.json({ status, title: "Denied" }, { status }));
    vi.stubGlobal("fetch", fetch);
    if (kind === "synthesis") await client.fetchQuery(synthesisQuery("unit", "id"));
    else if (kind === "detail") await client.fetchQuery(interviewQuery("unit", "id"));
    else await client.fetchQuery(transcriptQuery("unit", "id"));
    const observer =
      kind === "synthesis"
        ? new QueryObserver(client, synthesisQuery("unit", "id"))
        : kind === "detail"
          ? new QueryObserver(client, interviewQuery("unit", "id"))
          : new QueryObserver(client, transcriptQuery("unit", "id"));
    const stop = observer.subscribe(() => {});
    try {
      expect(fetch).toHaveBeenCalledTimes(2);
      expect(currentRead<unknown>(observer.getCurrentResult())).toBeUndefined();
      await vi.waitFor(() => expect(observer.getCurrentResult().isError).toBe(true));
      expect(currentRead<unknown>(observer.getCurrentResult())).toBeUndefined();
    } finally {
      stop();
      client.clear();
    }
  },
);

it("discards a held full synthesis when the panel decision remounts the reader", async () => {
  const client = new QueryClient();
  const full = heldResponse();
  const fetch = vi
    .fn()
    .mockReturnValueOnce(full.promise)
    .mockResolvedValueOnce(Response.json({ locked: true }));
  vi.stubGlobal("fetch", fetch);
  const options = synthesisQuery("unit", "id");
  const outside = new QueryObserver(client, options);
  const leave = outside.subscribe(() => {});
  await vi.waitFor(() => expect(fetch).toHaveBeenCalledOnce());
  leave();
  const requested = new QueryObserver(client, options);
  const stop = requested.subscribe(() => {});
  try {
    await vi.waitFor(() => expect(currentRead(requested.getCurrentResult())).toEqual({ locked: true }));
    full.resolve(Response.json({ status: "completed", items: ["private"] }));
    await full.promise;
    expect(currentRead(requested.getCurrentResult())).toEqual({ locked: true });
    expect(fetch).toHaveBeenCalledTimes(2);
  } finally {
    stop();
    client.clear();
  }
});

it("keeps a denied revisit closed when the same interviewer's earlier request succeeds", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const held = heldResponse();
  const denial = () => Response.json({ status: 403, title: "Denied" }, { status: 403 });
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ id: "id" }))
    .mockReturnValueOnce(held.promise)
    .mockResolvedValueOnce(denial())
    .mockResolvedValueOnce(denial());
  vi.stubGlobal("fetch", fetch);
  const detail = interviewQuery("unit", "id");
  await client.fetchQuery(detail);
  const post = requestSynthesis("unit", "id").then(() => recheckInterview(client, "unit", "id"));
  await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
  const revisit = new QueryObserver(client, detail);
  const stop = revisit.subscribe(() => {});
  try {
    await vi.waitFor(() => expect(revisit.getCurrentResult().isError).toBe(true));
    expect(revisit.getCurrentResult().data).toEqual({ id: "id" });
    held.resolve(Response.json({ id: "pending", status: "pending" }, { status: 202 }));
    await post;
    expect(fetch).toHaveBeenCalledTimes(4);
    expect(revisit.getCurrentResult().isError).toBe(true);
    expect(currentRead(revisit.getCurrentResult())).toBeUndefined();
  } finally {
    stop();
    client.clear();
  }
});

it("clears the interview during a submit denial recheck, before the server answers", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const held = heldResponse();
  vi.stubGlobal(
    "fetch",
    vi
      .fn()
      .mockResolvedValueOnce(Response.json({ id: "id" }))
      .mockReturnValueOnce(held.promise),
  );
  const observer = new QueryObserver(client, interviewQuery("unit", "id"));
  const stop = observer.subscribe(() => {});
  try {
    await vi.waitFor(() => expect(currentRead(observer.getCurrentResult())).toBeDefined());
    const recheck = recheckInterview(client, "unit", "id");
    expect(currentRead(observer.getCurrentResult())).toBeUndefined();
    held.resolve(Response.json({ status: 403, title: "Denied" }, { status: 403 }));
    await recheck;
    expect(observer.getCurrentResult().isError).toBe(true);
    expect(currentRead(observer.getCurrentResult())).toBeUndefined();
  } finally {
    stop();
    client.clear();
  }
});

it("sends a typeless file as WebVTT and distinguishes transcript and recording errors", async () => {
  const fetch = vi.fn(async (request: Request) => {
    const part = (await request.formData()).get("transcript");
    expect(part).toBeInstanceOf(File);
    if (part instanceof File) {
      expect(part.type).toBe("text/vtt");
      expect(part.name).toBe("sample.vtt");
      expect(await part.text()).toBe("WEBVTT");
    }
    return Response.json({ id: "id" }, { status: 201 });
  });
  vi.stubGlobal("fetch", fetch);
  await createInterview("unit", "application", "stage", "manager", new File(["WEBVTT"], "sample.vtt"));
  expect(fetch).toHaveBeenCalledOnce();
  for (const locale of ["en-US", "pt-BR"] as const) {
    const { t } = createI18n(locale);
    const error = new ApiError({ status: 415, type: "about:blank", title: "Unsupported Media Type" });
    expect(interviewError(t, error, "transcript")).toContain("WebVTT");
    expect(interviewError(t, error, "recording")).toContain("WebM");
  }
});

it.each([0, 408, 500])("keeps the recording retry after an unknown outcome (%i)", async (status) => {
  const error = new ApiError({ status, title: "Unknown", type: "about:blank" });
  expect(isResubmitUnsafe(error, undefined)).toBe(true);
  expect(isResubmitUnsafe(error, "interview")).toBe(false);
  const { t } = createI18n("en-US");
  expect(interviewError(t, error, "recording")).toBe(t("interviews.recorded.errors.unknownRecording"));
});

it.each([0, 408, 500, 502, 504])("does not report a failed read as an upload (%i)", (status) => {
  const error = new ApiError({ status, title: "Unknown", type: "about:blank" });
  for (const locale of ["en-US", "pt-BR"] as const) {
    const { t } = createI18n(locale);
    expect(interviewError(t, error)).toBe(t("interviews.recorded.errors.failed"));
  }
});

it("sends the user to the interview when a retried recording is refused", () => {
  const error = new ApiError({ status: 409, title: "Conflict", type: "urn:talvoro:problem:interview-state-conflict" });
  const { t } = createI18n("en-US");
  expect(interviewError(t, error, "recording")).toBe(t("interviews.recorded.errors.checkInterview"));
});

it.each([
  ["talk.mp4", "", "video/mp4"],
  ["TALK.WEBM", "", "video/webm"],
  ["talk.mov", "", ""],
  ["talk.mp4", "video/webm", "video/webm"],
])("sends the recording %s with type “%s” as “%s”", async (name, type, sent) => {
  const fetch = vi.fn(async (request: Request) => {
    expect(request.headers.get("content-type") ?? "").toBe(sent);
    return Response.json({});
  });
  vi.stubGlobal("window", { location: { origin: "http://localhost" } });
  vi.stubGlobal("fetch", fetch);
  await attachRecording("unit", "interview", new File(["media"], name, { type }));
  expect(fetch).toHaveBeenCalledOnce();
});

it("hides the transcript only for a search refusal that can mean lost access", () => {
  const refusal = (status: number) => new ApiError({ status, title: "Refused", type: "about:blank" });
  for (const status of [401, 403, 404, 410]) expect(deniesTranscript(refusal(status))).toBe(true);
  for (const status of [0, 422, 429, 500, 503]) expect(deniesTranscript(refusal(status))).toBe(false);
  expect(deniesTranscript(null)).toBe(false);
});
