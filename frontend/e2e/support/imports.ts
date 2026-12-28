// Synthetic import responses for the pages built before the handlers ship.

import type { Page, Request } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";

type Schema = components["schemas"];

function id(number: number): string {
  return `33000000-0000-4000-8000-${String(number).padStart(12, "0")}`;
}

export const importIds = {
  businessUnit: id(1),
  batch: id(2),
  job: id(3),
  stage: id(4),
  candidate: id(5),
  otherCandidate: id(6),
  user: id(7),
  otherBatch: id(9),
  otherBusinessUnit: id(10),
};
const ids = importIds;

const me: Schema["Me"] = {
  business_units: [
    {
      id: ids.businessUnit,
      name: "Engineering",
      archived: false,
      country_code: "BR",
      currency_code: "BRL",
      distance_unit: "km",
      is_external_client: false,
    },
  ],
  organization: { id: ids.businessUnit, name: "Example", slug: "example" },
  edition: "community",
  enterprise_modules: [],
  permissions: {
    organization: ["organization.read"],
    business_units: { [ids.businessUnit]: ["candidates.read", "candidates.manage", "imports.manage"] },
  },
  user: { id: ids.user, org_role: "member", display_name: "Example Recruiter", email: "r@example.test" },
};

const columns: Schema["ImportColumn"][] = [
  { label: "Nome completo", samples: ["Ana Exemplo", "Bruno Exemplo"] },
  { label: "E-mail", samples: ["ana@example.test"] },
  { label: "Telefone", samples: ["+5511900000001"] },
  { label: "Vaga", samples: ["Engenharia"] },
  { label: "Etapa", samples: ["Triagem"] },
];

const base: Schema["ImportBatch"] = {
  available_actions: ["edit_mapping", "cancel"],
  columns,
  committed_at: null,
  committed_by: null,
  confirmation_version: null,
  created_at: "2026-12-27T10:00:00Z",
  created_by: ids.user,
  delimiter: ";",
  encoding: "windows-1252",
  expires_at: "2027-01-10T10:00:00Z",
  failure_code: null,
  finished_at: null,
  format: "csv",
  id: ids.batch,
  mapping: null,
  mapping_revision: 0,
  preview_revision: null,
  processed_rows: 0,
  purged_at: null,
  row_count: 8,
  size_bytes: 412,
  status: "needs_mapping",
  suggested_mapping: { full_name: 0, email: 1, phone: 2, job: 3, stage: 4 },
  summary: {},
};

const summary: Schema["ImportPreviewSummary"] = {
  rows: 8,
  create: 1,
  merge: 1,
  skip: 1,
  error: 5,
  with_warnings: 1,
  candidates_to_create: 1,
  applications_to_create: 2,
  keys_to_add: 1,
  notices: { email: 0, phone: 1, undelivered: 0 },
  key_change_notices: 1,
  by_skip_reason: { no_change: 1 },
  by_error_code: {},
  by_warning_code: { full_name_differs: 1 },
};

function row(
  line: number,
  action: Schema["ImportRowAction"],
  patch: Partial<Schema["ImportRow"]>,
): Schema["ImportRow"] {
  return {
    line,
    action,
    application_id: null,
    job_id: null,
    candidate_id: null,
    changed_since_preview: false,
    committed_action: null,
    errors: [],
    matched_on: [],
    skip_reason: null,
    warnings: [],
    values: {
      full_name: `Pessoa Exemplo ${line}`,
      email: `pessoa${line}@example.test`,
      phone: null,
      linkedin_url: null,
      country_code: "BR",
      locale: "pt-BR",
      last_activity_on: null,
      job_id: ids.job,
      stage_id: ids.stage,
      tax_id_present: false,
    },
    ...patch,
  };
}

