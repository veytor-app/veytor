import { QueryClient, QueryObserver } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import { type ApiClient, ApiError, createApiClient } from "../api-client";
import { VALIDATION_FAILED_TYPE } from "../business-units";
import {
  type Job,
  JobSaveError,
  jobFieldErrors,
  jobFieldPath,
  jobQueryOptions,
  jobsQueryOptions,
  saveJob,
} from "./api";

function validationFailed(errors: { pointer: string; code?: string }[]): ApiError {
  return new ApiError({
    type: VALIDATION_FAILED_TYPE,
    title: "Validation failed",
    status: 422,
    errors: errors.map((error) => ({ ...error, message: "Invalid." })),
  });
}

describe("jobFieldPath", () => {
  it("maps top-level members to the field of the same name", () => {
    for (const member of ["title", "contract_type", "location_subdivision_code", "currency", "description"]) {
      expect(jobFieldPath(`/${member}`)).toBe(member);
    }
  });

  it("maps the salary bounds to the editor's major-unit fields", () => {
    expect(jobFieldPath("/salary_min_cents")).toBe("salary_min");
    expect(jobFieldPath("/salary_max_cents")).toBe("salary_max");
    expect(jobFieldPath("/salary")).toBe("salary_min");
  });

  it("maps list items, and a list's own pointer to its root", () => {
    expect(jobFieldPath("/requirements_json/criteria")).toBe("criteria.root");
    expect(jobFieldPath("/requirements_json/criteria/2/weight")).toBe("criteria.2.weight");
    expect(jobFieldPath("/requirements_json/criteria/0/name")).toBe("criteria.0.name");
    expect(jobFieldPath("/knockout_questions/1/question")).toBe("knockout_questions.1.question");
    expect(jobFieldPath("/scorecard_template/attributes/3/criterion_id")).toBe("attributes.3.criterion_key");
    expect(jobFieldPath("/openings/0/target_start_date")).toBe("openings.0.target_start_date");
    expect(jobFieldPath("/openings")).toBe("openings.root");
  });

  it("leaves pointers no field shows", () => {
    for (const pointer of ["", "/autopilot_mode", "/requirements_json/criteria/0/id", "/unknown", "/title/0"]) {
      expect(jobFieldPath(pointer)).toBeNull();
    }
  });
});

describe("jobFieldErrors", () => {
  it("keeps each error's code at its field", () => {
    const error = validationFailed([
      { pointer: "/salary_max_cents", code: "salary.out_of_range" },
      { pointer: "/requirements_json/criteria", code: "requirements.weights_sum" },
      { pointer: "/autopilot_mode", code: "autopilot_mode.unavailable" },
      { pointer: "/title" },
    ]);
    expect(jobFieldErrors(error)).toEqual([
      { path: "salary_max", code: "salary.out_of_range" },
      { path: "criteria.root", code: "requirements.weights_sum" },
      { path: "title", code: undefined },
    ]);
  });

  it("reads the openings' answer, whose body is the list itself", () => {
    const error = validationFailed([
      { pointer: "", code: "openings.count" },
      { pointer: "/1/target_start_date", code: "opening.target_start_date_invalid" },
    ]);
    expect(jobFieldErrors(error, "openings")).toEqual([
      { path: "openings.root", code: "openings.count" },
      { path: "openings.1.target_start_date", code: "opening.target_start_date_invalid" },
    ]);
  });

  it("returns nothing for other problems", () => {
    const conflict = new ApiError({ type: "urn:talvoro:problem:job-state-conflict", title: "Conflict", status: 409 });
    expect(jobFieldErrors(conflict)).toEqual([]);
  });
});

