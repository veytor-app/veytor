use proptest::prelude::*;

use super::*;
use crate::candidates::identity::DigestKeys;
use crate::ids::OrganizationId;

fn digest(email: &str) -> Digest {
    let keys = DigestKeys::parse_for_tests("dGFsdm9yby10ZXN0LWlkZW50aXR5LWRpZ2VzdC1rZXk=").unwrap();
    keys.proof_key_digest(
        OrganizationId::from_uuid(Uuid::nil()),
        ProofKind::Email,
        email,
    )
}

fn at(day: i64) -> Timestamp {
    "2026-12-01T10:00:00Z"
        .parse::<Timestamp>()
        .unwrap()
        .checked_add(SignedDuration::from_hours(day * 24))
        .unwrap()
}

fn created(email: Option<&str>, phone: bool) -> (NoticeState, Vec<Effect>) {
    NoticeState::on_created(at(0), email.map(digest), phone, Uuid::new_v4())
}

/// A notice the provider accepted at day 1 for `email`.
fn sent(email: &str) -> NoticeState {
    NoticeState {
        status: Some(NoticeStatus::Sent),
        outcome: Some(NoticeOutcome::Email),
        due_at: Some(at(30)),
        at: Some(at(1)),
        address: Some(("email".to_owned(), digest(email))),
        ..NoticeState::default()
    }
}

#[test]
fn creation_with_an_email_stores_an_attempt_and_reads_pending() {
    let (state, effects) = created(Some("ana@example.com"), false);
    assert_eq!(state.status, Some(NoticeStatus::Pending));
    assert_eq!(state.due_at, Some(at(30)));
    let attempt = state.attempt.expect("an attempt");
    assert_eq!(attempt.digest, digest("ana@example.com"));
    assert_eq!(effects, vec![Effect::Dispatch(attempt.id)]);
    assert!(
        state.address.is_none(),
        "no covered address before the provider accepts"
    );
}

#[test]
fn creation_without_an_email_is_undelivered_with_its_reason() {
    let (none, effects) = created(None, false);
    assert_eq!(none.status, Some(NoticeStatus::Undelivered));
    assert_eq!(none.outcome, Some(NoticeOutcome::NoAddress));
    assert_eq!(effects, vec![Effect::Undelivered(Undelivered::NoAddress)]);
    let (phone, effects) = created(None, true);
    assert_eq!(phone.outcome, Some(NoticeOutcome::ChannelUnavailable));
    assert_eq!(
        effects,
        vec![Effect::Undelivered(Undelivered::ChannelUnavailable)]
    );
    assert_eq!(phone.due_at, Some(at(30)));
}

#[test]
fn adding_an_email_to_an_undelivered_notice_sends_it_once() {
    let (state, _) = created(None, false);
    let new = digest("ana@example.com");
    let (next, effects) = state.after_change(at(2), None, Some(&new), false, Uuid::new_v4());
    assert_eq!(next.status, Some(NoticeStatus::Pending));
    assert_eq!(next.due_at, Some(at(30)));
    assert!(matches!(effects.as_slice(), [Effect::Dispatch(_)]));
    // The same email again changes nothing.
    let (again, effects) = next.after_change(at(3), Some(&new), Some(&new), false, Uuid::new_v4());
    assert_eq!(again, next);
    assert!(effects.is_empty());
}

#[test]
fn a_correction_of_the_covered_email_reopens_the_notice_and_keeps_the_deadline() {
    let old = digest("old@example.com");
    let new = digest("new@example.com");
    let (next, effects) =
        sent("old@example.com").after_change(at(40), Some(&old), Some(&new), false, Uuid::new_v4());
    assert_eq!(next.status, Some(NoticeStatus::Pending));
    assert_eq!(next.reopened_at, Some(at(40)));
    assert_eq!(next.due_at, Some(at(30)), "the original deadline stands");
    assert!(next.address.is_none() && next.at.is_none());
    assert_eq!(next.attempt.as_ref().map(|a| &a.digest), Some(&new));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Reopened(ContactKey::Email), Effect::Dispatch(_)]
    ));
    // Read on day 40, a notice sent on day 1 is overdue at once, and stays so.
    assert!(next.is_overdue(at(40)));
    assert!(next.is_overdue(at(45)));
}

#[test]
fn clearing_the_only_email_of_a_sent_notice_leaves_it_undelivered() {
    let old = digest("old@example.com");
    let (next, effects) =
        sent("old@example.com").after_change(at(5), Some(&old), None, false, Uuid::new_v4());
    assert_eq!(next.status, Some(NoticeStatus::Undelivered));
    assert_eq!(next.outcome, Some(NoticeOutcome::NoAddress));
    assert_eq!(next.reopened_at, None);
    assert!(next.attempt.is_none() && next.address.is_none());
    assert_eq!(
        effects,
        vec![
            Effect::Reopened(ContactKey::Email),
            Effect::Undelivered(Undelivered::NoAddress)
        ]
    );
}

