use std::time::Duration;

use jiff::Timestamp;
use proptest::prelude::*;

use super::*;
use crate::country_packs::CountryPackRegistry;
use crate::country_packs::NoticeLocale;

const SECOND: Duration = Duration::from_secs(1);

fn at(micros: i64) -> Timestamp {
    Timestamp::from_microsecond(1_700_000_000_000_000 + micros).unwrap()
}

fn secs(seconds: i64) -> Timestamp {
    at(seconds * 1_000_000)
}

/// A WhatsApp session in the loop whose current prompt was claimed at 100 s and sent.
fn view() -> SessionView {
    SessionView {
        status: SessionStatus::InQuestionLoop,
        channel: ChannelKind::Whatsapp,
        prompt: Prompt {
            first_claimed_at: Some(secs(100)),
            sent: true,
        },
        opening_first_claimed_at: Some(secs(10)),
        resume_pending: false,
        reply_due_at: Some(secs(10_000)),
        reprompts: 0,
        counted: 0,
    }
}

fn awaiting() -> SessionView {
    SessionView {
        status: SessionStatus::AwaitingConsent,
        prompt: Prompt {
            first_claimed_at: Some(secs(10)),
            sent: true,
        },
        ..view()
    }
}

fn inbound(reply: Reply, received_at: Timestamp) -> Inbound {
    Inbound {
        reply: Some(reply),
        received_at,
        precision: SECOND,
        context: None,
        opening_bound: false,
    }
}

fn answer(received: i64) -> Inbound {
    inbound(Reply::Other, secs(received))
}

fn bound(digit: Digit, received: i64) -> Inbound {
    Inbound {
        opening_bound: true,
        context: Some(PromptRef::Current),
        ..inbound(Reply::Choice(digit), secs(received))
    }
}

fn run(view: &SessionView, message: &Inbound) -> Decision {
    decide(view, message, secs(500))
}

#[test]
fn a_reply_is_a_stop_a_digit_or_other() {
    let keywords = ["STOP", "SAÍDA"];
    for stop in ["stop", "  Stop\n", "saida", "SAÍDA", "Sai\u{301}da"] {
        assert_eq!(classify_reply(stop, keywords), Reply::Stop, "{stop}");
    }
    assert_eq!(classify_reply(" 1 ", keywords), Reply::Choice(Digit::One));
    assert_eq!(classify_reply("2\n", keywords), Reply::Choice(Digit::Two));
    for other in ["yes", "sim", "11", "1.", "please stop", "3", "", "１"] {
        assert_eq!(classify_reply(other, keywords), Reply::Other, "{other}");
    }
}

#[test]
fn punctuation_around_a_stop_keyword_is_still_a_stop() {
    let keywords = ["STOP", "PARAR", "SAÍDA"];
    for stop in [
        "STOP.",
        "Parar.",
        "stop!!!",
        "\"STOP\"",
        "Saída...",
        "PARAR \u{270b}\u{fe0f}",
        " . stop . ",
    ] {
        assert_eq!(classify_reply(stop, keywords), Reply::Stop, "{stop}");
    }
    for other in [
        "1.",
        "2!",
        "1 .",
        "please stop",
        "stop it now",
        "I will not stop.",
        "...",
        "\u{1f44d}",
        "",
    ] {
        assert_eq!(classify_reply(other, keywords), Reply::Other, "{other}");
    }
}

/// Every stop keyword that any pack reads, in every locale.
fn pack_keywords() -> Vec<&'static str> {
    CountryPackRegistry::packs()
        .iter()
        .flat_map(|pack| {
            NoticeLocale::ALL
                .into_iter()
                .flat_map(|locale| pack.messaging_files().stop_keywords(locale))
        })
        .collect()
}

/// A run of characters that are neither letters nor digits.
fn around() -> impl Strategy<Value = String> {
    let mark = prop_oneof![
        proptest::sample::select(vec![
            ' ',
            '.',
            ',',
            '!',
            '?',
            '"',
            '\'',
            '(',
            ')',
            '*',
            '_',
            '~',
            '-',
            '\n',
            '\u{2026}',
            '\u{201c}',
            '\u{201d}',
            '\u{a0}',
            '\u{200d}',
            '\u{fe0f}',
            '\u{1f6d1}',
            '\u{270b}',
        ]),
        any::<char>().prop_filter("not a letter or a digit", |c| !c.is_alphanumeric()),
    ];
    proptest::collection::vec(mark, 0..6).prop_map(|marks| marks.into_iter().collect())
}