describe("jobsQueryOptions", () => {
  const UNIT = "11111111-1111-4111-8111-111111111111";
  const fakeJob = (id: string) => ({ id }) as Job;

  it("follows next_cursor until the last page, so no job is cut from the list", async () => {
    const pages: Record<string, { items: Job[]; next_cursor: string | null }> = {
      "": { items: [fakeJob("j3"), fakeJob("j2")], next_cursor: "c1" },
      c1: { items: [fakeJob("j1")], next_cursor: null },
    };
    const queries: string[] = [];
    const client = createApiClient({
      origin: "https://app.example.com",
      fetch: async (request) => {
        const url = new URL(request.url);
        queries.push(url.search);
        const page = pages[url.searchParams.get("cursor") ?? ""];
        return new Response(JSON.stringify(page), { status: 200, headers: { "Content-Type": "application/json" } });
      },
    });

    const jobs = await new QueryClient().fetchQuery(jobsQueryOptions(UNIT, "draft", client));

    expect(jobs.items.map(({ id }) => id)).toEqual(["j3", "j2", "j1"]);
    expect(queries).toEqual(["?status=draft&limit=100", "?status=draft&limit=100&cursor=c1"]);
  });
});

/** The job as an open editor holds it, with a second read of it that is never answered. */
async function openJobWithHangingReread(queryClient: QueryClient) {
  const GET = vi
    .fn()
    .mockResolvedValueOnce({ id: "j1", title: "Before" })
    .mockReturnValue(new Promise(() => undefined));
  const options = jobQueryOptions("u1", "j1", { GET } as unknown as ApiClient);
  const observer = new QueryObserver(queryClient, options);
  const unsubscribe = observer.subscribe(() => undefined);
  await vi.waitFor(() => expect(observer.getCurrentResult().isSuccess).toBe(true));
  return { GET, options, unsubscribe };
}

const lost = new ApiError({ type: "about:blank", title: "No answer", status: 0 });

describe("saveJob", () => {
  it.each([
    ["a lost content answer", "content", "PATCH", { title: "After" }, null],
    ["a failed openings save", "openings", "PUT", {}, [{ target_start_date: null }]],
  ] as const)(
    "reports %s at once, with the job marked to be read again",
    async (_, step, method, content, openings) => {
      const queryClient = new QueryClient();
      const { GET, options, unsubscribe } = await openJobWithHangingReread(queryClient);
      const client = { [method]: vi.fn().mockRejectedValue(lost) } as unknown as ApiClient;

      const save = saveJob(queryClient, "u1", "j1", content, openings ? [...openings] : null, client);

      await expect(save).rejects.toMatchObject(new JobSaveError(step, lost));
      expect(GET).toHaveBeenCalledTimes(2);
      expect(queryClient.getQueryState(options.queryKey)?.isInvalidated).toBe(true);
      unsubscribe();
    },
  );

  it("keeps a later save's answer over a re-read that is still running", async () => {
    const queryClient = new QueryClient();
    let answer: (job: unknown) => void = () => undefined;
    const GET = vi
      .fn()
      .mockResolvedValueOnce({ id: "j1", title: "Before" })
      .mockReturnValue(new Promise((resolve) => (answer = resolve)));
    const options = jobQueryOptions("u1", "j1", { GET } as unknown as ApiClient);
    const observer = new QueryObserver(queryClient, options);
    const unsubscribe = observer.subscribe(() => undefined);
    await vi.waitFor(() => expect(observer.getCurrentResult().isSuccess).toBe(true));
    const client = {
      PATCH: vi.fn().mockRejectedValueOnce(lost).mockResolvedValue({ id: "j1", title: "Second" }),
    } as unknown as ApiClient;

    await expect(saveJob(queryClient, "u1", "j1", { title: "First" }, null, client)).rejects.toThrow();
    await saveJob(queryClient, "u1", "j1", { title: "Second" }, null, client);
    answer({ id: "j1", title: "First" });
    await vi.waitFor(() => expect(queryClient.isFetching()).toBe(0));

    expect(queryClient.getQueryData(options.queryKey)).toMatchObject({ title: "Second" });
    unsubscribe();
  });
});
