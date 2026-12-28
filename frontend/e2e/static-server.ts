/**
 * A plain static file server for the built app (AC-B2, AC-B5). It serves `dist/client` the way a
 * CDN with an SPA fallback would, but strictly enough that a missing asset shows up as an error:
 *
 * - An existing file under `dist/client` is served with 200.
 * - A navigation request gets the SPA shell (`index.html`) with 200. A request is a navigation
 *   when the last segment of its path has no file extension, for example `/`, `/settings/team`, or
 *   an unknown route such as `/no-such-page`, which the client renders as the not-found page. The
 *   rule looks at the path only, never at the `Accept` header, so the result does not depend on
 *   which client sends the request.
 * - Any other missing path looks like a file (`/assets/missing.js`, `/favicon-missing.png`) and gets
 *   404 with no shell body, so the E2E page monitor sees it.
 * - A path that resolves outside `dist/client` (for example an encoded `..%2F`) gets 404.
 * - A path with malformed percent-encoding (for example `/%E0%A4%A`) gets 400.
 * - With `--api-origin`, an API path (`/v1` and below, `/healthz`, `/readyz`, `/openapi.json`, `/mcp`; see
 *   `scripts/api-proxy.ts`) is forwarded to the API there, as the reverse proxy in front of a
 *   deployment does when `VITE_API_BASE_URL` is unset. The app and the API then share one origin,
 *   so the browser needs no CORS. `Origin`, `Cookie`, and `Set-Cookie` pass through unchanged, so
 *   the API's `Origin` check runs against the app's real origin. Without `--api-origin`, those
 *   paths follow the rules above. `/careers/*` is forwarded too: the API renders those pages.
 *
 * Usage: node e2e/static-server.ts [--port <port>] [--host <host>] [--api-origin <url>]
 */

import { isBuiltAppApiPath } from "../scripts/api-proxy.ts";
import { createReadStream, existsSync, statSync } from "node:fs";
import { createServer, request as forward, type IncomingMessage, type ServerResponse } from "node:http";
import { extname, join, normalize, posix, sep } from "node:path";
import { parseArgs } from "node:util";

const { values } = parseArgs({
  options: {
    port: { type: "string", default: "4173" },
    host: { type: "string", default: "127.0.0.1" },
    "api-origin": { type: "string" },
  },
});

const root = join(import.meta.dirname, "..", "dist", "client");
const shell = join(root, "index.html");

if (!existsSync(shell)) {
  console.error(`Missing ${shell}. Run \`pnpm --dir frontend build\` first.`);
  process.exit(1);
}

const apiOrigin = values["api-origin"] ? new URL(values["api-origin"]) : undefined;

/** Forwards the request to the API unchanged and streams the API's answer back. */
function proxyToApi(api: URL, request: IncomingMessage, response: ServerResponse): void {
  const upstream = forward(
    {
      protocol: api.protocol,
      hostname: api.hostname,
      port: api.port,
      method: request.method,
      path: request.url,
      headers: { ...request.headers, host: api.host },
    },
    (answer) => {
      response.writeHead(answer.statusCode ?? 502, answer.headers);
      // A proxy forwards the answer's head at once: a quiet stream (SSE) has no body chunk
      // to carry it, and the browser would never open the stream.
      response.flushHeaders();
      answer.pipe(response);
    },
  );
  upstream.on("error", () => {
    // The API is down: answer like a gateway would, so the page monitor reports it.
    if (!response.headersSent) {
      response.writeHead(502, { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" });
    }
    response.end("Bad Gateway\n");
  });
  // Release the server-side subscription as soon as the browser leaves the board.
  response.once("close", () => upstream.destroy());
  request.pipe(upstream);
}

const CONTENT_TYPES: Record<string, string> = {
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".ico": "image/x-icon",
  ".js": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".txt": "text/plain; charset=utf-8",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
};

/** What the server answers for one request path. */
type Resolution = { kind: "file"; file: string } | { kind: "error"; status: 400 | 404 };

function resolvePath(urlPath: string): Resolution {
  let decoded: string;
  try {
    decoded = decodeURIComponent(urlPath);
  } catch {
    return { kind: "error", status: 400 };
  }
  const candidate = normalize(join(root, decoded));
  if (candidate !== root && !candidate.startsWith(root + sep)) {
    return { kind: "error", status: 404 };
  }
  if (existsSync(candidate) && statSync(candidate).isFile()) {
    return { kind: "file", file: candidate };
  }
  // The navigation rule reads the decoded URL path, so it does not depend on the host's separator.
  const isNavigation = posix.extname(decoded) === "";
  return isNavigation ? { kind: "file", file: shell } : { kind: "error", status: 404 };
}

function sendError(response: ServerResponse, status: 400 | 404): void {
  response.writeHead(status, { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" });
  response.end(status === 400 ? "Bad Request\n" : "Not Found\n");
}

const server = createServer((request, response) => {
  const { pathname } = new URL(request.url ?? "/", "http://localhost");
  if (apiOrigin && isBuiltAppApiPath(pathname)) {
    proxyToApi(apiOrigin, request, response);
    return;
  }
  const resolution = resolvePath(pathname);
  if (resolution.kind === "error") {
    sendError(response, resolution.status);
    return;
  }
  const { file } = resolution;
  response.writeHead(200, {
    "Content-Type": CONTENT_TYPES[extname(file)] ?? "application/octet-stream",
    "Cache-Control": file === shell ? "no-cache" : "public, max-age=31536000, immutable",
  });
  createReadStream(file).pipe(response);
});

server.listen(Number(values.port), values.host, () => {
  const api = apiOrigin ? `, forwarding the API's paths to ${apiOrigin.origin}` : "";
  console.log(`Serving ${root} at http://${values.host}:${values.port}${api}`);
});