proptest! {
    #[test]
    fn a_keyword_is_a_stop_whatever_punctuation_surrounds_it(
        keyword in proptest::sample::select(pack_keywords()),
        cases in proptest::collection::vec(any::<bool>(), 16),
        before in around(),
        after in around(),
    ) {
        let cased: String = keyword
            .chars()
            .zip(cases.iter().cycle())
            .map(|(c, upper)| if *upper {
                c.to_uppercase().collect::<String>()
            } else {
                c.to_lowercase().collect()
            })
            .collect();
        let text = format!("{before}{cased}{after}");
        prop_assert_eq!(classify_reply(&text, pack_keywords()), Reply::Stop, "{:?}", text);
    }

    #[test]
    fn a_keyword_with_an_extra_word_is_not_a_stop(
        keyword in proptest::sample::select(pack_keywords()),
        word in "[a-z]{1,8}",
        before in around(),
        after in around(),
    ) {
        for text in [
            format!("{before}{word} {keyword}{after}"),
            format!("{before}{keyword} {word}{after}"),
        ] {
            prop_assert_eq!(classify_reply(&text, pack_keywords()), Reply::Other, "{:?}", text);
        }
    }
}

#[test]
fn a_late_part_of_the_previous_answer_is_not_counted_while_the_next_prompt_waits() {
    let mut pending = view();
    pending.prompt = Prompt {
        first_claimed_at: None,
        sent: false,
    };
    assert_eq!(run(&pending, &answer(200)), Decision::Late);
}

#[test]
fn a_reply_between_the_providers_acceptance_and_the_result_is_held_then_settled() {
    let mut claimed = view();
    claimed.prompt.sent = false;
    assert_eq!(run(&claimed, &answer(101)), Decision::Hold);
    // The result write settles it by the time of the first claim.
    assert_eq!(run(&view(), &answer(101)), Decision::Answer);
    assert_eq!(run(&view(), &answer(99)), Decision::Late);
}

#[test]
fn the_first_claim_is_compared_at_the_providers_precision() {
    let mut claimed = view();
    claimed.prompt.first_claimed_at = Some(at(100_700_000));
    // The provider truncates to the second: a reply in the same second can have seen it.
    assert_eq!(run(&claimed, &answer(100)), Decision::Answer);
    let exact = Inbound {
        precision: Duration::ZERO,
        ..answer(100)
    };
    assert_eq!(run(&claimed, &exact), Decision::Late);
}

#[test]
fn a_context_that_names_a_prompt_decides_instead_of_the_time() {
    let older = Inbound {
        context: Some(PromptRef::Older),
        ..answer(200)
    };
    assert_eq!(run(&view(), &older), Decision::Late);
    let current = Inbound {
        context: Some(PromptRef::Current),
        ..answer(99)
    };
    assert_eq!(run(&view(), &current), Decision::Answer);
}

#[test]
fn a_bound_choice_before_the_openings_result_is_held() {
    let mut initiated = awaiting();
    initiated.status = SessionStatus::Initiated;
    initiated.prompt.sent = false;
    assert_eq!(run(&initiated, &bound(Digit::One, 11)), Decision::Hold);
    let unbound = inbound(Reply::Choice(Digit::One), secs(11));
    assert_eq!(
        run(&initiated, &unbound),
        Decision::Ignore { reprompt: false }
    );
    assert_eq!(
        run(&initiated, &answer(11)),
        Decision::Ignore { reprompt: false }
    );
    initiated.opening_first_claimed_at = None;
    initiated.prompt.first_claimed_at = None;
    assert_eq!(
        run(&initiated, &bound(Digit::One, 11)),
        Decision::Ignore { reprompt: false }
    );
}

#[test]
fn a_bound_reply_to_an_older_prompt_grants_nothing() {
    let older = Inbound {
        context: Some(PromptRef::Older),
        ..bound(Digit::One, 200)
    };
    assert_eq!(run(&awaiting(), &older), Decision::Late);
}