#[test]
fn a_case_change_a_new_phone_and_a_recorded_notice_send_nothing() {
    let same = digest("ana@example.com");
    // A change of case normalizes to the same address: the digests are equal.
    let (state, effects) = sent("ana@example.com").after_change(
        at(5),
        Some(&same),
        Some(&same),
        false,
        Uuid::new_v4(),
    );
    assert_eq!(state, sent("ana@example.com"));
    assert!(effects.is_empty());
    // Adding a phone, with the email unchanged.
    let (state, effects) =
        sent("ana@example.com").after_change(at(5), Some(&same), Some(&same), true, Uuid::new_v4());
    assert_eq!(state, sent("ana@example.com"));
    assert!(effects.is_empty());
    // A correction of a notice staff recorded.
    let recorded = NoticeState {
        status: Some(NoticeStatus::Recorded),
        outcome: Some(NoticeOutcome::PhoneCall),
        due_at: Some(at(30)),
        at: Some(at(2)),
        ..NoticeState::default()
    };
    let other = digest("other@example.com");
    let (state, effects) =
        recorded.after_change(at(5), Some(&same), Some(&other), false, Uuid::new_v4());
    assert_eq!(state, recorded);
    assert!(effects.is_empty());
}

#[test]
fn a_correction_before_the_provider_accepts_replaces_the_attempt() {
    let (first, _) = created(Some("typo@example.com"), false);
    let first_attempt = first.attempt.clone().unwrap();
    let fixed = digest("fixed@example.com");
    let (next, effects) = first.after_change(
        at(0),
        Some(&digest("typo@example.com")),
        Some(&fixed),
        false,
        Uuid::new_v4(),
    );
    let attempt = next.attempt.clone().unwrap();
    assert_ne!(
        attempt.id, first_attempt.id,
        "a second correction makes a new attempt"
    );
    assert_eq!(attempt.digest, fixed);
    // Nothing was `sent`, so nothing is reopened.
    assert!(matches!(effects.as_slice(), [Effect::Dispatch(id)] if *id == attempt.id));
    assert_eq!(next.reopened_at, None);
}

/// Clearing the email of a pending first attempt, with a phone on record, writes the undelivered
/// outcome in the same change (the attempt cannot go on).
#[test]
fn clearing_the_email_of_a_pending_attempt_with_a_phone_on_record_selects_the_channel() {
    let (first, _) = created(Some("ana@example.com"), true);
    let (next, effects) = first.after_change(
        at(0),
        Some(&digest("ana@example.com")),
        None,
        true,
        Uuid::new_v4(),
    );
    assert_eq!(next.status, Some(NoticeStatus::Undelivered));
    assert_eq!(next.outcome, Some(NoticeOutcome::ChannelUnavailable));
    assert!(next.attempt.is_none() && next.claim.is_none());
    assert_eq!(
        effects,
        vec![Effect::Undelivered(Undelivered::ChannelUnavailable)]
    );
}

#[test]
fn a_claimed_attempt_that_is_replaced_loses_its_claim() {
    let (mut claimed, _) = created(Some("typo@example.com"), false);
    claimed.claim = Some(Claim {
        id: Uuid::new_v4(),
        at: at(0),
    });
    let (next, _) = claimed.after_change(
        at(0),
        Some(&digest("typo@example.com")),
        Some(&digest("fixed@example.com")),
        false,
        Uuid::new_v4(),
    );
    assert!(
        next.claim.is_none(),
        "a late completion of the old claim writes nothing"
    );
}

#[test]
fn only_a_notice_that_is_still_owed_can_be_overdue() {
    let owed = [
        (NoticeStatus::Pending, true),
        (NoticeStatus::Ambiguous, true),
        (NoticeStatus::Undelivered, true),
        (NoticeStatus::Sent, false),
        (NoticeStatus::Recorded, false),
    ];
    for (status, overdue) in owed {
        let state = NoticeState {
            status: Some(status),
            due_at: Some(at(30)),
            ..NoticeState::default()
        };
        assert_eq!(state.is_overdue(at(31)), overdue, "{status:?}");
        assert!(!state.is_overdue(at(29)), "{status:?} before the deadline");
    }
    assert!(
        !NoticeState::default().is_overdue(at(400)),
        "a candidate who was never owed one"
    );
}

