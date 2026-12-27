//! The rules of a screening session (spec §6, ADR 0018 A3), pure: what an inbound message is and
//! how the status moves. The callers hold the locks, read the database clock, and write the rows.
//!
//! An inbound message counts for a prompt only when that prompt can have been seen. The time that
//! matters is the prompt's first delivery claim, which a retry never changes, unless the channel's
//! reply context names a prompt of the session. Stop requests are outside this rule.

use std::time::Duration;

use jiff::Timestamp;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use super::ChannelKind;

#[cfg(test)]
mod tests;

/// The re-prompts of the choice that a session sends at most.
pub const MAX_REPROMPTS: u8 = 2;
/// The inbound messages that count toward one answer, and toward its follow-up answer.
pub const MAX_COUNTED_PER_ANSWER: u8 = 5;

/// One of the two digits that carry the choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Digit {
    One,
    Two,
}

/// What an inbound text says to the state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Stop,
    Choice(Digit),
    Other,
}

/// Reads `text`: a stop keyword (case-folded, accent-folded, and without the characters at
/// either end that are not letters or digits), exactly `1` or `2` (trimmed), or anything else. A
/// word such as "yes" is never a choice, and neither is `1.`: a choice writes a consent.
pub fn classify_reply<'a>(text: &str, stop_keywords: impl IntoIterator<Item = &'a str>) -> Reply {
    let folded = fold(text);
    let word = folded.trim_matches(|c: char| !c.is_alphanumeric());
    if stop_keywords
        .into_iter()
        .any(|keyword| fold(keyword) == word)
    {
        return Reply::Stop;
    }
    match text.trim() {
        "1" => Reply::Choice(Digit::One),
        "2" => Reply::Choice(Digit::Two),
        _ => Reply::Other,
    }
}

fn fold(text: &str) -> String {
    text.trim()
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

macro_rules! named {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($variant,)+
        }

        impl $name {
            pub const ALL: [Self; [$($text),+].len()] = [$(Self::$variant),+];

            /// The stored and served name.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.into_iter().find(|item| item.as_str() == value)
            }
        }
    };
}

named!(
    /// The status of a session (spec §5.3).
    SessionStatus {
        Initiated => "initiated",
        AwaitingConsent => "awaiting_consent",
        InQuestionLoop => "in_question_loop",
        Completed => "completed",
        OptedOut => "opted_out",
        Expired => "expired",
    }
);

named!(
    /// Why a session is `expired`.
    EndReason {
        NoReply => "no_reply",
        Cancelled => "cancelled",
        RecipientChanged => "recipient_changed",
        DeliveryFailed => "delivery_failed",
        CandidateErased => "candidate_erased",
    }
);

impl SessionStatus {
    pub fn is_open(self) -> bool {
        matches!(
            self,
            Self::Initiated | Self::AwaitingConsent | Self::InQuestionLoop
        )
    }
}

/// What moves a session's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEvent {
    OpeningSent,
    Chosen,
    LastAnswerHandled,
    StopRequested,
    DeadlinePassed,
    Cancelled,
    RecipientChanged,
    PromptFailed,
    Erased,
}

impl SessionEvent {
    pub const ALL: [Self; 9] = [
        Self::OpeningSent,
        Self::Chosen,
        Self::LastAnswerHandled,
        Self::StopRequested,
        Self::DeadlinePassed,
        Self::Cancelled,
        Self::RecipientChanged,
        Self::PromptFailed,
        Self::Erased,
    ];
}

/// The table of spec §6.1: the new status and end reason, or `None` when `event` does not move a
/// session in `from`. A terminal status never moves.
pub fn transition(
    from: SessionStatus,
    event: SessionEvent,
) -> Option<(SessionStatus, Option<EndReason>)> {
    use SessionEvent as E;
    use SessionStatus as S;
    if !from.is_open() {
        return None;
    }
    let expired = |reason| Some((S::Expired, Some(reason)));
    match event {
        E::OpeningSent => (from == S::Initiated).then_some((S::AwaitingConsent, None)),
        E::Chosen => (from == S::AwaitingConsent).then_some((S::InQuestionLoop, None)),
        E::LastAnswerHandled => (from == S::InQuestionLoop).then_some((S::Completed, None)),
        E::StopRequested => Some((S::OptedOut, None)),
        E::DeadlinePassed => expired(EndReason::NoReply),
        E::Cancelled => expired(EndReason::Cancelled),
        E::RecipientChanged => expired(EndReason::RecipientChanged),
        E::PromptFailed => expired(EndReason::DeliveryFailed),
        E::Erased => expired(EndReason::CandidateErased),
    }
}

/// The delivery of the session's current prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prompt {
    /// The database clock of the first delivery claim; a retry never changes it.
    pub first_claimed_at: Option<Timestamp>,
    /// The result `sent` is written.
    pub sent: bool,
}

/// A prompt of this session that the reply context of a message names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptRef {
    Current,
    Older,
}

