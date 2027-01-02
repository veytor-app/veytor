import { InfiniteQueryObserver, QueryClient } from "@tanstack/react-query";

import { describe, expect, it, vi } from "vitest";

import {
  analyticsSearchSchema,
  dashboardFilters,
  drilldownKey,
  drilldownQuery,
  formatDecimal,
  periodProblem,
  periodRange,
} from "./analytics";
import { apiClient } from "./api-client";
import { refreshActive } from "./background-reads";

const UNIT = "0190f5a0-0000-7000-8000-000000000001";

describe("analytics filters", () => {
  it("counts an inclusive preset back from today, in UTC", () => {
    const now = Date.parse("2026-12-23T23:30:00Z");
    expect(periodRange({ period: 30 }, now)).toEqual({ from: "2026-11-24", to: "2026-12-23" });
    expect(periodRange({}, now)).toEqual({ from: "2026-09-25", to: "2026-12-23" });
  });

  it("takes a valid custom range and ignores an invalid one", () => {
    const now = Date.parse("2026-12-23T00:00:00Z");
    expect(periodRange({ from: "2026-01-01", to: "2026-01-31" }, now)).toEqual({
      from: "2026-01-01",
      to: "2026-01-31",
    });
    expect(periodRange({ period: 30, from: "2026-02-01", to: "2026-01-01" }, now).to).toBe("2026-12-23");
  });

  it("allows at most 366 days", () => {
    expect(periodProblem("2024-01-01", "2024-12-31")).toBeUndefined();
    expect(periodProblem("2024-01-01", "2025-01-01")).toBe("tooLong");
    expect(periodProblem("2024-01-02", "2024-01-01")).toBe("order");
    expect(periodProblem("", "2024-01-01")).toBe("incomplete");
  });

  it("refuses the dates the API refuses", () => {
    const now = Date.parse("2026-12-23T12:00:00Z");
    expect(periodProblem("1999-12-31", "2000-01-02", now)).toBe("outOfRange");
    expect(periodProblem("2000-01-01", "2000-01-02", now)).toBeUndefined();
    expect(periodProblem("2026-12-01", "2026-12-24", now)).toBeUndefined();
    expect(periodProblem("2026-12-01", "2026-12-25", now)).toBe("outOfRange");
    expect(periodRange({ from: "2026-12-01", to: "2027-01-31" }, now).to).toBe("2026-12-23");
  });

  it("drops URL values it cannot read", () => {
    expect(analyticsSearchSchema.parse({ tab: "spam", period: 7, from: "soon", unit: ["x"], job: 3 })).toEqual({});
  });

  it("sends the feedback hours to Interviews & SLA only, and drops a value outside 1 to 336", () => {
    expect(dashboardFilters("interviews", { feedback_sla_hours: 24 })).toEqual({ feedback_sla_hours: 24 });
    expect(dashboardFilters("offers", { feedback_sla_hours: 24 })).toEqual({});
    for (const value of [0, 337, 1.5, "soon"]) {
      expect(analyticsSearchSchema.parse({ feedback_sla_hours: value }).feedback_sla_hours).toBeUndefined();
    }
    expect(analyticsSearchSchema.parse({ feedback_sla_hours: 336 }).feedback_sla_hours).toBe(336);
  });

  it("sends each dashboard only the filters it takes", () => {
    const search = { unit: [UNIT], job: UNIT };
    expect(dashboardFilters("jobs_funnel", search)).toEqual({ business_unit_id: [UNIT], job_id: UNIT });
    expect(dashboardFilters("executive", search)).toEqual({ business_unit_id: [UNIT] });
    expect(dashboardFilters("talent_privacy", search)).toEqual({});
  });
});

describe("formatDecimal", () => {
  it("keeps both decimals of a string a float would change", () => {
    expect(formatDecimal("en-US", "90071992547409.93", "count")).toBe("90,071,992,547,409.93");
    expect(formatDecimal("en-US", "66.67", "percent")).toBe("66.67%");
    expect(formatDecimal("pt-BR", "1234.50", "count")).toBe("1.234,50");
  });
});

describe("drill-down reads", () => {
  it("marks only the repeated reads, and drops the rows once nobody shows them", async () => {
    const marks: unknown[] = [];
    const get = vi.spyOn(apiClient, "GET").mockImplementation(async (_path, options) => {
      marks.push((options as { headers?: unknown }).headers);
      return { items: [], total: 0, next_cursor: "next" } as never;
    });
    const client = new QueryClient();
    const observer = new InfiniteQueryObserver(
      client,
      drilldownQuery(
        "user",
        { dashboard: "executive", widget: "funnel", bar: "interview", measure: "reached" },
        { from: "2026-01-01", to: "2026-01-31" },
        {},
      ),
    );
    const stop = observer.subscribe(() => {});
    await vi.waitFor(() => expect(observer.getCurrentResult().isSuccess).toBe(true));
    await observer.fetchNextPage();
    await refreshActive(client, drilldownKey);
    const marked = { "X-Veytor-Background": "1" };
    expect(marks).toEqual([undefined, undefined, marked, marked]);
    stop();
    await vi.waitFor(() => expect(client.getQueryCache().findAll({ queryKey: drilldownKey })).toEqual([]));
    get.mockRestore();
    client.clear();
  });
});
