import { describe, expect, it } from "vitest";

import { searchRoles } from "./role-search";

const jobs = [
  {
    title: "Software Engineer",
    department: "Product",
    workplace_type: "remote" as const,
    location: { city: "S\u00e3o Paulo" },
  },
  { title: "Store Manager", department: null, workplace_type: "onsite" as const, location: { city: null } },
];

describe("searchRoles", () => {
  it("keeps every job without a search", () => {
    expect(searchRoles(jobs, "  ", "")).toEqual(jobs);
  });

  it("matches every word across title, department and city, ignoring case and accents", () => {
    expect(searchRoles(jobs, "SAO software", "")).toEqual([jobs[0]]);
    expect(searchRoles(jobs, "software denver", "")).toEqual([]);
  });

  it("combines the search with the workplace type", () => {
    expect(searchRoles(jobs, "", "onsite")).toEqual([jobs[1]]);
    expect(searchRoles(jobs, "software", "onsite")).toEqual([]);
  });
});
