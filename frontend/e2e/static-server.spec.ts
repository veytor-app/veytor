/**
 * Proves the E2E static server's rules (see `static-server.ts`): navigation paths get the SPA
 * shell, missing files get 404 with no shell body, and hostile paths never get the shell.
 */
import { expect, test } from "@playwright/test";

import { accountFor } from "./support/accounts";

const SHELL_MARKER = /<!doctype html|<html/i;

test.describe("E2E static server", () => {
  test("a deep link to a client route gets the SPA shell with 200", async ({ request, page }) => {
    const home = await request.get("/");
    expect(home.status()).toBe(200);
    const shell = await home.text();
    expect(shell).toMatch(SHELL_MARKER);

    for (const path of ["/settings/team", "/jobs", "/no-such-page/at-all"]) {
      const response = await request.get(path);
      expect(response.status(), path).toBe(200);
      expect(response.headers()["content-type"], path).toContain("text/html");
      expect(await response.text(), path).toBe(shell);
    }

    // The browser renders the deep link as the client route, not as an error page: signed out, the
    // route's guard opens sign-in with the deep link as `redirect`.
    const navigation = await page.goto("/settings/team");
    expect(navigation?.status()).toBe(200);
    await expect(page.getByTestId("page-auth-sign-in")).toBeVisible();
    expect(new URL(page.url()).searchParams.get("redirect")).toBe("/settings/team");
  });

  test("a missing path that looks like a file gets 404 without the shell", async ({ request }) => {
    for (const path of ["/assets/missing.js", "/assets/missing.css", "/favicon-missing.png", "/missing.html"]) {
      const response = await request.get(path, { headers: { Accept: "text/html,*/*" } });
      expect(response.status(), path).toBe(404);
      expect(await response.text(), path).not.toMatch(SHELL_MARKER);
    }
  });

  test("an existing asset is served as a file", async ({ request }) => {
    const shell = await (await request.get("/")).text();
    const script = shell.match(/href="(\/assets\/[^"]+\.js)"/)?.[1];
    expect(script, "the shell references a built script").toBeDefined();
    const response = await request.get(script ?? "");
    expect(response.status()).toBe(200);
    expect(response.headers()["content-type"]).toContain("text/javascript");
  });

  test("a path that escapes the build directory gets 404", async ({ request }) => {
    for (const path of ["/..%2F..%2Fpackage.json", "/assets/..%2F..%2F..%2Fpackage.json", "/..%2F..%2Fe2e"]) {
      const response = await request.get(path);
      expect(response.status(), path).toBe(404);
      expect(await response.text(), path).not.toMatch(SHELL_MARKER);
    }
  });

  test("a malformed percent-encoding gets 400 and the server keeps serving", async ({ request }) => {
    for (const path of ["/%E0%A4%A", "/assets/%ZZ.js", "/%"]) {
      const response = await request.get(path);
      expect(response.status(), path).toBe(400);
    }
    expect((await request.get("/")).status()).toBe(200);
  });

  test("the API's paths are forwarded to the API: /v1 and below, /healthz, /readyz, /openapi.json", async ({
    request,
  }) => {
    const liveness = await request.get("/healthz");
    expect(liveness.status()).toBe(200);
    expect(liveness.headers()["content-type"]).toContain("application/json");
    expect(await liveness.json()).toEqual({ status: "ok" });
    expect((await request.get("/readyz")).status()).toBe(200);
    const document = await request.get("/openapi.json");
    expect(document.status()).toBe(200);
    expect(await document.json()).toMatchObject({ paths: expect.objectContaining({ "/v1/me": expect.anything() }) });

    // All of `/v1`, also a path the API does not serve: the API answers it, not the SPA shell.
    const signedOut = await request.get("/v1/me");
    expect(signedOut.status()).toBe(401);
    expect(signedOut.headers()["content-type"]).toContain("application/problem+json");
    const unknown = await request.get("/v1/no-such-route");
    expect(unknown.status()).toBe(404);
    expect(await unknown.text()).not.toMatch(SHELL_MARKER);

    // A near miss is still a client route and gets the SPA shell.
    for (const path of ["/healthz/extra", "/readyzz", "/v1x"]) {
      const response = await request.get(path);
      expect(response.status(), path).toBe(200);
      expect(await response.text(), path).toMatch(SHELL_MARKER);
    }
  });

  test("one origin: Origin, Cookie, and Set-Cookie pass through unchanged and the API sends no CORS", async ({
    request,
    baseURL,
  }, testInfo) => {
    const appOrigin = new URL(baseURL ?? "").origin;
    const account = accountFor(testInfo.project.name);
    const credentials = {
      organization_slug: account.organizationSlug,
      email: account.email,
      password: account.password,
    };
    const corsHeaders = (headers: Record<string, string>) =>
      Object.keys(headers).filter((name) => name.startsWith("access-control-"));

    // `Origin` reaches the API as sent: another origin, or none, is rejected by its `Origin` check
    // and gets no cookie (ADR 0003 §3). The API is never relaxed for E2E.
    for (const headers of [{ Origin: "https://evil.example" }, {}] as Record<string, string>[]) {
      const rejected = await request.post("/v1/auth/sessions", { headers, data: credentials });
      expect(rejected.status(), JSON.stringify(headers)).toBe(403);
      expect(await rejected.json()).toMatchObject({ type: "urn:talvoro:problem:csrf-rejected" });
      expect(rejected.headers()["set-cookie"]).toBeUndefined();
      expect(corsHeaders(rejected.headers())).toEqual([]);
    }
    // A cross-origin preflight gets no CORS grant either.
    const preflight = await request.fetch("/v1/auth/sessions", {
      method: "OPTIONS",
      headers: { Origin: "https://evil.example", "Access-Control-Request-Method": "POST" },
    });
    expect(corsHeaders(preflight.headers())).toEqual([]);

    // The app's own origin signs in. `Set-Cookie` arrives exactly as the API wrote it.
    const signedIn = await request.post("/v1/auth/sessions", { headers: { Origin: appOrigin }, data: credentials });
    expect(signedIn.status()).toBe(200);
    expect(corsHeaders(signedIn.headers())).toEqual([]);
    const setCookie = signedIn.headersArray().filter(({ name }) => name.toLowerCase() === "set-cookie");
    // The session cookie, then the clear of its 1.0.0 name.
    expect(setCookie).toHaveLength(2);
    expect(setCookie[1]?.value).toMatch(/^__Host-talvoro_session=;.*Max-Age=0$/);
    const cookie = setCookie[0]?.value ?? "";
    expect(cookie).toMatch(/^__Host-veytor_session=[^;]+;/);
    for (const attribute of [/;\s*HttpOnly\b/i, /;\s*Secure\b/i, /;\s*SameSite=Lax\b/i, /;\s*Path=\/(;|$)/i]) {
      expect(cookie).toMatch(attribute);
    }
    expect(cookie).not.toMatch(/;\s*Domain=/i);

    // `Cookie` reaches the API: the session it names is signed in.
    const token = cookie.split(";")[0] ?? "";
    const me = await request.get("/v1/me", { headers: { Cookie: token } });
    expect(me.status()).toBe(200);
    expect(await me.json()).toMatchObject({ organization: { slug: account.organizationSlug } });
    expect(corsHeaders(me.headers())).toEqual([]);
    const ended = await request.delete("/v1/auth/sessions/current", { headers: { Origin: appOrigin, Cookie: token } });
    expect(ended.status()).toBe(204);
  });
});
