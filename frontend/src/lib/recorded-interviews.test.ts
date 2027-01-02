import { QueryClient, QueryObserver } from "@tanstack/react-query";

import { afterEach, expect, it, vi } from "vitest";

import { ApiError } from "./api-client";
import { createI18n } from "./i18n";
import {
  createInterview,
  currentRead,
  interviewError,
  interviewQuery,
  isPanelInterviewer,
  isResubmitUnsafe,
  transcriptQuery,
} from "./recorded-interviews";

afterEach(() => vi.unstubAllGlobals());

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
});

it.each(["detail", "transcript"])("withholds cached %s while rechecking access and after denial", async (kind) => {
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: 30_000, retry: false } } });
  const status = kind === "detail" ? 403 : 410;
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ private: "previous read" }))
    .mockResolvedValueOnce(Response.json({ status, title: "Denied" }, { status }));
  vi.stubGlobal("fetch", fetch);
  if (kind === "detail") await client.fetchQuery(interviewQuery("unit", "id"));
  else await client.fetchQuery(transcriptQuery("unit", "id"));
  const observer =
    kind === "detail"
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

it("sends the user to the interview when a retried recording is refused", () => {
  const error = new ApiError({ status: 409, title: "Conflict", type: "urn:talvoro:problem:interview-state-conflict" });
  const { t } = createI18n("en-US");
  expect(interviewError(t, error, "recording")).toBe(t("interviews.recorded.errors.checkInterview"));
});