#[derive(Debug, Clone)]
enum Step {
    Email(Option<u8>),
    Phone(bool),
    Accept,
    Record,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        prop::option::of(0u8..3).prop_map(Step::Email),
        any::<bool>().prop_map(Step::Phone),
        Just(Step::Accept),
        Just(Step::Record),
    ]
}

/// The shape the table enforces, which no sequence of changes may break.
fn assert_shape(state: &NoticeState) -> Result<(), TestCaseError> {
    let Some(status) = state.status else {
        prop_assert_eq!(state, &NoticeState::default());
        return Ok(());
    };
    prop_assert_eq!(
        status == NoticeStatus::Sent,
        state.address.is_some(),
        "{:?}",
        state
    );
    if state.attempt.is_some() {
        prop_assert!(
            matches!(status, NoticeStatus::Pending | NoticeStatus::Ambiguous),
            "{:?}",
            state
        );
    }
    if state.claim.is_some() {
        prop_assert!(state.attempt.is_some(), "{:?}", state);
    }
    if status == NoticeStatus::Undelivered {
        prop_assert!(
            matches!(
                state.outcome,
                Some(NoticeOutcome::NoAddress | NoticeOutcome::ChannelUnavailable)
            ),
            "{:?}",
            state
        );
    }
    Ok(())
}

proptest! {
    /// Any sequence of email and phone changes, acceptances, and staff records keeps the notice in
    /// a shape the table accepts, never moves the deadline, and never leaves a sent notice
    /// without the digest of an address the candidate held.
    #[test]
    fn no_sequence_of_changes_breaks_the_notice(
        start in prop::option::of(0u8..3),
        steps in prop::collection::vec(step(), 0..24),
    ) {
        let emails = ["a@example.com", "b@example.com", "c@example.com"];
        let mut email = start.map(|n| emails[usize::from(n)]);
        let mut phone = false;
        let (mut state, _) = NoticeState::on_created(at(0), email.map(digest), phone, Uuid::new_v4());
        let deadline = state.due_at;
        assert_shape(&state)?;
        for (n, step) in steps.into_iter().enumerate() {
            let now = at(n as i64);
            match step {
                Step::Email(next) => {
                    let next = next.map(|n| emails[usize::from(n)]);
                    let (after, _) = state.after_change(
                        now,
                        email.map(digest).as_ref(),
                        next.map(digest).as_ref(),
                        phone,
                        Uuid::new_v4(),
                    );
                    state = after;
                    email = next;
                }
                Step::Phone(has) => {
                    // A phone changes nothing about the email channel.
                    let (after, effects) = state.after_change(
                        now,
                        email.map(digest).as_ref(),
                        email.map(digest).as_ref(),
                        has,
                        Uuid::new_v4(),
                    );
                    if state.status != Some(NoticeStatus::Undelivered) {
                        prop_assert_eq!(&after, &state);
                        prop_assert!(effects.is_empty());
                    }
                    state = after;
                    phone = has;
                }
                Step::Accept => {
                    // The provider accepts the current attempt, if the candidate still holds the
                    // email it is for.
                    if let (Some(attempt), Some(held)) = (state.attempt.clone(), email) {
                        if state.status == Some(NoticeStatus::Pending) && attempt.digest == digest(held) {
                            state.status = Some(NoticeStatus::Sent);
                            state.outcome = Some(NoticeOutcome::Email);
                            state.address = Some(("email".to_owned(), attempt.digest));
                            state.attempt = None;
                            state.claim = None;
                            state.reopened_at = None;
                            state.at = Some(now);
                        }
                    }
                }
                Step::Record => {
                    if state.status.is_some_and(NoticeStatus::is_owed) {
                        state = NoticeState {
                            status: Some(NoticeStatus::Recorded),
                            outcome: Some(NoticeOutcome::Letter),
                            at: Some(now),
                            address: None,
                            reopened_at: None,
                            attempt: None,
                            claim: None,
                            ..state
                        };
                    }
                }
            }
            assert_shape(&state)?;
            prop_assert_eq!(state.due_at, deadline, "nothing moves the legal deadline");
            // A pending attempt always targets the email the candidate holds now.
            if let (Some(attempt), Some(held)) = (&state.attempt, email) {
                if state.status == Some(NoticeStatus::Pending) {
                    prop_assert_eq!(&attempt.digest, &digest(held));
                }
            }
            // A sent notice covers an address the candidate may no longer hold only until the
            // change that moved it, which reopened it in the same step.
            if let (Some((_, covered)), Some(held)) = (&state.address, email) {
                prop_assert_eq!(covered, &digest(held));
            }
        }
    }
}
