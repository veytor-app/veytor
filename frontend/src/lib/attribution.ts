/**
 * The attribution of a job link (career site spec §7.7), kept exactly as the link writes it.
 * The router reads search values as JSON, so `2024` would become a number and `1e5` another
 * text; these two keys are read and written as plain text instead.
 */
import { defaultParseSearch, defaultStringifySearch } from "@tanstack/react-router";

export type Attribution = { ref?: string; utm_source?: string };

const KEYS = ["ref", "utm_source"] as const;

/** The `validateSearch` of the routes an attributed link opens. */
export function attributionSearch(search: Record<string, unknown>): Attribution {
  const attribution: Attribution = {};
  for (const key of KEYS) {
    const value = search[key];
    if (typeof value === "string") attribution[key] = value;
  }
  return attribution;
}

export function parseSearch(searchStr: string) {
  const search: Record<string, unknown> = defaultParseSearch(searchStr);
  const written = new URLSearchParams(searchStr);
  for (const key of KEYS) {
    const [value, ...repeated] = written.getAll(key);
    if (value !== undefined && repeated.length === 0) search[key] = value;
  }
  return search;
}

export function stringifySearch(search: Record<string, unknown>): string {
  const parts = Object.entries(search).map(([key, value]) =>
    (KEYS as readonly string[]).includes(key) && typeof value === "string"
      ? new URLSearchParams([[key, value]]).toString()
      : defaultStringifySearch({ [key]: value }).slice(1),
  );
  const query = parts.filter(Boolean).join("&");
  return query ? `?${query}` : "";
}