#[test]
fn a_message_written_before_the_opening_is_ignored() {
    assert_eq!(
        run(&awaiting(), &bound(Digit::One, 9)),
        Decision::Ignore { reprompt: false }
    );
    let mut resumed = view();
    resumed.resume_pending = true;
    assert_eq!(
        run(&resumed, &answer(9)),
        Decision::Ignore { reprompt: false }
    );
}

#[test]
fn only_a_digit_chooses_and_other_replies_are_prompted_twice() {
    let mut session = awaiting();
    assert_eq!(
        run(&session, &answer(20)),
        Decision::Ignore { reprompt: true }
    );
    session.reprompts = MAX_REPROMPTS;
    assert_eq!(
        run(&session, &answer(20)),
        Decision::Ignore { reprompt: false }
    );
}

#[test]
fn whatsapp_needs_the_binding_and_sms_never_asks_for_a_grant() {
    assert_eq!(
        run(&awaiting(), &bound(Digit::One, 20)),
        Decision::Choose(Choice::AiReview)
    );
    assert_eq!(
        run(&awaiting(), &bound(Digit::Two, 20)),
        Decision::Choose(Choice::HumanReview)
    );
    let unbound = inbound(Reply::Choice(Digit::One), secs(20));
    assert_eq!(
        run(&awaiting(), &unbound),
        Decision::Ignore { reprompt: true }
    );
    let mut sms = awaiting();
    sms.channel = ChannelKind::Sms;
    assert_eq!(run(&sms, &unbound), Decision::Choose(Choice::HumanReview));
}

#[test]
fn the_first_message_after_a_resume_is_a_resume_reply_even_a_digit() {
    let mut session = view();
    session.resume_pending = true;
    session.prompt = Prompt {
        first_claimed_at: None,
        sent: false,
    };
    let digit = inbound(Reply::Choice(Digit::One), secs(200));
    assert_eq!(run(&session, &digit), Decision::ResumeReply);
}

#[test]
fn a_stop_acts_while_a_prompt_is_held_and_after_the_deadline() {
    let mut claimed = view();
    claimed.prompt.sent = false;
    let stop = inbound(Reply::Stop, secs(1));
    assert_eq!(run(&claimed, &stop), Decision::OptOut);
    assert_eq!(decide(&view(), &stop, secs(20_000)), Decision::OptOut);
    assert_eq!(
        decide(&view(), &answer(200), secs(10_000)),
        Decision::Ignore { reprompt: false }
    );
}

#[test]
fn at_most_five_messages_count_toward_one_answer() {
    let mut session = view();
    session.counted = MAX_COUNTED_PER_ANSWER;
    assert_eq!(run(&session, &answer(200)), Decision::OverLimit);
}

#[test]
fn the_status_follows_the_table() {
    use SessionEvent as E;
    use SessionStatus as S;
    let open = [S::Initiated, S::AwaitingConsent, S::InQuestionLoop];
    for from in open {
        for (event, to, reason) in [
            (E::StopRequested, S::OptedOut, None),
            (E::DeadlinePassed, S::Expired, Some(EndReason::NoReply)),
            (E::Cancelled, S::Expired, Some(EndReason::Cancelled)),
            (
                E::RecipientChanged,
                S::Expired,
                Some(EndReason::RecipientChanged),
            ),
            (E::PromptFailed, S::Expired, Some(EndReason::DeliveryFailed)),
            (E::Erased, S::Expired, Some(EndReason::CandidateErased)),
        ] {
            assert_eq!(
                transition(from, event),
                Some((to, reason)),
                "{from:?} {event:?}"
            );
        }
    }
    assert_eq!(
        transition(S::Initiated, E::OpeningSent),
        Some((S::AwaitingConsent, None))
    );
    assert_eq!(
        transition(S::AwaitingConsent, E::Chosen),
        Some((S::InQuestionLoop, None))
    );
    assert_eq!(
        transition(S::InQuestionLoop, E::LastAnswerHandled),
        Some((S::Completed, None))
    );
    assert_eq!(transition(S::Initiated, E::Chosen), None);
    assert_eq!(transition(S::AwaitingConsent, E::LastAnswerHandled), None);
}

