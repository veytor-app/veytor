/**
 * The two API editions a local E2E run starts (`playwright.config.ts`). The Community Edition API
 * serves the app on `WEB_PORT`, and almost every scenario runs against it. The Enterprise Edition
 * API (`veytor-ee`, ADR 0003 §5) serves a second copy of the app on `WEB_PORT + 100`, for the
 * scenarios that need an Enterprise extension, such as candidate PII masking for a client reviewer
 * (consent, privacy, and AI audit spec §9 S9 AC 4).
 *
 * The Enterprise ports are derived, so no new variable is needed: a worktree slot's ports are
 * `8100 + slot` and `3100 + slot` (slots 1 to 99), so `+ 100` never meets another slot's ports; CI
 * uses `8080`/`4173`, so the Enterprise pair is `8180`/`4273`.
 */

/** The offset of the Enterprise pair's ports from the Community pair's. */
export const ENTERPRISE_PORT_OFFSET = 100;

/** The offset of the local test identity provider's port from the Community web port (`oidc-provider.ts`). */
export const IDENTITY_PROVIDER_PORT_OFFSET = 200;

/** The Community and Enterprise ports, from `API_PORT` and `WEB_PORT` (CI's defaults otherwise). */
export function e2ePorts(env: NodeJS.ProcessEnv = process.env) {
  const webPort = Number(env.WEB_PORT ?? 4173);
  const apiPort = Number(env.API_PORT ?? 8080);
  return {
    webPort,
    apiPort,
    enterpriseWebPort: webPort + ENTERPRISE_PORT_OFFSET,
    enterpriseApiPort: apiPort + ENTERPRISE_PORT_OFFSET,
    // A separate CE writer, outside both edition and identity provider slot ranges.
    boardWriterPort: apiPort + 300,
    // The messaging provider's stand-in (screening spec §7.15), outside every range above.
    inspectorPort: apiPort + 400,
    identityProviderPort: webPort + IDENTITY_PROVIDER_PORT_OFFSET,
    // The calendar provider's stand-in (interview scheduling spec §9 S6), outside every range above.
    calendarMockPort: apiPort + 500,
  };
}

/** The origin (and issuer) of the local test identity provider of the SSO scenarios. */
export function identityProviderOrigin(env: NodeJS.ProcessEnv = process.env): string {
  return `http://127.0.0.1:${e2ePorts(env).identityProviderPort}`;
}

/** The origin of `ats-calendar-mock`, which stands in for the calendar provider. */
export function calendarMockOrigin(env: NodeJS.ProcessEnv = process.env): string {
  return `http://127.0.0.1:${e2ePorts(env).calendarMockPort}`;
}

/** The origin of the app served with the Enterprise Edition API. */
export function enterpriseAppOrigin(env: NodeJS.ProcessEnv = process.env): string {
  return `http://127.0.0.1:${e2ePorts(env).enterpriseWebPort}`;
}

/** The API-only Community process that writes to the primary Community database. */
export function boardWriterOrigin(): string {
  return `http://127.0.0.1:${e2ePorts().boardWriterPort}`;
}
