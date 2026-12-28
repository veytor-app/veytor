//! The fixed `en-US` notices about a provider event (interview scheduling spec §7.6 step 5 and
//! §7.10). They name an event by its date, its time in the interviewer's zone, and its ID, and
//! never carry a title or anything about the candidate. Only the notice of a failed sync names
//! the application, by its ID. [`super::messages`] sends them.

use jiff::Timestamp;
use uuid::Uuid;

use crate::ids::ScheduledEventId;
use crate::queue::SchedulingMessage;
use crate::scheduling::tz;

/// The subject and body of the notice `message`; `None` for a message to a candidate.
pub(crate) fn text(
    message: SchedulingMessage,
    event: ScheduledEventId,
    application: Uuid,
    starts_at: Timestamp,
    time_zone: &str,
) -> Option<(String, String)> {
    let when = tz::zone(time_zone).map_or_else(
        |_| starts_at.strftime("%Y-%m-%d %H:%M UTC").to_string(),
        |zone| {
            format!(
                "{} ({})",
                zone.wall_clock(starts_at).strftime("%Y-%m-%d %H:%M"),
                zone.name()
            )
        },
    );
    let reference = event.as_uuid();
    let (subject, ask) = match message {
        SchedulingMessage::SyncFailed => (
            "An interview could not be written to the calendar",
            format!(
                "Veytor could not update the calendar for an interview of application \
                 {application}. Open the application's interviews and correct the calendar event \
                 by hand."
            ),
        ),
        SchedulingMessage::ManualCleanup => (
            "Delete an interview event from your calendar",
            "Veytor could not remove an interview event from your calendar. Please delete the \
             event yourself."
                .to_owned(),
        ),
        SchedulingMessage::Unverified => (
            "Check your calendar for an interview event",
            "Veytor could not confirm that an interview event is gone from your calendar. Please \
             check your calendar and delete the event if it is there."
                .to_owned(),
        ),
        SchedulingMessage::Confirmation
        | SchedulingMessage::Rescheduled
        | SchedulingMessage::Cancelled
        | SchedulingMessage::CancelledByTeam => return None,
    };
    Some((
        subject.to_owned(),
        format!("Hello,\n\n{ask}\n\nDate and time: {when}\nReference: {reference}\n"),
    ))
}
