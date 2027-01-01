/**
 * Tokens of emailed links (multi-tenant workspaces spec §4 "Links with tokens"). An invitation or
 * password reset link carries its token in the URL fragment, `/auth/reset-password#token=…`, so the
 * token never reaches the static host or its access log. The page:
 *
 * - reads the token from the fragment once, when it opens, and keeps it in component state only;
 * - removes the fragment from the address bar and from the current history entry at once, so the
 *   token is not left in history, in the router's location, or in a `redirect` built from it;
 * - sends it to the API in a request body (`POST /v1/invitations/lookup`, `/accept`,
 *   `/auth/password-reset/confirm`, `/v1/portal/sessions`,
 *   `/v1/portal/application-confirmations`), never in a query string or a log line. Four pages
 *   send it in a header: `/offer/open` (offers spec §7.6) in `Authorization: Offer <token>`,
 *   `/screening/open` (screening spec §7.13) in `Authorization: Screening <token>`, and
 *   `/schedule/open` (interview scheduling spec §7.5) in `Authorization: Scheduling <token>`, and
 *   `/interview-room/open` (interviews spec §7.6) in `Authorization: Interview <token>`.
 */
import { useEffect, useState } from "react";

import { useNavigate } from "@tanstack/react-router";

/** The `token` of a URL fragment such as `#token=abc`, or `null` when there is none. */
export function readLinkToken(hash: string): string | null {
  const token = new URLSearchParams(hash.replace(/^#/, "")).get("token")?.trim();
  return token ? token : null;
}

/** Whether the fragment names a `token` and gives it no value, as a link cut short does. */
export function isEmptyLinkToken(hash: string): boolean {
  const token = new URLSearchParams(hash.replace(/^#/, "")).get("token");
  return token !== null && token.trim() === "";
}

/** Recovery messages use a bare, URL-safe handle instead of an email token parameter. */
export function readRecoveryHandle(hash: string): string | null {
  return /^#[A-Za-z0-9_-]+$/.test(hash) ? hash.slice(1) : null;
}

export type LinkTokenPath =
  | "/auth/accept-invitation"
  | "/auth/reset-password"
  | "/offer/open"
  | "/interview-room/open"
  | "/schedule/open"
  | "/screening/open"
  | "/privacy/$organizationSlug/open"
  | "/privacy/$organizationSlug/confirm"
  | "/privacy/$organizationSlug/recover";

/**
 * The token of the link that opened `path`. The fragment is read on the first render and removed
 * right after it, so reloading the page or going back to it finds no token. Another link opened in
 * the same tab changes only the fragment, which loads nothing: the page then loads again, so that
 * link's token is read and removed the same way.
 */
export function useLinkToken(path: LinkTokenPath): string | null {
  const navigate = useNavigate();
  const read = path === "/privacy/$organizationSlug/recover" ? readRecoveryHandle : readLinkToken;
  const [token] = useState(() => (typeof window === "undefined" ? null : read(window.location.hash)));

  useEffect(() => {
    if (window.location.hash !== "") {
      // Replaces the current history entry: the URL with the token is not kept anywhere.
      // `params: true` keeps the path's parameters, such as the portal's organization slug.
      void navigate({ to: path, params: true, replace: true, resetScroll: false });
    }
  }, [navigate, path]);

  useEffect(() => {
    const onHashChange = () => {
      const { hash } = window.location;
      // A candidate's page must also hear of a broken link: it replaces what the page shows.
      const candidatePage =
        path === "/offer/open" ||
        path === "/schedule/open" ||
        path === "/screening/open" ||
        path === "/interview-room/open";
      if (read(hash) || (candidatePage && isEmptyLinkToken(hash))) {
        window.location.reload();
      }
    };
    window.addEventListener("hashchange", onHashChange);
    return () => window.removeEventListener("hashchange", onHashChange);
  }, [read, path]);

  return token;
}
