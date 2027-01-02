//! What the booking page reads about its one link (interview scheduling spec §7.5). Only a
//! verified [`SchedulingContext`] reads it, and each query filters on all three of its IDs and on
//! the link version.

use jiff::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row as _};

use super::access::SchedulingContext;
use super::link::SchedulingLinkKey;
use super::messaging::{self, Messaging};
use super::{ReminderChannel, SchedulingLinkStatus};
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::db::DbError;
use crate::messaging::ChannelKind;
use crate::repo::{from_micros, tenant_sql};
use crate::tenancy::{TenantScope, TenantTx};

const STATE: &str = "\
SELECT o.name AS organization_name, o.slug AS organization_slug, j.title AS job_title,
    c.locale, (c.email IS NOT NULL) AS has_email, c.phone, j.location_country_code, l.status, l.title, l.duration_minutes,
    l.horizon_days, l.reschedule_count, e.id AS booking_id,
    (extract(epoch FROM e.starts_at) * 1000000)::bigint AS starts_at,
    (extract(epoch FROM e.ends_at) * 1000000)::bigint AS ends_at,
    u.display_name AS interviewer_name, e.candidate_time_zone, e.video_url, e.reminder_channel,
    (extract(epoch FROM now()) * 1000000)::bigint AS server_now
FROM scheduling_links l
JOIN organizations o ON o.id = l.organization_id
JOIN jobs j ON j.organization_id = l.organization_id AND j.id = l.job_id
JOIN candidates c ON c.organization_id = l.organization_id
    AND c.business_unit_id = l.business_unit_id AND c.id = l.candidate_id
LEFT JOIN scheduled_events e ON e.organization_id = l.organization_id AND e.link_id = l.id
    AND e.status = 'confirmed' AND l.status = 'booked'
LEFT JOIN users u ON u.organization_id = e.organization_id AND u.id = e.interviewer_user_id
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.id = $3
  AND l.link_version = $4 AND l.status IN ('open', 'booked') AND c.anonymized_at IS NULL";

/// The interview the candidate booked. No `Debug`: it holds a name and a meeting link.
pub struct Booking {
    pub id: uuid::Uuid,
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub interviewer_display_name: String,
    pub time_zone: String,
    pub video_url: Option<String>,
    pub reminder_channel: ReminderChannel,
}

/// The state of one link. No `Debug`: the title is staff free text.
pub struct State {
    pub organization_name: String,
    pub organization_slug: String,
    pub job_title: String,
    pub locale: NoticeLocale,
    pub has_email: bool,
    pub status: SchedulingLinkStatus,
    pub title: Option<String>,
    pub duration_minutes: i16,
    pub horizon_days: i16,
    pub reschedule_count: i16,
    pub booking: Option<Booking>,
    pub server_now: Timestamp,
    /// The messaging channels the candidate may choose.
    pub messaging: Vec<MessagingChoice>,
}

/// A messaging channel of the page (spec §7.5): what it shows of the number, and the offer that
/// a booking sends back. No `Debug`.
pub struct MessagingChoice {
    pub channel: ReminderChannel,
    pub destination_hint: String,
    pub reminder_offer: String,
    pub consent_text: String,
}

fn unknown() -> DbError {
    DbError::Query("unknown value in a scheduling state".into())
}

/// The state of the context's link, or `None` when it stopped working since its verification.
pub async fn read(
    pool: &PgPool,
    context: &SchedulingContext,
    messaging: Option<&Messaging>,
    link_key: &SchedulingLinkKey,
) -> Result<Option<State>, DbError> {
    let mut tx = TenantTx::begin(pool, &TenantScope::new(context.organization())).await?;
    let row = sqlx::query(&tenant_sql(STATE))
        .bind(context.organization().as_uuid())
        .bind(context.unit().as_uuid())
        .bind(context.link().as_uuid())
        .bind(context.link_version())
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let locale: String = row.try_get("locale")?;
    let locale = NoticeLocale::parse(&locale).ok_or_else(unknown)?;
    let choices = match messaging {
        Some(messaging) => choices(&mut tx, context, messaging, link_key, &row, locale).await?,
        None => Vec::new(),
    };
    tx.commit().await?;
    let status = SchedulingLinkStatus::parse(row.try_get("status")?).ok_or_else(unknown)?;
    let booking = match row.try_get::<Option<uuid::Uuid>, _>("booking_id")? {
        Some(id) => Some(Booking {
            id,
            starts_at: from_micros(row.try_get("starts_at")?),
            ends_at: from_micros(row.try_get("ends_at")?),
            interviewer_display_name: row.try_get("interviewer_name")?,
            time_zone: row
                .try_get::<Option<String>, _>("candidate_time_zone")?
                .ok_or_else(unknown)?,
            video_url: row.try_get("video_url")?,
            reminder_channel: ReminderChannel::parse(row.try_get("reminder_channel")?)
                .ok_or_else(unknown)?,
        }),
        None => None,
    };
    Ok(Some(State {
        organization_name: row.try_get("organization_name")?,
        organization_slug: row.try_get("organization_slug")?,
        job_title: row.try_get("job_title")?,
        locale,
        has_email: row.try_get("has_email")?,
        status,
        title: row.try_get("title")?,
        duration_minutes: row.try_get("duration_minutes")?,
        horizon_days: row.try_get("horizon_days")?,
        reschedule_count: row.try_get("reschedule_count")?,
        booking,
        server_now: from_micros(row.try_get("server_now")?),
        messaging: choices,
    }))
}

/// WhatsApp and SMS, each only while it reaches the candidate's number (spec §7.8).
async fn choices(
    tx: &mut TenantTx,
    context: &SchedulingContext,
    messaging: &Messaging,
    link_key: &SchedulingLinkKey,
    row: &PgRow,
    locale: NoticeLocale,
) -> Result<Vec<MessagingChoice>, DbError> {
    let country: String = row.try_get("location_country_code")?;
    let country = CountryCode::parse(&country).ok_or_else(unknown)?;
    let organization: String = row.try_get("organization_name")?;
    let phone: Option<String> = row.try_get("phone")?;
    let mut choices = Vec::new();
    for (kind, channel) in [
        (ChannelKind::Whatsapp, ReminderChannel::Whatsapp),
        (ChannelKind::Sms, ReminderChannel::Sms),
    ] {
        let found = messaging::route(tx, messaging, country, phone.as_deref(), kind, None).await?;
        let Ok(route) = found else {
            continue;
        };
        choices.push(MessagingChoice {
            channel,
            destination_hint: messaging::hint(&route.number),
            reminder_offer: link_key.reminder_offer(
                context.link(),
                context.link_version(),
                channel.as_str(),
                &route.number,
            ),
            consent_text: messaging::consent_text(country, locale, &organization, &route.number),
        });
    }
    Ok(choices)
}
