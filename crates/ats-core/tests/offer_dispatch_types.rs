//! The closed values and stored JSON of the offer dispatch tables.

use ats_core::offers::dispatch::{EmailKind, EmailRecipient};
use serde_json::{from_value, json, to_value};

#[test]
fn a_recipient_is_the_candidate_or_one_user_and_nothing_else() {
    let user = "00000000-0000-4000-8000-000000000001";
    for stored in [
        json!({ "kind": "candidate" }),
        json!({ "kind": "user", "id": user }),
    ] {
        let recipient: EmailRecipient = from_value(stored.clone()).unwrap();
        assert_eq!(to_value(recipient).unwrap(), stored);
    }
    for refused in [
        json!({ "kind": "candidate", "address": "a@example.test" }),
        json!({ "kind": "user", "id": user, "address": "a@example.test" }),
        json!({ "kind": "user" }),
    ] {
        assert!(
            from_value::<EmailRecipient>(refused.clone()).is_err(),
            "{refused}"
        );
    }
}

#[test]
fn only_the_approval_request_and_the_answer_notice_go_to_users() {
    let for_users: Vec<_> = EmailKind::ALL
        .iter()
        .filter(|kind| !kind.is_for_candidate())
        .map(|kind| kind.as_str())
        .collect();
    assert_eq!(for_users, ["approval_request", "offer_answered"]);
}
