//! The stored JSON of the resume parsing and matching tables.

use ats_core::fit::{CriterionDetail, MatchSettings};
use ats_core::resumes::{
    AuthenticityWarning, HiddenTextLimit, PageSpan, ParsedProfile, WarningCode,
};
use serde_json::{from_value, json, to_value};

#[test]
fn optional_members_have_defaults() {
    let warning: AuthenticityWarning =
        from_value(json!({ "code": "hidden_text", "page": 1 })).unwrap();
    assert!(warning.code == WarningCode::HiddenText && warning.limits.is_empty());
    assert!(warning.start.is_none() && warning.excerpt.is_none());

    let profile: ParsedProfile = from_value(json!({ "version": 1 })).unwrap();
    assert!(profile.skills.is_empty() && profile.location.city.is_none());
}

#[test]
fn unknown_members_are_rejected() {
    let span = json!({ "page": 1, "start": 0, "end": 1, "text": "x" });
    assert!(from_value::<PageSpan>(span).is_err());
    let profile = json!({ "version": 1, "email": "a@example.test" });
    assert!(from_value::<ParsedProfile>(profile).is_err());
    let detail = json!({
        "criterion_id": "00000000-0000-4000-8000-000000000001",
        "similarity": 0, "recency_factor": 0, "skill_name": "x"
    });
    assert!(from_value::<CriterionDetail>(detail).is_err());
}

#[test]
fn every_limit_is_stored_under_its_spec_name() {
    for limit in HiddenTextLimit::ALL {
        assert_eq!(to_value(limit).unwrap(), limit.as_str());
    }
    assert_eq!(HiddenTextLimit::ALL.len(), 16);
}

#[test]
fn a_job_defaults_to_the_spec_match_settings() {
    assert_eq!(
        to_value(MatchSettings::default()).unwrap(),
        json!({
            "weights": { "overall_skill": 40, "recent_skill": 40, "seniority": 20 },
            "recency_window_months": 36,
            "seniority_level": null
        })
    );
}