#[test]
fn statuses_and_reasons_round_trip() {
    for status in SessionStatus::ALL {
        assert_eq!(SessionStatus::parse(status.as_str()), Some(status));
    }
    for reason in EndReason::ALL {
        assert_eq!(EndReason::parse(reason.as_str()), Some(reason));
    }
}

fn arb_status() -> impl Strategy<Value = SessionStatus> {
    proptest::sample::select(SessionStatus::ALL.to_vec())
}

fn arb_event() -> impl Strategy<Value = SessionEvent> {
    proptest::sample::select(SessionEvent::ALL.to_vec())
}

fn arb_time() -> impl Strategy<Value = Option<Timestamp>> {
    proptest::option::of((0_i64..400_000_000).prop_map(at))
}

fn arb_view() -> impl Strategy<Value = SessionView> {
    (
        arb_status(),
        proptest::sample::select(ChannelKind::ALL.to_vec()),
        (arb_time(), any::<bool>(), arb_time(), arb_time()),
        any::<bool>(),
        0_u8..4,
        0_u8..7,
    )
        .prop_map(
            |(
                status,
                channel,
                (claimed, sent, opening, due),
                resume_pending,
                reprompts,
                counted,
            )| {
                SessionView {
                    status,
                    channel,
                    prompt: Prompt {
                        first_claimed_at: claimed,
                        sent: sent && claimed.is_some(),
                    },
                    opening_first_claimed_at: opening,
                    resume_pending,
                    reply_due_at: due,
                    reprompts,
                    counted,
                }
            },
        )
}

fn arb_inbound() -> impl Strategy<Value = Inbound> {
    let reply = proptest::sample::select(vec![
        None,
        Some(Reply::Stop),
        Some(Reply::Choice(Digit::One)),
        Some(Reply::Choice(Digit::Two)),
        Some(Reply::Other),
    ]);
    let context =
        proptest::sample::select(vec![None, Some(PromptRef::Current), Some(PromptRef::Older)]);
    (reply, 0_i64..400_000_000, context, any::<bool>()).prop_map(
        |(reply, received, context, opening_bound)| Inbound {
            reply,
            received_at: at(received),
            precision: SECOND,
            context,
            opening_bound,
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    #[test]
    fn a_terminal_status_never_changes(
        start in arb_status(),
        events in proptest::collection::vec(arb_event(), 0..100),
    ) {
        let mut status = start;
        for event in events {
            if let Some((next, reason)) = transition(status, event) {
                prop_assert!(status.is_open());
                prop_assert_eq!(reason.is_some(), next == SessionStatus::Expired);
                status = next;
            }
        }
    }

    #[test]
    fn a_counted_or_choosing_message_could_have_seen_its_prompt(
        view in arb_view(),
        message in arb_inbound(),
        now in (0_i64..400_000_000).prop_map(at),
    ) {
        let decision = decide(&view, &message, now);
        let counts = matches!(decision, Decision::Answer | Decision::Choose(_));
        if counts {
            prop_assert!(view.status.is_open() && view.status != SessionStatus::Initiated);
            prop_assert!(view.prompt.sent && !view.resume_pending);
            prop_assert!(message.context != Some(PromptRef::Older));
        }
        if counts || decision == Decision::Hold || decision == Decision::ResumeReply {
            // Never a message from before the opening could be seen.
            let opening = view.opening_first_claimed_at.unwrap();
            prop_assert!(message.received_at >= floor(opening, message.precision));
        }
        if counts && message.context.is_none() {
            let claimed = view.prompt.first_claimed_at.unwrap();
            prop_assert!(message.received_at >= floor(claimed, message.precision));
        }
        if let Decision::Choose(choice) = decision {
            prop_assert!(matches!(message.reply, Some(Reply::Choice(_))));
            if choice == Choice::AiReview {
                prop_assert_eq!(view.channel, ChannelKind::Whatsapp);
                prop_assert!(message.opening_bound);
                prop_assert_eq!(message.reply, Some(Reply::Choice(Digit::One)));
            }
        }
        if view.status.is_open() && message.reply == Some(Reply::Stop) {
            prop_assert_eq!(decision, Decision::OptOut);
        }
    }
}
