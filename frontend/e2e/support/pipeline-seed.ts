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
export function seedSources(
  organization: string,
  applications: { id: string; source: string; sourceDetail?: string }[],
) {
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
      : [
          `UPDATE applications SET source = :'source${index}',`,
          `source_detail = nullif(:'detail${index}', '') WHERE id = :'id${index}';`,
        ].join(" "),
  );
  const variables = applications.flatMap((application, index) => [
    "-v",
    `id${index}=${application.id}`,
    "-v",
    `source${index}=${application.source}`,
    "-v",
    `detail${index}=${application.sourceDetail ?? ""}`,
  ]);
  pipelineSql(organization, variables, updates.join("\n"));
}

/** Times are relative to the database's clock: days back, then hours from there. */
export type HistorySeed = {
  offers: {
    id: string;
    application: string;
    status: "draft" | "sent_to_candidate" | "accepted" | "declined";
    approvalHours?: number;
    answerDays?: number;
  }[];
  /** A booked interview through a link of its own, or a link that expired without a booking. */
  interviews: {
    application: string;
    stage: string;
    outcome: "held" | "cancelled" | "expired";
    daysAgo: number;
    hoursToBook?: number;
    linkExpired?: boolean;
  }[];
  feedback: {
    application: string;
    stage: string;
    interviewer: string;
    hoursAgo: number;
    hoursToSubmit?: number;
  }[];
};

/**
 * Offers, interviews, and scorecard requests in the states and at the ages the dashboards count.
 * The API stamps the current time, so it cannot produce a known duration.
 */
