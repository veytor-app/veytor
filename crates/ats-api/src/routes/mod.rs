//! Versioned API routes (`/v1/...`).

pub mod ai_audit_logs;
pub mod api_keys;
pub mod audit_logs;
pub mod auth;
pub mod business_units;
pub mod candidate_exports;
pub mod candidates;
pub mod compliance_exports;
pub mod countries;
pub mod erasure;
pub mod files;
pub mod invitations;
pub mod job_workflow;
pub mod jobs;
pub mod llm_credentials;
pub(crate) mod masking;
pub mod organization;
pub mod password_reset;
pub(crate) mod patch;
pub mod pipeline;
pub mod portal;
pub mod privacy_requests;
pub mod public_jobs;
pub mod roles;
pub mod team;
pub mod users;