/// What [`decide`] needs of a session, read under its locks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionView {
    pub status: SessionStatus,
    pub channel: ChannelKind,
    pub prompt: Prompt,
    /// The first claim of the session's first opening.
    pub opening_first_claimed_at: Option<Timestamp>,
    pub resume_pending: bool,
    pub reply_due_at: Option<Timestamp>,
    /// The re-prompts of the choice already sent.
    pub reprompts: u8,
    /// The messages of the current turn that already count.
    pub counted: u8,
}

/// What [`decide`] needs of an inbound message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inbound {
    /// `None` for a message the state machine cannot use, such as an image or a reaction.
    pub reply: Option<Reply>,
    /// The provider's timestamp.
    pub received_at: Timestamp,
    /// The precision of that timestamp (WhatsApp: one second).
    pub precision: Duration,
    /// The prompt the channel's reply context names, if it names one of this session.
    pub context: Option<PromptRef>,
    /// Bound to an opening of the session by its button payload or its reply context.
    pub opening_bound: bool,
}

/// The choice a counted digit carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// AI review was asked for; the grant gate still has to accept it (spec §5.7).
    AiReview,
    HumanReview,
}

/// What to do with an inbound message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Stop the session and suppress the address.
    OptOut,
    /// Store it `ignored`; with `reprompt`, send the choice prompt again.
    Ignore {
        reprompt: bool,
    },
    /// Store it with its body under the previous turn and question, not counted.
    Late,
    /// Store it under the current turn, held until the prompt's send result is written; then
    /// [`decide`] again.
    Hold,
    ResumeReply,
    Choose(Choice),
    Answer,
    /// The turn already has its five messages: store it `ignored`, without a body.
    OverLimit,
}

/// Rounds `at` down to the precision of a provider's timestamp.
pub fn floor(at: Timestamp, precision: Duration) -> Timestamp {
    let step = i64::try_from(precision.as_micros()).unwrap_or(i64::MAX);
    if step <= 1 {
        return at;
    }
    let micros = at.as_microsecond();
    Timestamp::from_microsecond(micros - micros.rem_euclid(step)).unwrap_or(at)
}

/// Whether a voice note gets the reply that asks for text (spec §6.1): the session is in the
/// choice or in the questions, its prompt is sent, the reply deadline has not passed, and the
/// note can have been recorded after the opening.
pub fn asks_for_text(
    session: &SessionView,
    received_at: Timestamp,
    precision: Duration,
    now: Timestamp,
) -> bool {
    matches!(
        session.status,
        SessionStatus::AwaitingConsent | SessionStatus::InQuestionLoop
    ) && session.prompt.sent
        && !session.reply_due_at.is_some_and(|due| now >= due)
        && session
            .opening_first_claimed_at
            .is_some_and(|claimed| received_at >= floor(claimed, precision))
}

/// Decides what an inbound message is (spec §6.1, ADR 0018 A3). `now` is the database clock.
pub fn decide(session: &SessionView, message: &Inbound, now: Timestamp) -> Decision {
    const IGNORED: Decision = Decision::Ignore { reprompt: false };
    if !session.status.is_open() {
        return IGNORED;
    }
    let Some(reply) = message.reply else {
        return IGNORED;
    };
    if reply == Reply::Stop {
        return Decision::OptOut;
    }
    if session.reply_due_at.is_some_and(|due| now >= due) {
        return IGNORED;
    }
    let seen = |claimed: Timestamp| message.received_at >= floor(claimed, message.precision);
    if !session.opening_first_claimed_at.is_some_and(seen) {
        return IGNORED;
    }
    if session.status == SessionStatus::Initiated {
        // Only a choice bound to the opening can have seen it before its result is written.
        let bound_choice = session.channel == ChannelKind::Whatsapp
            && message.opening_bound
            && matches!(reply, Reply::Choice(_));
        return if bound_choice && message.context != Some(PromptRef::Older) {
            Decision::Hold
        } else {
            IGNORED
        };
    }
    if session.resume_pending {
        return Decision::ResumeReply;
    }
    match (message.context, session.prompt.first_claimed_at) {
        (Some(PromptRef::Older), _) | (None, None) => return Decision::Late,
        _ if !session.prompt.sent => return Decision::Hold,
        (None, Some(claimed)) if !seen(claimed) => return Decision::Late,
        _ => {}
    }
    if session.status == SessionStatus::InQuestionLoop {
        return if session.counted >= MAX_COUNTED_PER_ANSWER {
            Decision::OverLimit
        } else {
            Decision::Answer
        };
    }
    let reprompt = Decision::Ignore {
        reprompt: session.reprompts < MAX_REPROMPTS,
    };
    let Reply::Choice(digit) = reply else {
        return reprompt;
    };
    match session.channel {
        ChannelKind::Whatsapp if !message.opening_bound => reprompt,
        ChannelKind::Whatsapp if digit == Digit::One => Decision::Choose(Choice::AiReview),
        // A chat reply elsewhere cannot prove who wrote it (spec §5.7): people review.
        ChannelKind::Whatsapp | ChannelKind::Sms | ChannelKind::Email => {
            Decision::Choose(Choice::HumanReview)
        }
    }
}