const phoneOnly = row(2, "create", {});
export const previewRows: Schema["ImportRow"][] = [
  { ...phoneOnly, values: phoneOnly.values && { ...phoneOnly.values, email: null, phone: "+5511900000001" } },
  row(3, "merge", {
    candidate_id: ids.candidate,
    matched_on: ["email"],
    warnings: [{ code: "full_name_differs", field: "full_name" }],
  }),
  row(4, "skip", { skip_reason: "no_change" }),
  row(5, "error", {
    errors: [
      {
        code: "candidate.key_held",
        conflicts: [
          { key: "email", candidate_id: ids.candidate },
          { key: "phone", candidate_id: ids.otherCandidate },
        ],
      },
    ],
  }),
  row(6, "error", { errors: [{ code: "candidate.phone_match_unconfirmed", candidate_id: ids.otherCandidate }] }),
  row(7, "error", { errors: [{ code: "last_activity_on.past_retention", field: "last_activity_on" }] }),
  row(8, "error", { errors: [{ code: "candidate.key_held", conflicts: [{ key: "email", holder_line: 2 }] }] }),
  row(9, "error", { errors: [{ code: "candidate.phone_match_unconfirmed", holder_line: 2 }] }),
];

/** The rows after a commit: the values are gone, the outcomes and record IDs stay. */
const committedRows: Schema["ImportRow"][] = [
  row(2, "create", { values: null, committed_action: "created", candidate_id: ids.candidate, job_id: ids.job }),
  row(3, "merge", { values: null, committed_action: "merged", candidate_id: ids.otherCandidate, job_id: ids.job }),
  row(5, "create", {
    values: null,
    committed_action: "error",
    changed_since_preview: true,
    errors: [{ code: "row.preview_changed" }],
  }),
];

/** What the server does with each `commit`, in order. `accepted` when the list is empty. */
export type CommitAnswer = "accepted" | "lost-before" | "lost-after" | "other-running";

/** Ends the commit, as the worker does: counts written, file content deleted. */
export function finishCommit(fixture: ImportFixture, status: "completed" | "cancelled" = "completed") {
  fixture.batch = {
    ...fixture.batch,
    status,
    processed_rows: fixture.batch.row_count ?? 0,
    finished_at: "2026-12-27T11:05:00Z",
    purged_at: "2026-12-27T11:05:00Z",
    columns: null,
    mapping: null,
    suggested_mapping: null,
    available_actions: ["download_errors"],
    summary: {
      ...fixture.batch.summary,
      commit: { created: 1, merged: 1, skipped: 1, error: 5, applications: 2, keys_added: 1 },
    },
  };
}

/** A batch at its preview, ready to be confirmed. */
export const previewedBatch: Partial<Schema["ImportBatch"]> = {
  status: "previewed",
  mapping_revision: 1,
  preview_revision: 1,
  available_actions: ["edit_mapping", "download_errors", "cancel", "commit"],
  summary: { preview: summary },
};

export type ImportFixture = {
  commitAnswers: CommitAnswer[];
  commits: Schema["CommitImport"][];
  batch: Schema["ImportBatch"];
  mappingWrites: Schema["ImportMapping"][];
  requests: Request[];
};

/** The same user with a second unit that may import too. */
const meInTwoUnits: Schema["Me"] = {
  ...me,
  business_units: [
    ...me.business_units,
    ...me.business_units.map((unit) => ({ ...unit, id: ids.otherBusinessUnit, name: "Sales" })),
  ],
  permissions: {
    ...me.permissions,
    business_units: {
      ...me.permissions.business_units,
      [ids.otherBusinessUnit]: me.permissions.business_units[ids.businessUnit] ?? [],
    },
  },
};

