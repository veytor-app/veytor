//! The candidate booking page operations: all but the state are published for fixture-backed
//! clients before they are served.

use ats_api::booking_page_contract as contract;
use ats_api::openapi;
use serde_json::{Value, json};

#[test]
fn booking_page_operations_are_documented_without_being_served() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    for (path, method) in [
        ("/v1/scheduling/current/slots", "get"),
        ("/v1/scheduling/current/book", "post"),
        ("/v1/scheduling/current/reschedule", "post"),
        ("/v1/scheduling/current/cancel", "post"),
        ("/v1/scheduling/current/calendar.ics", "get"),
    ] {
        let operation = &doc["paths"][path][method];
        assert!(operation["responses"]["200"].is_object(), "{method} {path}");
        assert!(operation["responses"]["401"].is_object(), "{method} {path}");
        assert_eq!(operation["x-contract-only"], true, "{method} {path}");
        assert!(served["paths"][path][method].is_null(), "{method} {path}");
    }
}

#[test]
fn the_booking_state_is_served_and_no_longer_a_preview() {
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let operation = &served["paths"]["/v1/scheduling/current"]["get"];
    assert!(operation["responses"]["401"].is_object());
    assert!(operation["x-contract-only"].is_null());
}

#[test]
fn candidate_bodies_reject_unknown_members() {
    let book = json!({
        "starts_at": "2026-03-10T14:00:00Z",
        "time_zone": "America/Sao_Paulo",
        "reminder_channel": "email",
        "interviewer_user_id": "x"
    });
    assert!(serde_json::from_value::<contract::BookSchedulingSlot>(book).is_err());
    let change = json!({ "booking_id": "00000000-0000-4000-8000-000000000001", "reason": "x" });
    assert!(serde_json::from_value::<contract::ChangeSchedulingBooking>(change).is_err());
}
