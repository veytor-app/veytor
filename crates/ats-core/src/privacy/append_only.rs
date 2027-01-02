//! Append-only tables (consent and privacy spec §4; ADR 0004 §3).
//!
//! Each table in [`APPEND_ONLY_TABLES`] accepts `INSERT` and `SELECT` only: a row trigger refuses
//! `UPDATE` and `DELETE` and a statement trigger refuses `TRUNCATE` (SQLSTATE `55000`), and the
//! migration that creates it revokes those privileges from every role but its owner. A role that
//! owns a table can still disable its triggers, so the API checks at startup which of these
//! tables its role could change ([`changeable_tables`]) and warns while there are any.

use sqlx::PgPool;

use crate::db::DbError;

/// The append-only tables, sorted. A schema test checks that each has both triggers, enabled.
pub const APPEND_ONLY_TABLES: [&str; 5] = [
    "ai_scoring_audit_logs",
    "audit_logs",
    "privacy_consents",
    "spam_cluster_reviews",
    "stage_transitions",
];

/// The SQLSTATE the append-only trigger raises: `object_not_in_prerequisite_state`.
pub const APPEND_ONLY_SQLSTATE: &str = "55000";

const CHANGEABLE: &str = "\
SELECT t.name
FROM unnest($1::text[]) AS t(name)
WHERE to_regclass(t.name) IS NOT NULL
  AND has_table_privilege(coalesce($2, current_user), to_regclass(t.name),
                          'UPDATE, DELETE, TRUNCATE')
ORDER BY t.name";

/// The append-only tables that `role` (the connected role when `None`) may update, delete from,
/// or truncate. Tables that do not exist yet (an unmigrated database) are left out. Holding the
/// privilege through `PUBLIC`, a role membership, or ownership counts.
pub async fn changeable_tables(pool: &PgPool, role: Option<&str>) -> Result<Vec<String>, DbError> {
    let tables: Vec<String> = APPEND_ONLY_TABLES.iter().map(|t| (*t).to_owned()).collect();
    Ok(sqlx::query_scalar(CHANGEABLE)
        .bind(&tables)
        .bind(role)
        .fetch_all(pool)
        .await?)
}
