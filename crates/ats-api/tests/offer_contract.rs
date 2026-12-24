//! Offer sending and candidate offer page operations, published for fixture-backed clients
//! before they are served.

use ats_api::offer_contract as contract;
use ats_api::openapi;
use ats_core::offers::dispatch;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

#[test]
fn offer_dispatch_operations_are_documented_without_being_served() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let offer = "/v1/business-units/{business_unit_id}/offers/{offer_id}";
    for (path, method, status) in [
        (format!("{offer}/send"), "post", "200"),
        (format!("{offer}/resend"), "post", "200"),
        (format!("{offer}/share"), "post", "200"),
        ("/v1/offers/current".to_owned(), "get", "200"),
        ("/v1/offers/current/accept".to_owned(), "post", "200"),
        ("/v1/offers/current/decline".to_owned(), "post", "200"),
        ("/v1/offers/current/proof".to_owned(), "get", "200"),
        ("/v1/offers/current/proof/request".to_owned(), "post", "202"),
        ("/v1/offers/current/proof/verify".to_owned(), "post", "200"),
    ] {
        let operation = &doc["paths"][&path][method];
        assert!(
            operation["responses"][status].is_object(),
            "{method} {path}"
        );
        assert_eq!(operation["x-contract-only"], true, "{method} {path}");
        assert!(served["paths"][&path][method].is_null(), "{method} {path}");
    }
    for schema in [
        "OfferState",
        "ExpiredOfferState",
        "OfferProofPrompt",
        "OfferDelivery",
        "OfferLinkDelivery",
        "OfferCodeRequestOutcome",
    ] {
        assert!(doc["components"]["schemas"][schema].is_object(), "{schema}");
    }
    // The served offer response gains nothing until a handler fills it.
    let properties = &doc["components"]["schemas"]["Offer"]["properties"];
    assert!(properties["link_delivery"].is_null() && properties["deliveries"].is_null());
}

/// Every stored name reads as a name of the contract, and writes back unchanged.
fn same_names<T: DeserializeOwned + serde::Serialize>(
    stored: impl IntoIterator<Item = &'static str>,
) {
    for name in stored {
        let wire: T = serde_json::from_value(json!(name)).expect(name);
        assert_eq!(serde_json::to_value(wire).unwrap(), name);
    }
}

#[test]
fn contract_names_are_the_stored_names() {
    macro_rules! check {
        ($($wire:ident = $stored:ident,)*) => {$(
            same_names::<contract::$wire>(
                dispatch::$stored::ALL.iter().map(|value| value.as_str()),
            );
        )*};
    }
    check! {
        OfferLinkDelivery = LinkDelivery,
        OfferDeliveryStatus = EmailStatus,
        OfferDeliverySkipReason = SkipReason,
        OfferCodeRequestOutcome = CodeRequestOutcome,
        OfferDeclineReason = DeclineReason,
    }
    same_names::<contract::OfferDeliveryKind>(
        dispatch::EmailKind::ALL
            .iter()
            .filter(|kind| kind.is_for_candidate())
            .map(|kind| kind.as_str()),
    );
}

#[test]
fn an_expired_offer_reads_as_its_own_state() {
    let expired = json!({
        "organization_name": "Example Co",
        "language": "en-US",
        "expired": true,
        "expires_at": "2026-01-08T09:00:00Z",
        "notice": { "privacy_portal_url": "https://example.test/privacy" }
    });
    let current: contract::CurrentOffer = serde_json::from_value(expired.clone()).unwrap();
    assert!(matches!(current, contract::CurrentOffer::Expired(_)));
    assert_eq!(serde_json::to_value(current).unwrap(), expired);
}

#[test]
fn candidate_and_staff_bodies_reject_unknown_members() {
    let decline = json!({ "reason": "personal", "offer_id": "x" });
    assert!(serde_json::from_value::<contract::DeclineOfferRequest>(decline).is_err());
    let share = json!({ "contact": "email" });
    assert!(serde_json::from_value::<contract::ShareOfferRequest>(share).is_err());
}
