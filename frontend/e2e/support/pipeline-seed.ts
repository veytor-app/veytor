// Seeds what the public API cannot yet produce in a test: an application's age in its stage and its
// scorecard counters. The IDs come from the isolated test tenant; psql variables quote them as literals.

import { execFileSync } from "node:child_process";

export type ApplicationSeed = { id: string; daysInStage?: number; scorecardsRequested?: number };

export function seedApplications(organization: string, applications: ApplicationSeed[]) {
  const database = process.env.DATABASE_URL;
  if (!database) throw new Error("The pipeline search E2E requires a dedicated test database.");
  const parsed = new URL(database);
  const updates = applications.map((_, index) =>
    [
      "UPDATE applications SET",
      `stage_entered_at = now() - make_interval(days => :'days${index}'::int),`,
      `scorecards_requested = :'requested${index}'::smallint`,
      `WHERE id = :'id${index}';`,
    ].join(" "),
  );
  const variables = applications.flatMap((application, index) => [
    "-v",
    `id${index}=${application.id}`,
    "-v",
    `days${index}=${application.daysInStage ?? 0}`,
    "-v",
    `requested${index}=${application.scorecardsRequested ?? 0}`,
  ]);
  execFileSync("psql", ["-X", "-q", "-v", "ON_ERROR_STOP=1", "-v", `organization=${organization}`, ...variables], {
    env: {
      ...process.env,
      PGHOST: parsed.hostname,
      PGPORT: parsed.port || "5432",
      PGDATABASE: parsed.pathname.slice(1),
      PGUSER: decodeURIComponent(parsed.username),
      PGPASSWORD: decodeURIComponent(parsed.password),
    },
    input: `BEGIN;\nSELECT set_config('talvoro.organization_id', :'organization', true);\n${updates.join("\n")}\nCOMMIT;\n`,
    stdio: ["pipe", "ignore", "pipe"],
  });
}
