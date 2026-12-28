/**
 * One origin (multi-tenant workspaces spec §11 S2, AC 1): the Vite dev server forwards the API paths
 * to the API and passes `Origin`, `Cookie`, and `Set-Cookie` through unchanged. A stand-in API
 * records what reaches it; the Vite server runs with the proxy entries `vite.config.ts` uses.
 */

import { createServer as createViteServer, type ViteDevServer } from "vite";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { apiProxyTarget, isApiPath, viteApiProxy } from "../scripts/api-proxy";
import viteConfig from "../vite.config";
import { createServer as createHttpServer, type IncomingHttpHeaders, type Server } from "node:http";
import type { AddressInfo } from "node:net";

const SESSION_COOKIE = "__Host-veytor_session=abc123; HttpOnly; Secure; SameSite=Lax; Path=/";

type Received = { method: string; url: string; headers: IncomingHttpHeaders };

let api: Server;
let vite: ViteDevServer;
let viteOrigin: string;
const received: Received[] = [];

function listen(server: Server): Promise<string> {
  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => resolve(`http://127.0.0.1:${(server.address() as AddressInfo).port}`));
  });
}

beforeAll(async () => {
  api = createHttpServer((request, response) => {
    received.push({ method: request.method ?? "", url: request.url ?? "", headers: request.headers });
    response.writeHead(200, { "Content-Type": "application/json", "Set-Cookie": SESSION_COOKIE });
    response.end('{"from":"api"}');
  });
  const apiOrigin = await listen(api);
  vite = await createViteServer({
    configFile: false,
    root: import.meta.dirname,
    logLevel: "silent",
    // The app's own server settings, pointed at the stand-in API.
    server: {
      ...viteConfig.server,
      host: "127.0.0.1",
      port: 0,
      strictPort: false,
      proxy: viteApiProxy(apiOrigin),
      ws: false,
    },
  });
  await vite.listen();
  const address = vite.httpServer?.address() as AddressInfo | null | undefined;
  if (!address) {
    throw new Error("The Vite server is not listening.");
  }
  viteOrigin = `http://127.0.0.1:${address.port}`;
});

afterAll(async () => {
  await vite?.close();
  await new Promise((resolve) => api?.close(resolve));
});

describe("API path rule", () => {
  it("covers /v1 and the exact API paths", () => {
    for (const path of [
      "/v1",
      "/v1/",
      "/v1/me",
      "/v1/auth/sessions/current",
      "/healthz",
      "/readyz",
      "/openapi.json",
      "/mcp",
      "/robots.txt",
      "/sitemap.xml",
      "/llms.txt",
      "/llms-full.txt",
    ]) {
      expect(isApiPath(path), path).toBe(true);
    }
  });

  it("leaves every app route and near miss to the app", () => {
    for (const path of [
      "/",
      "/auth/sign-in",
      "/jobs",
      "/v1x",
      "/v10/me",
      "/healthz/extra",
      "/readyzz",
      "/openapi.jsonx",
      "/mcpx",
      "/robots.txtx",
      "/llms",
      "/docs/llms.txt",
      "/settings/mcp-and-webhooks",
    ]) {
      expect(isApiPath(path), path).toBe(false);
    }
  });

  it("targets API_BASE_URL, else the API port on the loopback address", () => {
    expect(apiProxyTarget({ API_BASE_URL: "http://127.0.0.1:8103" })).toBe("http://127.0.0.1:8103");
    expect(apiProxyTarget({ API_PORT: "8200" })).toBe("http://127.0.0.1:8200");
    expect(apiProxyTarget({})).toBe("http://127.0.0.1:8080");
  });
});

describe("Vite dev server proxy", () => {
  it("is the proxy of the dev server and the preview server in vite.config.ts, with CORS off", () => {
    expect(viteConfig.server?.proxy).toEqual(viteApiProxy(apiProxyTarget()));
    // The preview server serves a build, so it also forwards the careers pages.
    expect(viteConfig.preview?.proxy).toEqual(viteApiProxy(apiProxyTarget(), { careersPages: true }));
    expect(Object.keys(viteConfig.server?.proxy ?? {})).not.toContain("^/careers/");
    expect(Object.keys(viteConfig.preview?.proxy ?? {})).toContain("^/careers/");
    expect(viteConfig.server?.cors).toBe(false);
    expect(viteConfig.preview?.cors).toBe(false);
  });

  it("forwards a sign-in with Origin, Cookie, and Set-Cookie unchanged", async () => {
    received.length = 0;
    const response = await fetch(`${viteOrigin}/v1/auth/sessions`, {
      method: "POST",
      headers: { Origin: viteOrigin, Cookie: "__Host-veytor_session=old", "Content-Type": "application/json" },
      body: '{"organization_slug":"acme"}',
    });

    expect(response.status).toBe(200);
    expect(await response.json()).toEqual({ from: "api" });
    expect(response.headers.getSetCookie()).toEqual([SESSION_COOKIE]);
    expect(response.headers.get("access-control-allow-origin")).toBeNull();
    expect(received).toHaveLength(1);
    const [request] = received;
    expect(request?.method).toBe("POST");
    expect(request?.url).toBe("/v1/auth/sessions");
    expect(request?.headers.origin).toBe(viteOrigin);
    expect(request?.headers.cookie).toBe("__Host-veytor_session=old");
    expect(request?.headers["x-forwarded-for"]).toBeUndefined();
  });

  it("forwards the health, readiness, and document paths, query strings included", async () => {
    received.length = 0;
    for (const path of ["/healthz", "/readyz?probe=1", "/openapi.json", "/v1/me"]) {
      const response = await fetch(`${viteOrigin}${path}`);
      expect(response.status, path).toBe(200);
      expect(await response.json(), path).toEqual({ from: "api" });
    }
    expect(received.map(({ url }) => url)).toEqual(["/healthz", "/readyz?probe=1", "/openapi.json", "/v1/me"]);
  });

  it("does not forward app routes or near misses", async () => {
    received.length = 0;
    for (const path of ["/auth/sign-in", "/readyzz", "/healthz/extra", "/v1x"]) {
      await (await fetch(`${viteOrigin}${path}`)).arrayBuffer();
    }
    expect(received).toEqual([]);
  });

  it("sends no CORS headers, also for a foreign origin's preflight", async () => {
    for (const [path, init] of [
      ["/v1/me", { headers: { Origin: "https://evil.example" } }],
      ["/", { headers: { Origin: "https://evil.example" } }],
      [
        "/v1/auth/sessions",
        { method: "OPTIONS", headers: { Origin: "https://evil.example", "Access-Control-Request-Method": "POST" } },
      ],
    ] as const) {
      const response = await fetch(`${viteOrigin}${path}`, init);
      await response.arrayBuffer();
      const cors = [...response.headers.keys()].filter((name) => name.startsWith("access-control-"));
      expect(cors, path).toEqual([]);
    }
  });
});
