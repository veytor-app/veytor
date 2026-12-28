/**
 * One origin (ADR 0003 §3; multi-tenant workspaces spec §4): the app and the API are served from
 * the same origin, so the browser needs no CORS and the session cookie stays `SameSite=Lax`. A
 * reverse proxy does this in production; in development the Vite server and, in E2E, the static
 * server (`e2e/static-server.ts`) forward these paths to the API:
 *
 * - `/v1` and everything under it. No frontend route lives there.
 * - `/healthz`, `/readyz`, `/openapi.json`, and `/mcp` (the MCP endpoint), exactly.
 * - The discovery files `/robots.txt`, `/sitemap.xml`, `/llms.txt`, and `/llms-full.txt`, exactly.
 *
 * Requests and answers pass through unchanged apart from `Host`: `Origin` reaches the API as the
 * browser sent it, so the API's `Origin` check sees the app's real origin, and `Cookie` and
 * `Set-Cookie` are never rewritten.
 */
import type { ProxyOptions } from "vite";

/** The exact paths outside `/v1` that belong to the API. */
export const API_EXACT_PATHS = [
  "/healthz",
  "/readyz",
  "/openapi.json",
  "/mcp",
  "/robots.txt",
  "/sitemap.xml",
  "/llms.txt",
  "/llms-full.txt",
] as const;

/** Whether a request path (without its query string) belongs to the API. */
export function isApiPath(pathname: string): boolean {
  return pathname === "/v1" || pathname.startsWith("/v1/") || (API_EXACT_PATHS as readonly string[]).includes(pathname);
}

/**
 * Where the Vite server forwards API paths: `API_BASE_URL` if set, else the API on `API_PORT`
 * (default `8080`) on the loopback address.
 */
export function apiProxyTarget(env: Record<string, string | undefined> = process.env): string {
  const configured = env.API_BASE_URL?.trim();
  return configured ? configured : `http://127.0.0.1:${env.API_PORT ?? "8080"}`;
}

/**
 * Vite `server.proxy` and `preview.proxy` entries for the API paths. Vite tests a key that starts
 * with `^` as a regular expression against the request URL, query string included.
 */
export function viteApiProxy(target: string): Record<string, ProxyOptions> {
  // `changeOrigin: false` keeps every request header as sent; no cookie domain or path rewrite.
  const options: ProxyOptions = { target, changeOrigin: false, xfwd: false, ws: false };
  return {
    "^/v1(?:[/?#]|$)": options,
    "^/(?:healthz|readyz|openapi\\.json|mcp|robots\\.txt|sitemap\\.xml|llms(?:-full)?\\.txt)(?:[?#]|$)": options,
  };
}
