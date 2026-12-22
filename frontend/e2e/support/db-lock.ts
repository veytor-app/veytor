// Holds a row lock on a candidate in the E2E database, so a scenario can queue two moves of one
// application behind it and know that the stage-entry worker, which starts only after the first
// move commits, queues behind the second.

import { type ChildProcessWithoutNullStreams, execFileSync, spawn } from "node:child_process";

function connection(): NodeJS.ProcessEnv {
  const database = process.env.DATABASE_URL;
  if (!database) throw new Error("This E2E scenario requires a dedicated test database (DATABASE_URL).");
  const parsed = new URL(database);
  return {
    ...process.env,
    PGHOST: parsed.hostname,
    PGPORT: parsed.port || "5432",
    PGDATABASE: parsed.pathname.slice(1),
    PGUSER: decodeURIComponent(parsed.username),
    PGPASSWORD: decodeURIComponent(parsed.password),
  };
}

export type CandidateLock = {
  /** The number of other database sessions that wait for this lock, directly or behind another waiter. */
  waiters(): number;
  release(): Promise<void>;
};

/** Takes `FOR UPDATE` on the candidate's row and keeps it until `release`. */
export async function holdCandidateLock(organization: string, candidate: string): Promise<CandidateLock> {
  const psql: ChildProcessWithoutNullStreams = spawn(
    "psql",
    [
      "-X",
      "-q",
      "-t",
      "-A",
      "-v",
      "ON_ERROR_STOP=1",
      "-v",
      `organization=${organization}`,
      "-v",
      `candidate=${candidate}`,
    ],
    { env: connection() },
  );
  let output = "";
  psql.stdout.on("data", (chunk: Buffer) => {
    output += chunk.toString();
  });
  let failure = "";
  psql.stderr.on("data", (chunk: Buffer) => {
    failure += chunk.toString();
  });
  let released = false;
  const exited = new Promise<number | null>((resolve) => psql.on("close", resolve));
  psql.stdin.write(
    [
      "BEGIN;",
      "SELECT set_config('talvoro.organization_id', :'organization', true);",
      "SELECT id FROM candidates WHERE id = :'candidate' FOR UPDATE;",
      "SELECT 'pid=' || pg_backend_pid();",
      "",
    ].join("\n"),
  );
  const pid = await new Promise<number>((resolve, reject) => {
    const check = () => {
      const match = /pid=(\d+)/.exec(output);
      if (match?.[1]) resolve(Number(match[1]));
    };
    psql.stdout.on("data", check);
    psql.on("close", () => reject(new Error(`psql ended before it held the lock: ${failure}`)));
    check();
  });
  return {
    waiters: () =>
      Number(
        execFileSync(
          "psql",
          [
            "-X",
            "-q",
            "-t",
            "-A",
            "-c",
            `WITH RECURSIVE queued(pid) AS (
              SELECT pid FROM pg_stat_activity WHERE ${pid} = ANY(pg_blocking_pids(pid))
              UNION
              SELECT a.pid FROM pg_stat_activity a JOIN queued q ON q.pid = ANY(pg_blocking_pids(a.pid))
            ) SELECT count(*) FROM queued`,
          ],
          { env: connection(), encoding: "utf8" },
        ).trim(),
      ),
    release: async () => {
      if (!released) {
        released = true;
        psql.stdin.end("COMMIT;\n\\q\n");
      }
      await exited;
    },
  };
}