export function seedHistory(organization: string, interviewer: string, { offers, interviews, feedback }: HistorySeed) {
  const variables: string[] = ["-v", `interviewer=${interviewer}`];
  const set = (name: string, value: string | number) => {
    variables.push("-v", `${name}=${value}`);
    return `:'${name}'`;
  };
  const scope = "organization_id, business_unit_id, job_id";
  const statements: string[] = [];
  offers.forEach((offer, index) => {
    const id = set(`offer${index}`, offer.id);
    const application = set(`offerApplication${index}`, offer.application);
    const status = set(`offerStatus${index}`, offer.status);
    const approval = set(`approval${index}`, offer.approvalHours ?? 0);
    const answer = set(`answer${index}`, offer.answerDays ?? 0);
    const sent = offer.status !== "draft";
    const accepted = offer.status === "accepted";
    const answered = accepted || offer.status === "declined";
    const when = (condition: boolean, value: string) => (condition ? value : "NULL");
    const hash = "decode(repeat('ab', 32), 'hex')";
    statements.push(
      `INSERT INTO job_openings (id, ${scope}, status, created_at)`,
      `SELECT ${id}::uuid, ${scope}, 'open', now() - interval '10 days' FROM applications WHERE id = ${application};`,
      `INSERT INTO job_offers (id, ${scope}, application_id, candidate_id, job_opening_id, status,`,
      "contract_type, created_by, created_at, updated_at, start_date, currency, base_salary_cents, salary_period,",
      "submitted_at, approved_at, sent_at, expires_at, link_version, rendered_letter, terms_snapshot,",
      "letter_sha256, provenance_email_sha256, answered_at, answered_email_sha256, answer_proof, decline_reason,",
      "signature_name, signed_letter_sha256, signed_disclosure_sha256, signed_disclosure_version,",
      "signed_disclosure_locale, signed_disclosure_pack)",
      `SELECT ${id}::uuid, ${scope}, id, candidate_id, ${id}::uuid, ${status}, 'clt',`,
      "jsonb_build_object('kind', 'user', 'id', :'interviewer'), now() - interval '10 days', now(),",
      "date '2099-03-01', 'BRL', 1200000, 'month',",
      `${when(sent, "now() - interval '10 days'")},`,
      `${when(sent, `now() - interval '10 days' + make_interval(hours => ${approval}::int)`)},`,
      `${when(sent, "now() - interval '8 days'")},`,
      // The sent offer nobody answered expired yesterday.
      `${when(sent, "now() - interval '1 day'")}, ${sent ? 1 : 0},`,
      `${when(sent, "'Offer letter'")}, ${when(sent, "'{}'::jsonb")}, ${when(sent, hash)},`,
      `${when(sent, "'seed'")},`,
      `${when(answered, `now() - interval '8 days' + make_interval(days => ${answer}::int)`)},`,
      `${when(answered, "'seed'")}, ${when(answered, "'email_link'")},`,
      `${when(offer.status === "declined", "'compensation'")},`,
      `${when(accepted, "'Signed Name'")}, ${when(accepted, hash)}, ${when(accepted, hash)},`,
      `${when(accepted, "1")}, ${when(accepted, "'en-US'")}, ${when(accepted, "'br'")}`,
      `FROM applications WHERE id = ${application};`,
    );
  });
  interviews.forEach((interview, index) => {
    const application = set(`interviewApplication${index}`, interview.application);
    const stage = set(`interviewStage${index}`, interview.stage);
    const days = set(`days${index}`, interview.daysAgo);
    const hours = set(`hours${index}`, interview.hoursToBook ?? 0);
    const link = `md5(${application} || ':link:${index}')::uuid`;
    const booked = `now() - make_interval(days => ${days}::int)`;
    const status = { held: "completed", cancelled: "cancelled", expired: "expired" }[interview.outcome];
    const expired = interview.outcome === "expired" || interview.linkExpired;
    statements.push(
      `INSERT INTO scheduling_links (id, ${scope}, application_id, candidate_id, stage_id, interviewer_user_id,`,
      "duration_minutes, status, cancel_reason, expires_at, invitation_channel, invitation_delivery,",
      "created_by, created_at, updated_at)",
      `SELECT ${link}, ${scope}, id, candidate_id, ${stage}::uuid, :'interviewer'::uuid, 60, '${status}',`,
      `${interview.outcome === "cancelled" ? "'staff'" : "NULL"},`,
      `now() ${expired ? "- interval '1 day'" : "+ interval '30 days'"}, 'none', 'no_channel',`,
      "jsonb_build_object('kind', 'user', 'id', :'interviewer'),",
      `${booked} - make_interval(hours => ${hours}::int), now()`,
      `FROM applications WHERE id = ${application};`,
    );
    if (interview.outcome === "expired") return;
    const cancelled = interview.outcome === "cancelled";
    // Yesterday or earlier, on the quarter-hour grid; each interview at a time of its own.
    const start = `date_bin('15 minutes', ${booked} + interval '1 day' + interval '${index} hours' * 2, timestamptz '2000-01-01Z')`;
    statements.push(
      `INSERT INTO scheduled_events (id, ${scope}, application_id, link_id, candidate_id, interviewer_user_id,`,
      "provider, provider_account_id, starts_at, ends_at, blocked_range, interviewer_time_zone, status,",
      "cancel_reason, cancelled_at, calendar_sync, sync_operation, reminder_channel, confirmation_delivery,",
      "booked_at, created_at, updated_at)",
      `SELECT md5(${link}::text)::uuid, ${scope}, id, ${link}, candidate_id, :'interviewer'::uuid,`,
      `'google', 'seed', ${start}, ${start} + interval '1 hour',`,
      `tstzrange(${start}, ${start} + interval '1 hour'), 'UTC', '${cancelled ? "cancelled" : "confirmed"}',`,
      `${cancelled ? "'staff', now()" : "NULL, NULL"}, 'synced', 'create', 'none', 'skipped',`,
      `${booked}, ${booked}, now() FROM applications WHERE id = ${application};`,
    );
  });
  feedback.forEach((request, index) => {
    const application = set(`feedbackApplication${index}`, request.application);
    const stage = set(`feedbackStage${index}`, request.stage);
    const who = set(`who${index}`, request.interviewer);
    const ago = set(`ago${index}`, request.hoursAgo);
    const took = set(`took${index}`, request.hoursToSubmit ?? 0);
    const submitted = request.hoursToSubmit !== undefined;
    const requested = `now() - make_interval(hours => ${ago}::int)`;
    statements.push(
      `INSERT INTO scorecard_submissions (id, ${scope}, application_id, stage_id, interviewer_user_id, status,`,
      "template_snapshot, ratings, recommendation, requested_by, requested_at, submitted_at)",
      `SELECT gen_random_uuid(), ${scope}, id, ${stage}::uuid, ${who}::uuid,`,
      submitted ? "'submitted', '[]'::jsonb, '[]'::jsonb, 'yes'," : "'requested', NULL, NULL, NULL,",
      `jsonb_build_object('kind', 'user', 'id', :'interviewer'), ${requested},`,
      submitted ? `${requested} + make_interval(hours => ${took}::int)` : "NULL",
      `FROM applications WHERE id = ${application};`,
    );
  });
  pipelineSql(organization, variables, statements.join("\n"));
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
