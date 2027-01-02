use super::*;
use ats_core::{ids::OutreachStepId, outreach::WhatsAppTemplate};
use uuid::Uuid;

fn step(channel: Channel, id: u128) -> Step {
    Step {
        id: OutreachStepId::from_uuid(Uuid::from_u128(id)),
        channel,
        wait_days: 0,
        subject: None,
        body: Some("Hello {first_name}".into()),
        whatsapp_template: None,
    }
}

fn inputs(steps: &[Step]) -> Inputs<'_> {
    let country = CountryCode::parse("US").unwrap();
    Inputs {
        steps,
        facts: Facts {
            full_name: "Ada Example",
            ..Default::default()
        },
        now: "2027-01-04T15:23:45.123456Z".parse().unwrap(),
        country,
        calendar: CountryPackRegistry::business_calendar(country),
        profile_zone: None,
        request_zone: None,
        candidate_stop: false,
        email: Address {
            present: true,
            ..Default::default()
        },
        phone: Address {
            present: true,
            ..Default::default()
        },
        sms: PhoneChannel {
            account_active: true,
            suppressed: false,
        },
        whatsapp: PhoneChannel {
            account_active: true,
            suppressed: false,
        },
    }
}

#[test]
fn email_only_schedules_from_now_in_the_country_default() {
    let steps = [step(Channel::Email, 1)];
    let (check, send_at) = evaluate(&inputs(&steps))
        .unwrap()
        .into_enrollment()
        .unwrap();
    assert_eq!(check.recipient_timezone, "America/New_York");
    assert_eq!(check.recipient_country, "US");
    assert!(check.recipient.available && check.email.unwrap().available);
    assert!(check.phone.is_none());
    assert_eq!(
        check.first_send_at.as_deref(),
        Some("2027-01-04T15:23:45.123456Z")
    );
    assert_eq!(send_at, inputs(&steps).now);
}

fn rejected(input: &Inputs<'_>) -> EnrollmentCheck {
    let error = evaluate(input).unwrap().into_enrollment().unwrap_err();
    assert_eq!(error.status(), 409);
    let ApiError::OutreachRecipientUnavailable { check } = error else {
        panic!("expected recipient unavailable")
    };
    assert!(check.first_send_at.is_none());
    *check
}

#[test]
fn phone_only_accepts_no_email_and_checks_both_channels() {
    let steps = [step(Channel::Sms, 1), step(Channel::Whatsapp, 2)];
    let mut input = inputs(&steps);
    input.email.present = false;
    let (check, _) = evaluate(&input).unwrap().into_enrollment().unwrap();
    assert!(check.email.is_none());
    assert!(check.phone.unwrap().available);

    for channel in [Channel::Sms, Channel::Whatsapp] {
        let mut suppressed = inputs(&steps);
        suppressed.email.present = false;
        if channel == Channel::Sms {
            suppressed.sms.suppressed = true;
        } else {
            suppressed.whatsapp.suppressed = true;
        }
        let check = rejected(&suppressed);
        assert!(matches!(
            check.phone.unwrap().reason,
            Some(ChannelReason::Suppressed)
        ));
        let mut blocked = inputs(&steps);
        blocked.email.present = false;
        let selected = if channel == Channel::Sms {
            &mut blocked.sms
        } else {
            &mut blocked.whatsapp
        };
        selected.account_active = false;
        let check = rejected(&blocked);
        assert!(matches!(
            check.phone.unwrap().reason,
            Some(ChannelReason::NoChannelAccount)
        ));
    }
    input.phone.present = false;
    assert!(matches!(
        rejected(&input).phone.unwrap().reason,
        Some(ChannelReason::NoAddress)
    ));
}

#[test]
fn only_used_channels_require_accounts_and_unsuppressed_addresses() {
    for channel in [Channel::Sms, Channel::Whatsapp] {
        let steps = [step(channel, 1)];
        let mut input = inputs(&steps);
        let unused = if channel == Channel::Sms {
            &mut input.whatsapp
        } else {
            &mut input.sms
        };
        unused.account_active = false;
        unused.suppressed = true;
        assert!(evaluate(&input).unwrap().into_enrollment().is_ok());
    }
}

