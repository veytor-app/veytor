//! The consent ledger and the compliance audit trail (consent and privacy spec §4, §5.3, §5.5,
//! §7.7; ADR 0004 §1, §3).
//!
//! - [`consents`]: the closed values of a consent ledger row and the rule that turns a pair's
//!   latest row into its state (active, withdrawn, expired, or none).
//! - [`audit`]: the actions, actors, subjects, and typed details of the compliance audit trail.
//! - [`append_only`]: the append-only tables and the startup check of the API role's privileges.
//! - [`guard`]: the consent guard, its proof and ticket (§7.2).
//! - [`ai_inputs`]: reading candidate data for AI, under a proof.
//! - [`ai_audit`]: the hash-chained AI audit log, its payloads, the commit of an AI result, and
//!   chain verification (§5.4, §7.2, §7.7).
//! - [`registry`]: the candidate data providers and the export (§7.5, §7.6).
//! - [`erasure`]: right-to-erasure anonymization, with legal holds and the object outbox (§7.6).
//! - [`sweep`] and [`jobs`]: the retention sweeper and the privacy jobs (§7.8).
//! - [`reports`]: the data of the compliance export packs (§7.9).
//!
//! Neither table holds personal data: rows carry IDs, closed-set values, timestamps, hashes, and
//! values Veytor generates (a Message-ID, a request ID). The repository functions that read and
//! write them are [`crate::repo::privacy_consents`] and [`crate::repo::audit_logs`].

pub mod ai_audit;
pub mod ai_inputs;
pub mod append_only;
pub mod audit;
pub mod consents;
pub mod erasure;
pub mod export;
pub mod guard;
pub mod jobs;
pub mod key_notices;
pub mod notice;
pub mod notice_minimums;
pub mod registry;
pub mod reports;
pub mod requests;
pub mod sweep;

/// The authenticated recipient of a candidate export. Providers which carry blinded content
/// resolve visibility from this credential; other providers ignore the audience.
pub enum ExportAudience {
    Candidate(crate::portal::PortalPrincipal),
    Staff(crate::auth::sessions::StaffPrincipal),
}
