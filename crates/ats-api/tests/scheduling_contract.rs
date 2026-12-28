//! The documented shape of the candidate booking page operations.

use ats_api::booking_page_contract as contract;
use ats_api::openapi;
use serde_json::{Value, json};

#[test]
fn the_six_booking_page_operations_are_served_and_public() {
    let document: Value = serde_json::to_value(openapi::document()).expect("a document");
    for (path, method) in [
        ("/v1/scheduling/current", "get"),
        ("/v1/scheduling/current/slots", "get"),
        ("/v1/scheduling/current/book", "post"),
        ("/v1/scheduling/current/reschedule", "post"),
        ("/v1/scheduling/current/cancel", "post"),
        ("/v1/scheduling/current/calendar.ics", "get"),
    ] {
        let operation = &document["paths"][path][method];
        assert!(operation.is_object(), "{method} {path}");
        assert!(operation["x-contract-only"].is_null(), "{method} {path}");
        assert_eq!(operation["security"], json!([{}]), "{method} {path}");
        assert!(operation["responses"]["401"].is_object(), "{method} {path}");
    }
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
