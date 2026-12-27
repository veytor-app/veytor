// Seeds what the public API cannot yet produce in a test: an application's age in its stage and its
// scorecard counters. The IDs come from the isolated test tenant; psql variables quote them as literals.

import { execFileSync } from "node:child_process";

export type ApplicationSeed = { id: string; daysInStage?: number; scorecardsRequested?: number };

export function seedApplications(organization: string, applications: ApplicationSeed[]) {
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
  pipelineSql(organization, variables, updates.join("\n"));
}

/**
 * The public intake and the channels set a source; a staff test sets it directly. A referral
 * application must name a referral link of its own job, so the job gets one first.
 */
export function seedSources(organization: string, applications: { id: string; source: string }[]) {
  const updates = applications.map(({ source }, index) =>
    source === "referral"
      ? [
          "INSERT INTO referral_links",
          "(id, organization_id, business_unit_id, job_id, referrer_user_id, code, created_at)",
          "SELECT gen_random_uuid(), organization_id, business_unit_id, job_id,",
          "(SELECT id FROM users WHERE organization_id = a.organization_id ORDER BY id LIMIT 1),",
          "substr(replace(gen_random_uuid()::text, '-', ''), 1, 22), now()",
          `FROM applications a WHERE id = :'id${index}'`,
          "ON CONFLICT (organization_id, job_id, referrer_user_id) DO NOTHING;",
          `UPDATE applications a SET source = :'source${index}', referral_link_id = l.id`,
          "FROM referral_links l WHERE l.organization_id = a.organization_id AND l.job_id = a.job_id",
          `AND a.id = :'id${index}';`,
        ].join(" ")
      : `UPDATE applications SET source = :'source${index}' WHERE id = :'id${index}';`,
  );
  const variables = applications.flatMap((application, index) => [
    "-v",
    `id${index}=${application.id}`,
    "-v",
    `source${index}=${application.source}`,
  ]);
  pipelineSql(organization, variables, updates.join("\n"));
}

export function idleExpiry(organization: string, user: string) {
  const expiry = pipelineSql(
    organization,
    ["-v", `reader=${user}`],
    "SELECT idle_expires_at FROM sessions WHERE user_id = :'reader' ORDER BY created_at DESC LIMIT 1;",
  );
  if (!expiry) throw new Error("Missing live board reader session");
  return expiry;
}

function pipelineSql(organization: string, variables: string[], sql: string) {
  const database = process.env.DATABASE_URL;
  if (!database) throw new Error("The pipeline search E2E requires a dedicated test database.");
  const parsed = new URL(database);
  return execFileSync(
    "psql",
    ["-X", "-qAt", "-v", "ON_ERROR_STOP=1", "-v", `organization=${organization}`, ...variables],
    {
      env: {
        ...process.env,
        PGHOST: parsed.hostname,
        PGPORT: parsed.port || "5432",
        PGDATABASE: parsed.pathname.slice(1),
        PGUSER: decodeURIComponent(parsed.username),
        PGPASSWORD: decodeURIComponent(parsed.password),
      },
      input: `BEGIN;\nSET LOCAL talvoro.organization_id = :'organization';\n${sql}\nCOMMIT;\n`,
      encoding: "utf8",
    },
  ).trim();
}