/** Serves the import operations of one batch, which moves as the page's writes move it. */
export async function useImportFixture(
  page: Page,
  start: Partial<Schema["ImportBatch"]> = {},
  { secondUnit = false } = {},
) {
  const fixture: ImportFixture = {
    batch: { ...base, ...start },
    commitAnswers: [],
    commits: [],
    mappingWrites: [],
    requests: [],
  };
  const unit = `**/v1/business-units/${ids.businessUnit}`;
  const one = `${unit}/imports/${ids.batch}`;
  page.on("request", (request) => fixture.requests.push(request));
  await page.route("**/v1/me", (route) => route.fulfill({ json: secondUnit ? meInTwoUnits : me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await page.route("**/v1/countries", (route) =>
    route.fulfill({ json: { countries: [{ code: "BR", pack_id: "br", currency_code: "BRL", distance_unit: "km" }] } }),
  );
  await page.route(`${unit}/jobs?*`, (route) =>
    route.fulfill({
      json: { items: [{ id: ids.job, title: "Platform Engineer", status: "open" }], next_cursor: null },
    }),
  );
  await page.route(`${unit}/jobs/${ids.job}/stages?*`, (route) =>
    route.fulfill({
      json: {
        items: [
          {
            id: ids.stage,
            job_id: ids.job,
            name: null,
            default_key: "screening",
            category: "active",
            position: 1,
            archived_at: null,
          },
          { id: id(8), job_id: ids.job, name: "Hired", category: "hired", position: 2, archived_at: null },
        ],
      },
    }),
  );
  await page.route(`${unit}/imports`, (route) => {
    fixture.batch = { ...base, status: "needs_mapping" };
    return route.fulfill({ status: 201, json: fixture.batch });
  });
  await page.route(one, (route) => route.fulfill({ json: fixture.batch }));
  await page.route(`${one}/values?*`, (route) => {
    const within = new URL(route.request().url()).searchParams.has("within_column");
    return route.fulfill({
      json: {
        truncated: false,
        items: within
          ? [{ value: "Triagem", within_value: "Engenharia", rows: 4, first_line: 2 }]
          : [{ value: "Engenharia", rows: 4, first_line: 2 }],
      },
    });
  });
  await page.route(`${one}/mapping`, (route) => {
    const { mapping } = route.request().postDataJSON() as { mapping: Schema["ImportMapping"] };
    fixture.mappingWrites.push(mapping);
    fixture.batch = {
      ...fixture.batch,
      mapping,
      mapping_revision: fixture.batch.mapping_revision + 1,
      preview_revision: 1,
      status: "previewed",
      available_actions: ["edit_mapping", "download_errors", "cancel", "commit"],
      summary: { preview: summary },
    };
    return route.fulfill({ status: 202, json: fixture.batch });
  });
  await page.route(`${one}/rows?*`, (route) => {
    const params = new URL(route.request().url()).searchParams;
    const items = previewRows
      .filter((item) => !params.get("action") || item.action === params.get("action"))
      .filter((item) => !params.has("has_warnings") || item.warnings.length > 0);
    if (fixture.batch.committed_at !== null) {
      const changed = params.has("changed_since_preview");
      return route.fulfill({
        json: { items: committedRows.filter((item) => !changed || item.changed_since_preview), next_cursor: null },
      });
    }
    return route.fulfill({ json: { items, next_cursor: null } });
  });
  await page.route(`${one}/errors.csv`, (route) =>
    route.fulfill({ contentType: "text/csv; charset=utf-8", body: "﻿line,field,column,code,message\n" }),
  );
  await page.route(`${unit}/imports?*`, (route) =>
    route.fulfill({ json: { items: [fixture.batch], next_cursor: null } }),
  );
  await page.route(`${one}/commit`, async (route) => {
    fixture.commits.push(route.request().postDataJSON() as Schema["CommitImport"]);
    const answer = fixture.commitAnswers.shift() ?? "accepted";
    if (answer === "lost-before") return route.abort("connectionreset");
    if (answer === "other-running") {
      return route.fulfill({
        status: 409,
        contentType: "application/problem+json",
        json: {
          type: "urn:talvoro:problem:import-in-progress",
          title: "Conflict",
          status: 409,
          import_id: ids.otherBatch,
        },
      });
    }
    fixture.batch = {
      ...fixture.batch,
      status: "committing",
      committed_at: "2026-12-27T11:00:00Z",
      committed_by: ids.user,
      confirmation_version: 1,
      processed_rows: 3,
      available_actions: ["stop", "download_errors"],
    };
    if (answer === "lost-after") return route.abort("connectionreset");
    return route.fulfill({ status: 202, json: fixture.batch });
  });
  await page.route(`${one}/cancel`, (route) => {
    if (fixture.batch.status === "committing") {
      // A stop is only asked for: the batch ends after the current row.
      fixture.batch = { ...fixture.batch, available_actions: ["download_errors"] };
      return route.fulfill({ json: fixture.batch });
    }
    fixture.batch = { ...fixture.batch, status: "cancelled", available_actions: [] };
    return route.fulfill({ json: fixture.batch });
  });
  return fixture;
}
