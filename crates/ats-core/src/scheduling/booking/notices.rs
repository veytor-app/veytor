//! The fixed `en-US` notices about a provider event (interview scheduling spec §7.6 step 5 and
//! §7.10). They name an event by its date, its time in the interviewer's zone, and its ID, and
//! never carry a title or anything about the candidate. Only the notice of a failed sync names
//! the application, by its ID.
//!
//! A notice is sent once, after the result it reports has committed. A send that fails is logged:
//! the Interviews section of the application keeps showing the event's state.

use std::time::Duration;

use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::sync::Settings;
use crate::db::DbError;
use crate::email::{IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::{OrganizationId, ScheduledEventId, SchedulingLinkId, UserId};
use crate::repo::{self, tenant_sql};
use crate::scheduling::tz;
use crate::tenancy::{TenantScope, TenantTx};

const SEND_DEADLINE: Duration = Duration::from_secs(15);

/// The user who created the link, and the application.
const CREATOR: &str = "\
SELECT CASE WHEN created_by ->> 'kind' = 'user' THEN (created_by ->> 'id')::uuid END,
       application_id
FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND id = $2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    /// To the link's creator.
    SyncFailed,
    /// To the interviewer.
    ManualCleanup,
    /// To the interviewer.
    Unverified,
}

pub(crate) struct Notice {
    pub kind: NoticeKind,
    pub event: ScheduledEventId,
    pub link: SchedulingLinkId,
    pub interviewer: UserId,
    pub starts_at: Timestamp,
    pub time_zone: String,
}

pub(crate) async fn send(
    pool: &PgPool,
    settings: &Settings,
    organization_id: Uuid,
    notices: &[Notice],
) {
    let Some(sender) = &settings.sender else {
        return;
    };
    for notice in notices {
        let message = match compose(pool, settings, organization_id, notice).await {
            Ok(Some(message)) => message,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(event_id = %notice.event, %error, "a calendar notice was not sent");
                continue;
            }
        };
        let sent = tokio::time::timeout(SEND_DEADLINE, sender.send(message)).await;
        if !matches!(sent, Ok(Ok(_))) {
            tracing::warn!(event_id = %notice.event, "a calendar notice was not sent");
        }
    }
}

async fn compose(
    pool: &PgPool,
    settings: &Settings,
    organization_id: Uuid,
    notice: &Notice,
) -> Result<Option<OutboundEmail>, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
    let (recipient, application) = recipient(&mut tx, notice).await?;
    let address = match recipient {
        Some(user) => repo::users::get(&mut tx, user)
            .await?
            .map(|user| user.email),
        None => None,
    };
    tx.commit().await?;
    let Some(address) = address else {
        return Ok(None);
    };
    let (subject, body) = text(notice, application);
    let key = IdempotencyKey::new(&format!(
        "scheduling-notice.{}.{}",
        notice.event.as_uuid(),
        match notice.kind {
            NoticeKind::SyncFailed => "failed",
            NoticeKind::ManualCleanup => "cleanup",
            NoticeKind::Unverified => "unverified",
        }
    ));
    Ok(Mailbox::new(&address)
        .and_then(|mailbox| OutboundEmail::new(vec![mailbox], subject, body, key?))
        .ok())
}

async fn recipient(tx: &mut TenantTx, notice: &Notice) -> Result<(Option<UserId>, Uuid), DbError> {
    let organization_id = tx.organization_id();
    let (creator, application): (Option<Uuid>, Uuid) = sqlx::query_as(&tenant_sql(CREATOR))
        .bind(organization_id.as_uuid())
        .bind(notice.link.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    let recipient = match notice.kind {
        NoticeKind::SyncFailed => creator.map(UserId::from_uuid),
        NoticeKind::ManualCleanup | NoticeKind::Unverified => Some(notice.interviewer),
    };
    Ok((recipient, application))
}

fn text(notice: &Notice, application: Uuid) -> (String, String) {
    let when = tz::zone(&notice.time_zone).map_or_else(
        |_| notice.starts_at.strftime("%Y-%m-%d %H:%M UTC").to_string(),
        |zone| {
            format!(
                "{} ({})",
                zone.wall_clock(notice.starts_at).strftime("%Y-%m-%d %H:%M"),
                zone.name()
            )
        },
    );
    let reference = notice.event.as_uuid();
    let (subject, ask) = match notice.kind {
        NoticeKind::SyncFailed => (
            "An interview could not be written to the calendar",
            format!(
                "Veytor could not update the calendar for an interview of application \
                 {application}. Open the application's interviews and correct the calendar event \
                 by hand."
            ),
        ),
        NoticeKind::ManualCleanup => (
            "Delete an interview event from your calendar",
            "Veytor could not remove an interview event from your calendar. Please delete the \
             event yourself."
                .to_owned(),
        ),
        NoticeKind::Unverified => (
            "Check your calendar for an interview event",
            "Veytor could not confirm that an interview event is gone from your calendar. Please \
             check your calendar and delete the event if it is there."
                .to_owned(),
        ),
    };
    (
        subject.to_owned(),
        format!("Hello,\n\n{ask}\n\nDate and time: {when}\nReference: {reference}\n"),
    )
}
