/**
 * The `redirect` query parameter of the sign-in page (spec §11 S2, AC 2): after signing in, the app
 * opens it only when it is a path on the app's own origin. Anything else (another origin, a
 * protocol-relative `//host` URL, a backslash trick, a `javascript:` URL, or a relative path) is
 * ignored, so a crafted sign-in link cannot send a user to another site.
 */
const PLACEHOLDER_ORIGIN = "https://app.invalid";

/** Only `/` followed by something other than `/` or `\` is a path; browsers read `/\host` as `//host`. */
const SAME_ORIGIN_PATH = /^\/(?![/\\])/;

/** The same-origin path, query, and fragment of `value`, or `undefined` when it is not one. */
export function safeRedirectPath(value: unknown): string | undefined {
  if (typeof value !== "string" || !SAME_ORIGIN_PATH.test(value)) {
    return undefined;
  }
  let url: URL;
  try {
    url = new URL(value, PLACEHOLDER_ORIGIN);
  } catch {
    return undefined;
  }
  if (url.origin !== PLACEHOLDER_ORIGIN) {
    return undefined;
  }
  // Normalising can create a new leading `//` (`/.//host`, `/a/..//host`, `/%2e//host`), so the
  // returned path is checked again.
  const path = `${url.pathname}${url.search}${url.hash}`;
  return SAME_ORIGIN_PATH.test(path) ? path : undefined;
}

/** SSO start rejects literal backslashes and encoded separators in the query and fragment (§9.2.3). */
export function ssoRedirectPath(value: unknown): string | undefined {
  const path = safeRedirectPath(value);
  return path && path.length <= 2048 && !path.includes("\\") && !/%(?:2f|5c)/i.test(path) ? path : undefined;
}
