/**
 * The local test identity provider of the single sign-on scenarios (multi-tenant workspaces spec
 * §11 S11b AC 2): the MIT-licensed `oidc-provider` package, started in the global setup's process on
 * a loopback port and stopped after the run. It needs no network, no external account, and no paid
 * service.
 *
 * It has one fixed client (`SSO_CLIENT`) and no account list: whatever email the person types on
 * its login page is the account, with a verified email, so a scenario chooses the emails (an
 * existing user of the organization, an address with no account, an address outside the allowed
 * domains). Its login page is a plain form with a sign-in and a cancel button; cancelling answers
 * the client with `access_denied`, as a real provider does.
 */

import Provider from "oidc-provider";

import type { IncomingMessage, ServerResponse } from "node:http";
import { createServer, type Server } from "node:http";

/** The client the scenarios register at the application, and its secret (only in the E2E run). */
export const SSO_CLIENT = { id: "talvoro-e2e-client", secret: "e2e-sso-client-secret-0001" } as const;

const INTERACTION = /^\/interaction\/([\w-]+)$/;

function loginPage(uid: string, email: string): string {
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Test identity provider</title></head>
<body>
<main>
<h1>Test identity provider</h1>
<form method="post" action="/interaction/${uid}" data-testid="idp-form">
<label>Email <input name="email" type="email" value="${email}" data-testid="idp-email" autocomplete="off"></label>
<button type="submit" name="action" value="login" data-testid="idp-sign-in">Sign in</button>
<button type="submit" name="action" value="cancel" data-testid="idp-cancel" formnovalidate>Cancel</button>
</form>
</main>
</body></html>`;
}

function escapeAttribute(value: string): string {
  return value.replace(/[&<>"']/g, (character) => `&#${character.charCodeAt(0)};`);
}

async function readForm(request: IncomingMessage): Promise<URLSearchParams> {
  const chunks: Buffer[] = [];
  for await (const chunk of request) {
    chunks.push(chunk as Buffer);
  }
  return new URLSearchParams(Buffer.concat(chunks).toString("utf8"));
}

function redirect(response: ServerResponse, location: string): void {
  response.writeHead(303, { Location: location });
  response.end();
}

export type IdentityProvider = { origin: string; stop: () => Promise<void> };

/** Starts the identity provider at `origin` (a loopback `http` origin), registering `redirectUri`. */
export async function startIdentityProvider({
  origin,
  redirectUri,
}: {
  origin: string;
  redirectUri: string;
}): Promise<IdentityProvider> {
  const provider = new Provider(origin, {
    clients: [
      {
        client_id: SSO_CLIENT.id,
        client_secret: SSO_CLIENT.secret,
        redirect_uris: [redirectUri],
        grant_types: ["authorization_code"],
        response_types: ["code"],
        token_endpoint_auth_method: "client_secret_basic",
      },
    ],
    cookies: { keys: ["e2e-identity-provider-cookie-key"] },
    claims: { openid: ["sub"], email: ["email", "email_verified"], profile: ["name"] },
    findAccount: async (_context, id) => ({
      accountId: id,
      claims: async () => ({ sub: id, email: id, email_verified: true, name: id }),
    }),
    features: { devInteractions: { enabled: false } },
    interactions: { url: (_context, interaction) => `/interaction/${interaction.uid}` },
    pkce: { required: () => true },
    // One test client the identity provider itself trusts: no consent screen.
    loadExistingGrant: async (context) => {
      const accountId = context.oidc.session?.accountId;
      const clientId = context.oidc.client?.clientId;
      if (!accountId || !clientId) {
        return undefined;
      }
      const grantId = context.oidc.session?.grantIdFor(clientId);
      if (grantId) {
        return context.oidc.provider.Grant.find(grantId);
      }
      const grant = new context.oidc.provider.Grant({ clientId, accountId });
      grant.addOIDCScope("openid email profile");
      await grant.save();
      return grant;
    },
  });

  const handle = provider.callback();
  const server: Server = createServer((request, response) => {
    void (async () => {
      const path = new URL(request.url ?? "/", origin).pathname;
      const interaction = INTERACTION.exec(path);
      if (path === "/favicon.ico") {
        response.writeHead(204).end();
        return;
      }
      if (!interaction?.[1]) {
        handle(request, response);
        return;
      }
      if (request.method === "POST") {
        const form = await readForm(request);
        const result =
          form.get("action") === "cancel"
            ? { error: "access_denied", error_description: "The person cancelled the sign-in." }
            : { login: { accountId: (form.get("email") ?? "").trim().toLowerCase() } };
        redirect(
          response,
          await provider.interactionResult(request, response, result, { mergeWithLastSubmission: false }),
        );
        return;
      }
      const details = await provider.interactionDetails(request, response);
      const hint = typeof details.params.login_hint === "string" ? details.params.login_hint : "";
      response.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      response.end(loginPage(details.uid, escapeAttribute(hint)));
    })().catch((error: unknown) => {
      response.writeHead(500, { "Content-Type": "text/plain" });
      response.end(error instanceof Error ? error.message : "error");
    });
  });

  const { port, hostname } = new URL(origin);
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(Number(port), hostname, resolve);
  });

  return {
    origin,
    stop: () =>
      new Promise<void>((resolve) => {
        server.closeAllConnections();
        server.close(() => resolve());
      }),
  };
}
