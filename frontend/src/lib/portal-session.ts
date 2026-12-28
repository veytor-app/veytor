/**
 * The organization a portal session was opened for (consent, privacy, and AI audit spec §7.3,
 * §9 R2). The overview (`PortalMe`) names no slug, so the page that opens a session records the
 * slug of its own address with the controller's names, and the pages that follow check that the
 * overview they show belongs to the address they were opened on.
 *
 * The record is a first-party cookie, not `localStorage`: a browser that refuses storage writes
 * still keeps cookies (it could not hold the portal session otherwise). It names only the
 * organization, never the candidate.
 *
 * - On HTTPS the cookie carries the `__Host-` prefix (`Path=/`, no `Domain`), so a sibling host or
 *   a same-name cookie with a more specific path cannot shadow it. Plain-HTTP development uses the
 *   bare name. More than one cookie of the name reads as no record.
 * - A write that the browser did not keep is detected by reading it back: the record of this tab's
 *   successful sign-in then lives in memory, and a stale cookie is never read in its place.
 */

const RECORD_COOKIE = "veytor_portal_org";
/** The name of the record in 1.0.0: read while there is no new one, and cleared on a write. */
const OLD_RECORD_COOKIE = "talvoro_portal_org";

/** The organization a portal session was opened for. */
export type PortalSessionRecord = {
  phoneSession?: true;
  organizationSlug: string;
  organizationName: string;
  businessUnitName: string;
};

let memoryRecord: PortalSessionRecord | null = null;
// Set when the cookie could not be written or removed: the in-memory value is the truth.
let useMemory = false;

function isSecure(): boolean {
  return typeof window !== "undefined" && window.location.protocol === "https:";
}

function cookieName(base: string): string {
  return isSecure() ? `__Host-${base}` : base;
}

function writeCookie(value: string | null, base = RECORD_COOKIE): void {
  if (typeof document === "undefined") {
    return;
  }
  const attributes = isSecure() ? "; Path=/; Secure" : "; Path=/privacy";
  const expiry = value === null ? "; Max-Age=0" : "";
  try {
    // biome-ignore lint/suspicious/noDocumentCookie: the write is read back at once, which the asynchronous Cookie Store API cannot do, and it is missing in some browsers.
    document.cookie = `${cookieName(base)}=${encodeURIComponent(value ?? "")}${attributes}; SameSite=Strict${expiry}`;
  } catch {
    // A browser that refuses the cookie reads back as having none.
  }
}

/**
 * The raw values of every cookie of the record's name (more than one is a shadowed record).
 * The 1.0.0 name counts only while there is none of the new name.
 */
function readCookies(): string[] {
  if (typeof document === "undefined") {
    return [];
  }
  let cookies: string;
  try {
    cookies = document.cookie;
  } catch {
    return [];
  }
  const current = valuesOf(cookies, cookieName(RECORD_COOKIE));
  return current.length > 0 ? current : valuesOf(cookies, cookieName(OLD_RECORD_COOKIE));
}

function valuesOf(cookies: string, wanted: string): string[] {
  const values: string[] = [];
  for (const entry of cookies.split(";")) {
    const [name, ...rest] = entry.trim().split("=");
    if (name === wanted && rest.join("=")) {
      values.push(rest.join("="));
    }
  }
  return values;
}

function parseRecord(raw: string): PortalSessionRecord | null {
  try {
    const value: unknown = JSON.parse(decodeURIComponent(raw));
    if (
      typeof value === "object" &&
      value !== null &&
      "organizationSlug" in value &&
      "organizationName" in value &&
      "businessUnitName" in value &&
      typeof value.organizationSlug === "string" &&
      typeof value.organizationName === "string" &&
      typeof value.businessUnitName === "string"
    ) {
      return {
        ...("phoneSession" in value && value.phoneSession === true ? { phoneSession: true as const } : {}),
        organizationSlug: value.organizationSlug,
        organizationName: value.organizationName,
        businessUnitName: value.businessUnitName,
      };
    }
  } catch {
    // A value this code did not write is no record.
  }
  return null;
}

function readCookieRecord(): PortalSessionRecord | null {
  const values = readCookies();
  return values.length === 1 && values[0] !== undefined ? parseRecord(values[0]) : null;
}

/** Records the organization a session was just opened for. */
export function recordPortalSession(record: PortalSessionRecord): void {
  memoryRecord = record;
  writeCookie(JSON.stringify(record));
  // A return to 1.0.0 must not find the record of an earlier session.
  writeCookie(null, OLD_RECORD_COOKIE);
  const stored = readCookieRecord();
  // A refused or shadowed write reads back as another value: this tab keeps its own record.
  useMemory =
    stored === null ||
    stored.phoneSession !== record.phoneSession ||
    stored.organizationSlug !== record.organizationSlug ||
    stored.organizationName !== record.organizationName ||
    stored.businessUnitName !== record.businessUnitName;
}

/** Forgets the organization of a session that ended. The record never outlives its session. */
export function clearPortalSessionRecord(): void {
  memoryRecord = null;
  writeCookie(null);
  writeCookie(null, OLD_RECORD_COOKIE);
  // A removal the browser did not keep leaves a record nobody may read.
  useMemory = readCookies().length > 0;
}

/** The organization the current session was opened for, or `null` when none was recorded. */
export function readPortalSessionRecord(): PortalSessionRecord | null {
  return useMemory ? memoryRecord : readCookieRecord();
}

/** Whether the record names the organization of `organizationSlug` and the overview's controller. */
export function isRecordedForAddress(
  organizationSlug: string,
  controller: { organization_name: string; business_unit_name: string },
): boolean {
  const record = readPortalSessionRecord();
  return (
    record !== null &&
    record.organizationSlug.toLowerCase() === organizationSlug.toLowerCase() &&
    record.organizationName === controller.organization_name &&
    record.businessUnitName === controller.business_unit_name
  );
}