#[test]
fn mixed_steps_report_both_visible_reasons_and_prefer_a_conflict_to_missing_facts() {
    let mut steps = [step(Channel::Email, 1), step(Channel::Sms, 2)];
    steps[0].subject = Some("{headline}".into());
    let mut input = inputs(&steps);
    input.email.present = false;
    input.phone.ownership = Ownership::Visible;
    let check = rejected(&input);
    assert!(check.recipient.available);
    assert!(matches!(
        check.email.unwrap().reason,
        Some(ChannelReason::NoAddress)
    ));
    assert!(matches!(
        check.phone.unwrap().reason,
        Some(ChannelReason::EnrolledElsewhere)
    ));
    assert_eq!(check.missing_facts[0].placeholder, "headline");
}

#[test]
fn visible_stops_win_even_on_unused_addresses() {
    let steps = [step(Channel::Email, 1)];
    let mut input = inputs(&steps);
    input.phone.visible_stop = true;
    let expected = serde_json::to_vec(&rejected(&input)).unwrap();
    assert!(matches!(
        rejected(&input).recipient.reason,
        Some(RecipientReason::OptedOut)
    ));
    input.email.hidden_stop = true;
    input.phone.ownership = Ownership::Hidden;
    assert_eq!(serde_json::to_vec(&rejected(&input)).unwrap(), expected);
    input.phone.visible_stop = false;
    input.candidate_stop = true;
    assert_eq!(serde_json::to_vec(&rejected(&input)).unwrap(), expected);
}

#[test]
fn missing_facts_preserve_step_ids_and_placeholder_order_across_templates() {
    let mut steps = [step(Channel::Email, 1), step(Channel::Whatsapp, 2)];
    steps[0].subject = Some("{headline} {skill|your work}".into());
    steps[0].body = Some("{current_company}".into());
    steps[1].body = None;
    steps[1].whatsapp_template = Some(WhatsAppTemplate {
        name: "intro".into(),
        language: "en-US".into(),
        parameters: vec!["{current_title}".into()],
    });
    let input = inputs(&steps);
    let check = evaluate(&input).unwrap().into_check();
    assert!(check.first_send_at.is_none());
    let error = evaluate(&input).unwrap().into_enrollment().unwrap_err();
    assert_eq!(error.status(), 422);
    let ApiError::OutreachMissingFact { missing_facts } = error else {
        panic!("expected missing facts")
    };
    assert_eq!(
        serde_json::to_vec(&missing_facts).unwrap(),
        serde_json::to_vec(&check.missing_facts).unwrap()
    );
    assert_eq!(
        missing_facts
            .iter()
            .map(|f| (f.step_id, f.placeholder.as_str()))
            .collect::<Vec<_>>(),
        [
            (steps[0].id, "headline"),
            (steps[0].id, "current_company"),
            (steps[1].id, "current_title")
        ]
    );
}

#[test]
fn profile_precedes_request_and_weekend_crosses_both_dst_changes() {
    let steps = [step(Channel::Email, 1)];
    let mut input = inputs(&steps);
    let berlin = zone("Europe/Berlin").unwrap();
    let london = zone("Europe/London").unwrap();
    input.request_zone = Some(&berlin);
    input.now = "2027-03-26T17:00:00Z".parse().unwrap();
    let check = evaluate(&input).unwrap().into_check();
    assert_eq!(check.recipient_timezone, "Europe/Berlin");
    assert_eq!(check.first_send_at.as_deref(), Some("2027-03-29T07:00:00Z"));
    input.profile_zone = Some(&london);
    input.now = "2027-10-31T01:30:00Z".parse().unwrap();
    let check = evaluate(&input).unwrap().into_check();
    assert_eq!(check.recipient_timezone, "Europe/London");
    assert_eq!(check.first_send_at.as_deref(), Some("2027-11-01T09:00:00Z"));
}

async fn wire_answers(input: &Inputs<'_>) -> (Vec<u8>, Vec<u8>) {
    use axum::{body::to_bytes, response::IntoResponse};

    let check = evaluate(input).unwrap().into_check();
    assert!(matches!(
        check.recipient.reason,
        Some(RecipientReason::Unavailable)
    ));
    assert!(check.first_send_at.is_none());
    let error = evaluate(input).unwrap().into_enrollment().unwrap_err();
    assert_eq!(error.status(), 409);
    let body = to_bytes(error.into_response().into_body(), 4096)
        .await
        .unwrap();
    (serde_json::to_vec(&check).unwrap(), body.to_vec())
}

