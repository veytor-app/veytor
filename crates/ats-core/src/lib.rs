//! Veytor Community Edition core domain crate (AGPL-3.0).

pub mod ai;
pub mod analytics;
pub mod assessments;
pub mod auth;
pub mod business_units;
pub mod calibration;
pub mod candidates;
pub mod career_site;
pub mod config;
pub mod config_version;
pub mod country_packs;
pub mod cursor;
pub mod db;
pub mod email;
pub mod extensions;
pub mod fast_apply;
pub mod fit;
pub mod gate_proposals;
pub mod geo;
pub mod identity;
pub mod ids;
pub mod imports;
pub mod interviews;
pub mod ip;
pub mod jobs;
pub mod llm_credentials;
pub mod messaging;
pub mod offers;
pub mod organizations;
pub mod outreach;
pub mod pipeline;
pub mod portal;
pub mod privacy;
pub mod public_pages;
pub mod queue;
pub mod referrals;
pub mod repo;
pub mod resumes;
pub mod safe_cause;
pub mod scheduling;
pub mod scorecards;
pub mod secret;
pub mod secrets;
pub mod spam;
pub mod storage;
pub mod talent;
pub mod tenancy;
#[cfg(feature = "test-support")]
pub mod testing;
pub mod webhooks;

pub fn edition_name() -> &'static str {
    "Veytor Community Edition"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_community_edition_name() {
        assert_eq!(edition_name(), "Veytor Community Edition");
    }
}
