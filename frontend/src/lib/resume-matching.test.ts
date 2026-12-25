import { MutationObserver, onlineManager, QueryClient, QueryObserver } from "@tanstack/react-query";

import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiError, apiClient } from "./api-client";
import { candidateDocumentsQueryOptions, documentDownloadMutation } from "./fast-apply";
import { createQueryClient } from "./query-client";
import {
  keepsContent,
  parseAgainMutation,
  pollPending,
  RESUME_MAX_BYTES,
  resumeImageQuery,
  resumeParseQuery,
  resumeParsesQuery,
  reviewDocumentMutation,
  selectResumeDocumentMutation,
  uploadErrorKey,
  uploadResume,
  uploadResumeMutation,
} from "./resume-matching";

const failure = (status: number, type = "about:blank") => new ApiError({ type, title: "Failed", status });

describe("uploadErrorKey", () => {
  it("names the unsupported file, the size limit, and the anonymized candidate", () => {
    expect(uploadErrorKey(failure(422, "urn:talvoro:problem:unsupported-file"))).toBe(
      "candidates.resume.upload.unsupported",
    );
    expect(uploadErrorKey(failure(413))).toBe("candidates.resume.upload.tooLarge");
    expect(uploadErrorKey(failure(410))).toBe("candidates.resume.upload.anonymized");
    expect(uploadErrorKey(failure(422, "urn:talvoro:problem:validation-failed"))).toBe(
      "candidates.resume.upload.failed",
    );
  });
});

it("does not call an upload with no usable answer a failure", () => {
  for (const error of [failure(0, "urn:talvoro:problem:network"), failure(502), failure(504)]) {
    expect(uploadErrorKey(error)).toBe("candidates.resume.upload.unknownOutcome");
  }
});

describe("uploadResume", () => {
  it("refuses a file over the size limit before it is sent", async () => {
    const file = new File([new Uint8Array(RESUME_MAX_BYTES + 1)], "resume.pdf");
    const error = await uploadResume("unit", "candidate", file).catch((thrown: unknown) => thrown);
    expect(uploadErrorKey(error)).toBe("candidates.resume.upload.tooLarge");
  });
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  onlineManager.setOnline(true);
});

describe("pollPending", () => {
  it.each([
    ["the list", resumeParsesQuery("unit", "candidate")],
    ["one parse", resumeParseQuery("unit", "candidate", "parse")],
  ])("marks each poll of %s as a background read, so it keeps no session alive", async (_name, options) => {
    vi.useFakeTimers();
    const get = vi.spyOn(apiClient, "GET").mockResolvedValue({ status: "pending" } as never);
    const client = new QueryClient();
    const stopReading = new QueryObserver(client, options as never).subscribe(() => {});
    await vi.advanceTimersByTimeAsync(0);
    const stopPolling = pollPending(client, options.queryKey);
    await vi.advanceTimersByTimeAsync(6000);
    const headers = get.mock.calls.map((call) => (call[1] as { headers?: unknown }).headers);
    const marked = { "X-Talvoro-Background": "1" };
    // The first read is the person opening the page.
    expect(headers).toEqual([undefined, marked, marked]);
    stopPolling();
    await vi.advanceTimersByTimeAsync(6000);
    expect(get).toHaveBeenCalledTimes(3);
    stopReading();
    client.clear();
  });
});

describe("the documents read", () => {
  it("is marked as a background read when the network comes back", async () => {
    const get = vi.spyOn(apiClient, "GET").mockResolvedValue({ items: [] } as never);
    const client = new QueryClient();
    client.mount();
    const stopReading = new QueryObserver(
      client,
      candidateDocumentsQueryOptions("unit", "candidate") as never,
    ).subscribe(() => {});
    await vi.waitFor(() => expect(client.isFetching()).toBe(0));
    onlineManager.setOnline(false);
    onlineManager.setOnline(true);
    await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
    const headers = get.mock.calls.map((call) => (call[1] as { headers?: unknown }).headers);
    expect(headers).toEqual([undefined, { "X-Talvoro-Background": "1" }]);
    stopReading();
    client.unmount();
    client.clear();
  });
});

describe("keepsContent", () => {
  it("keeps what was read through an error that may pass", () => {
    expect(keepsContent({ data: {}, error: failure(503) })).toBe(true);
  });

  it.each([401, 403, 404, 410])("removes it on a %i", (status) => {
    expect(keepsContent({ data: {}, error: failure(status) })).toBe(false);
  });

  it("has nothing to keep without data", () => {
    expect(keepsContent({ data: undefined, error: failure(503) })).toBe(false);
  });
});

describe("a photo resume's image", () => {
  it("is not asked for again when the network comes back", async () => {
    const post = vi.spyOn(apiClient, "POST").mockResolvedValue({ url: "signed" } as never);
    const client = createQueryClient();
    client.mount();
    const stopReading = new QueryObserver(client, resumeImageQuery("unit", "candidate", "document") as never).subscribe(
      () => {},
    );
    await vi.waitFor(() => expect(client.isFetching()).toBe(0));
    onlineManager.setOnline(false);
    onlineManager.setOnline(true);
    await vi.waitFor(() => expect(client.isFetching()).toBe(0));
    expect(post).toHaveBeenCalledTimes(1);
    stopReading();
    client.unmount();
    client.clear();
  });

  it("is not sent again by itself after it failed", async () => {
    vi.useFakeTimers();
    const post = vi.spyOn(apiClient, "POST").mockRejectedValue(new TypeError("offline"));
    const client = createQueryClient();
    const stopReading = new QueryObserver(client, resumeImageQuery("unit", "candidate", "document") as never).subscribe(
      () => {},
    );
    await vi.advanceTimersByTimeAsync(60_000);
    expect(post).toHaveBeenCalledTimes(1);
    stopReading();
    client.clear();
  });
});

describe("resume writes made offline", () => {
  const file = new File(["resume"], "resume.pdf");

  it.each([
    ["an upload", uploadResumeMutation("unit", "candidate"), file, 0],
    ["Parse again", parseAgainMutation("unit", "candidate"), "document", 1],
    ["Download", documentDownloadMutation("unit", "candidate", "document"), undefined, 1],
    ["a review decision", reviewDocumentMutation("unit", "candidate", "document"), "accept", 0],
    ["a resume choice", selectResumeDocumentMutation("unit", "application"), "document", 0],
  ])("fails %s at once instead of sending it on reconnect", async (_name, options, input, attempts) => {
    const post = vi.spyOn(apiClient, "POST").mockRejectedValue(new TypeError("offline"));
    const put = vi.spyOn(apiClient, "PUT").mockRejectedValue(new TypeError("offline"));
    const client = new QueryClient();
    client.mount();
    onlineManager.setOnline(false);
    const mutation = new MutationObserver(client, options as never);
    const sent = mutation.mutate(input as never).catch(() => "failed");
    await vi.waitFor(() => expect(mutation.getCurrentResult().status).toBe("error"));
    expect(mutation.getCurrentResult().isPaused).toBe(false);
    expect(await sent).toBe("failed");
    onlineManager.setOnline(true);
    await client.resumePausedMutations();
    expect(post.mock.calls.length + put.mock.calls.length).toBe(attempts);
    client.unmount();
    client.clear();
  });
});