#[tokio::test]
async fn hidden_causes_have_identical_check_and_conflict_bytes() {
    for channels in [
        vec![Channel::Email],
        vec![Channel::Sms],
        vec![Channel::Email, Channel::Sms],
    ] {
        let steps = channels
            .into_iter()
            .map(|channel| step(channel, 1))
            .collect::<Vec<_>>();
        let mut input = inputs(&steps);
        let before = evaluate(&input).unwrap().into_check();
        input.email.hidden_stop = true;
        let expected = wire_answers(&input).await;
        let mut changed = serde_json::to_value(before).unwrap();
        changed["recipient"] = serde_json::json!({"available": false, "reason": "unavailable"});
        changed["first_send_at"] = serde_json::Value::Null;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&expected.0).unwrap(),
            changed
        );

        input.email.hidden_stop = false;
        input.phone.hidden_stop = true;
        assert_eq!(wire_answers(&input).await, expected);
        input.phone.hidden_stop = false;
        input.phone.ownership = Ownership::Hidden;
        assert_eq!(wire_answers(&input).await, expected);
        input.phone.ownership = Ownership::Free;
        input.email.ownership = Ownership::Hidden;
        assert_eq!(wire_answers(&input).await, expected);
    }
}

proptest::proptest! {
    #[test]
    fn hidden_state_changes_only_recipient_and_first_send(
        channels in 1u8..8,
        hidden in 1u8..16,
        visible in 0u8..8,
        suppressed in proptest::bool::ANY,
        active in proptest::bool::ANY,
    ) {
        let steps = [Channel::Email, Channel::Sms, Channel::Whatsapp].into_iter()
            .enumerate().filter(|(index, _)| channels & (1 << index) != 0)
            .map(|(index, channel)| step(channel, index as u128 + 1)).collect::<Vec<_>>();
        let mut input = inputs(&steps);
        input.candidate_stop = visible & 1 != 0;
        input.email.visible_stop = visible & 2 != 0;
        input.phone.visible_stop = visible & 4 != 0;
        input.sms.suppressed = suppressed;
        input.whatsapp.account_active = active;
        let mut expected = serde_json::to_value(evaluate(&input).unwrap().into_check()).unwrap();
        if visible == 0 {
            expected["recipient"] = serde_json::json!({"available": false, "reason": "unavailable"});
            expected["first_send_at"] = serde_json::Value::Null;
        }
        input.email.hidden_stop = hidden & 1 != 0;
        input.phone.hidden_stop = hidden & 2 != 0;
        if hidden & 4 != 0 {
            input.email.ownership = Ownership::Hidden;
        }
        if hidden & 8 != 0 {
            input.phone.ownership = Ownership::Hidden;
        }
        let actual = serde_json::to_value(evaluate(&input).unwrap().into_check()).unwrap();
        proptest::prop_assert_eq!(actual, expected);
    }
}

#[test]
fn unused_visible_ownership_and_phone_restrictions_leave_email_eligible() {
    let steps = [step(Channel::Email, 1)];
    let mut input = inputs(&steps);
    input.phone.ownership = Ownership::Visible;
    input.sms.suppressed = true;
    input.whatsapp.account_active = false;
    let (check, _) = evaluate(&input).unwrap().into_enrollment().unwrap();
    assert!(check.phone.is_none());
    input.email.ownership = Ownership::Visible;
    assert!(matches!(
        rejected(&input).email.unwrap().reason,
        Some(ChannelReason::EnrolledElsewhere)
    ));
}

#[test]
fn email_without_an_address_is_unavailable_even_with_a_phone() {
    let steps = [step(Channel::Email, 1)];
    let mut input = inputs(&steps);
    input.email.present = false;
    let check = rejected(&input);
    assert!(matches!(
        check.email.unwrap().reason,
        Some(ChannelReason::NoAddress)
    ));
    assert!(check.phone.is_none());
}

#[test]
fn first_send_respects_closing_time_and_the_recipient_calendar() {
    let steps = [step(Channel::Email, 1)];
    let mut input = inputs(&steps);
    input.now = "2026-07-02T21:00:00Z".parse().unwrap();
    let (check, _) = evaluate(&input).unwrap().into_enrollment().unwrap();
    assert_eq!(check.first_send_at.as_deref(), Some("2026-07-06T13:00:00Z"));
}

#[test]
fn invalid_stored_templates_fail_closed() {
    let mut steps = [step(Channel::Email, 1)];
    steps[0].subject = Some("{unknown}".into());
    assert!(matches!(evaluate(&inputs(&[])), Err(ApiError::Internal(_))));
    assert!(matches!(
        evaluate(&inputs(&steps)),
        Err(ApiError::Internal(_))
    ));
}
