import { describe, expect, test } from "vitest";

import { attributionSearch, parseSearch, stringifySearch } from "../src/lib/attribution";

describe("the attribution of a job link", () => {
  test("stays exactly as written", () => {
    for (const written of ["2024", "true", "null", "1e5", "007", "12345678901234567890", '"quoted"']) {
      const search = `?${new URLSearchParams({ ref: written, utm_source: written })}`;
      const attribution = attributionSearch(parseSearch(search));
      expect(attribution).toEqual({ ref: written, utm_source: written });
      expect(stringifySearch(attribution)).toBe(search);
    }
  });

  test("leaves the other search values as the router reads them", () => {
    expect(parseSearch("?page=2&ref=2")).toEqual({ page: 2, ref: "2" });
    expect(stringifySearch({ page: 2, q: "2", ref: undefined })).toBe("?page=2&q=%222%22");
    expect(stringifySearch({})).toBe("");
  });
});
