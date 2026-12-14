/**
 * Where the E2E scenarios run.
 *
 * - **local** (the default): the config starts the API and the static server from this checkout,
 *   on a dedicated test database, and `global-setup.ts` creates one organization per project.
 * - **remote**: an app that is already deployed, such as staging. Setting any of the account
 *   variables below selects it. The config then starts no server and runs no `bootstrap`; it signs
 *   in to the one existing account and runs only the scenarios tagged `REMOTE_TAG`, which never
 *   send a failed sign-in (5 failures lock the account for 15 minutes, spec §7.3).
 *
 * A deployment built with `VITE_API_BASE_URL` (staging serves the API under `/api`) needs the same
 * value in this run's environment: the page monitor resolves the API's URLs from it (`api-base.ts`).
 *
 * The password is read here and kept out of every message, trace, and report (`secret-scan-reporter.ts`).
 */
import type { E2eAccount } from "./accounts";

/** The environment variables of the remote account. The password never goes on a command line. */
export const REMOTE_VARIABLES = {
  organizationSlug: "VEYTOR_E2E_ORG_SLUG",
  email: "VEYTOR_E2E_EMAIL",
  password: "VEYTOR_E2E_PASSWORD",
} as const;

/** The scenarios that are safe to run against a deployed app: only successful sign-ins. */
export const REMOTE_TAG = "@remote";

export type LocalTarget = { kind: "local" };

export type RemoteTarget = {
  kind: "remote";
  /** The deployed app's origin, from `PLAYWRIGHT_BASE_URL`. */
  baseURL: string;
  /** The organization's and the owner's names come from `GET /v1/me` after signing in. */
  account: E2eAccount & { organizationName: null; displayName: null };
};

export type E2eTarget = LocalTarget | RemoteTarget;

type Environment = Readonly<Record<string, string | undefined>>;

function value(env: Environment, name: string): string | undefined {
  const raw = env[name];
  return raw === undefined || raw === "" ? undefined : raw;
}

/** A variable's name followed by its legacy `TALVORO_*` name, when it is a `VEYTOR_*` variable (ADR 0019). */
function variableNames(name: string): string[] {
  return name.startsWith("VEYTOR_") ? [name, `TALVORO_${name.slice("VEYTOR_".length)}`] : [name];
}

/**
 * A variable's value, treating an empty value as unset. For a `VEYTOR_*` variable that is unset,
 * the same variable under its legacy `TALVORO_*` name is read instead (ADR 0019), so a runner that
 * still sets only the old names keeps working.
 */
export function readVariable(env: Environment, name: string): string | undefined {
  return readVariableValues(env, name)[0];
}

/** Every distinct non-empty value a variable holds under its current and legacy names, current first. */
export function readVariableValues(env: Environment, name: string): string[] {
  const values = variableNames(name).map((each) => value(env, each));
  return [...new Set(values.filter((each): each is string => each !== undefined))];
}

/** Reads the target from the environment. Throws, naming the missing variables only, when remote mode is incomplete. */
export function e2eTarget(env: Environment = process.env): E2eTarget {
  const names = Object.values(REMOTE_VARIABLES);
  if (names.every((name) => readVariable(env, name) === undefined)) {
    return { kind: "local" };
  }
  const missing = [...names, "PLAYWRIGHT_BASE_URL"].filter((name) => readVariable(env, name) === undefined);
  if (missing.length > 0) {
    throw new Error(
      `Remote E2E mode needs ${missing.join(", ")}. Set all of ${names.join(", ")} and PLAYWRIGHT_BASE_URL, or none of them for the local run.`,
    );
  }
  const baseURL = value(env, "PLAYWRIGHT_BASE_URL") as string;
  let origin: string;
  try {
    origin = new URL(baseURL).origin;
  } catch {
    throw new Error(
      `Remote E2E mode needs PLAYWRIGHT_BASE_URL to be an absolute URL, such as https://staging.example:8443.`,
    );
  }
  return {
    kind: "remote",
    baseURL: origin,
    account: {
      organizationSlug: readVariable(env, REMOTE_VARIABLES.organizationSlug) as string,
      email: readVariable(env, REMOTE_VARIABLES.email) as string,
      password: readVariable(env, REMOTE_VARIABLES.password) as string,
      organizationName: null,
      displayName: null,
    },
  };
}
