//! The interview messages by WhatsApp and SMS (interview scheduling spec §7.4, §7.8 and §7.9):
//! which channel can carry one to the candidate's number, and what it says. The claim, the last
//! check and the fenced result write stay with each delivery.
//!
//! A number, a message and a provider's answer are candidate data: nothing here is logged, and
//! only the invitation carries the booking link.

use std::sync::Arc;
use std::time::Duration;

use crate::candidates::identity::normalize_phone;
use crate::country_packs::{CountryCode, CountryPackRegistry, NoticeLocale};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, ChannelAccountId};
use crate::messaging::accounts::{AccountStatus, TemplateSet, Templates};
use crate::messaging::hash_key::HashKey;
use crate::messaging::{
    ChannelAccount, ChannelKind, MessagingChannel, OutboundBody, OutboundMessage, SendFailure,
    WindowDecision,
};
use crate::repo;
use crate::secret::Secret;
use crate::secrets::SecretKeys;
use crate::tenancy::TenantTx;

use super::delivery::fill;

/// What this process can message with: the same adapters and keys as screening.
#[derive(Clone)]
pub struct Messaging {
    /// One adapter per kind.
    pub channels: Vec<Arc<dyn MessagingChannel>>,
    /// Digests a number for the list of stops.
    pub hash_key: HashKey,
    /// Opens an account's stored secrets.
    pub secret_keys: Arc<SecretKeys>,
}

/// Which of the messages: each has its own WhatsApp template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    Invitation,
    Confirmation,
    Cancelled,
    Reminder,
}

impl Notice {
    fn template(self, templates: &Templates) -> Option<&TemplateSet> {
        match self {
            Self::Invitation => templates.interview_invitation.as_ref(),
            Self::Confirmation => templates.interview_confirmation.as_ref(),
            Self::Cancelled => templates.interview_cancelled.as_ref(),
            Self::Reminder => templates.interview_reminder.as_ref(),
        }
    }
}

/// A channel that can reach the number now. No `Debug`: it holds the number.
#[derive(Clone, PartialEq, Eq)]
pub struct Route {
    pub kind: ChannelKind,
    pub account: ChannelAccountId,
    /// In E.164.
    pub number: String,
    /// The WhatsApp template of the message; `None` for SMS.
    template: Option<TemplateSet>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// The pack does not list the channel, no adapter or active account serves it, or the
    /// account lacks the message's template.
    Unavailable,
    NoNumber,
    Suppressed,
}

/// The candidate's number in E.164, as a phone of the job's country.
pub fn number(phone: Option<&str>, country: CountryCode) -> Option<String> {
    phone.and_then(|phone| normalize_phone(phone, Some(country)).ok())
}

/// The number masked to its last two digits.
pub fn hint(number: &str) -> String {
    let last = &number[number.len().saturating_sub(2)..];
    format!("•• •• {last}")
}

/// Whether `kind` reaches `phone` for a job of `country` (spec §7.8). With a `notice`, WhatsApp
/// also needs that message's template.
pub async fn route(
    tx: &mut TenantTx,
    messaging: &Messaging,
    country: CountryCode,
    phone: Option<&str>,
    kind: ChannelKind,
    notice: Option<Notice>,
) -> Result<Result<Route, Unusable>, DbError> {
    let listed = kind != ChannelKind::Email
        && CountryPackRegistry::for_country(country)
            .screening_channels(country)
            .contains(&kind)
        && messaging
            .channels
            .iter()
            .any(|channel| channel.kind() == kind);
    if !listed {
        return Ok(Err(Unusable::Unavailable));
    }
    let Some(account) = repo::messaging_accounts::list(tx)
        .await?
        .into_iter()
        .find(|account| account.kind == kind && account.status == AccountStatus::Active)
    else {
        return Ok(Err(Unusable::Unavailable));
    };
    let template = match (notice, kind) {
        (Some(notice), ChannelKind::Whatsapp) => match notice.template(&account.templates) {
            Some(template) => Some(template.clone()),
            None => return Ok(Err(Unusable::Unavailable)),
        },
        _ => None,
    };
    let Some(number) = number(phone, country) else {
        return Ok(Err(Unusable::NoNumber));
    };
    let hash = messaging
        .hash_key
        .address_digest(tx.organization_id(), kind, &number);
    if repo::messaging_sessions::suppression(tx, kind, &hash)
        .await?
        .is_some()
    {
        return Ok(Err(Unusable::Suppressed));
    }
    Ok(Ok(Route {
        kind,
        account: account.id,
        number,
        template,
    }))
}

/// Whether the phone enrolment of `enrolled_at` still holds (ADR 0010 section 5, **Enrollment**):
/// the invitation carries the booking link, so it goes to an enrolled phone only.
pub async fn enrolled(
    tx: &mut TenantTx,
    enrolled_at: Option<jiff::Timestamp>,
) -> Result<bool, DbError> {
    let Some(enrolled_at) = enrolled_at else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "SELECT to_timestamp($1::float8 / 1000000) + interval '12 months' > clock_timestamp()",
    )
    .bind(repo::micros(enrolled_at))
    .fetch_one(tx.conn())
    .await?)
}

/// The first of WhatsApp and SMS that carries `notice` to `phone` (spec §7.4, the delivery rule).
pub async fn first_route(
    tx: &mut TenantTx,
    messaging: Option<&Messaging>,
    country: CountryCode,
    phone: Option<&str>,
    notice: Notice,
) -> Result<Option<Route>, DbError> {
    let Some(messaging) = messaging else {
        return Ok(None);
    };
    for kind in ChannelKind::WITH_ACCOUNT {
        if let Ok(found) = route(tx, messaging, country, phone, kind, Some(notice)).await? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// The values of a message. Each message uses its own few; only the invitation has a `link`.
#[derive(Default)]
pub struct Values<'a> {
    pub organization_name: &'a str,
    pub job_title: &'a str,
    pub start_local: &'a str,
    /// `None` while the meeting link is not ready.
    pub video_link: Option<&'a str>,
    /// The booking link: never log it.
    pub link: &'a str,
}

/// The SMS text of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Text {
    Invitation,
    Confirmation,
    Cancelled,
    ReminderDay,
    ReminderHour,
}

impl Text {
    fn notice(self) -> Notice {
        match self {
            Self::Invitation => Notice::Invitation,
            Self::Confirmation => Notice::Confirmation,
            Self::Cancelled => Notice::Cancelled,
            Self::ReminderDay | Self::ReminderHour => Notice::Reminder,
        }
    }
}

macro_rules! texts {
    ($pack:literal, $name:literal) => {
        [
            include_str!(concat!(
                "../../country_packs/",
                $pack,
                "/scheduling/",
                $name,
                ".en-US.txt"
            )),
            include_str!(concat!(
                "../../country_packs/",
                $pack,
                "/scheduling/",
                $name,
                ".pt-BR.txt"
            )),
        ]
    };
}

macro_rules! pack {
    ($pack:literal) => {
        Pack {
            consent: texts!($pack, "reminder_channel_consent"),
            invitation: texts!($pack, "invitation.sms"),
            confirmation: texts!($pack, "confirmation.sms"),
            cancelled: texts!($pack, "cancelled_by_team.sms"),
            day: texts!($pack, "reminder_24h.sms"),
            hour: texts!($pack, "reminder_1h.sms"),
            meeting_link_pending: texts!($pack, "meeting_link_pending"),
        }
    };
}

/// Each text in `en-US` and in `pt-BR`.
struct Pack {
    consent: [&'static str; 2],
    invitation: [&'static str; 2],
    confirmation: [&'static str; 2],
    cancelled: [&'static str; 2],
    day: [&'static str; 2],
    hour: [&'static str; 2],
    meeting_link_pending: [&'static str; 2],
}

const GENERIC: Pack = pack!("generic");
const BR: Pack = pack!("br");
const US: Pack = pack!("us");

fn pack(country: CountryCode) -> &'static Pack {
    match country.as_str() {
        "BR" => &BR,
        "US" => &US,
        _ => &GENERIC,
    }
}

fn language(locale: NoticeLocale) -> usize {
    match locale {
        NoticeLocale::EnUs => 0,
        NoticeLocale::PtBr => 1,
    }
}

/// The sentence the booking page shows beside a messaging channel.
pub fn consent_text(
    country: CountryCode,
    locale: NoticeLocale,
    organization_name: &str,
    number: &str,
) -> String {
    fill(
        pack(country).consent[language(locale)].trim(),
        &[
            ("{organization_name}", organization_name),
            ("{destination_hint}", &hint(number)),
        ],
    )
}

/// The message on `route`: the account's approved template on WhatsApp, the pack text on SMS.
pub fn message(
    route: &Route,
    text: Text,
    country: CountryCode,
    locale: NoticeLocale,
    values: &Values<'_>,
) -> OutboundMessage {
    let pack = pack(country);
    let video_link = values
        .video_link
        .unwrap_or_else(|| pack.meeting_link_pending[language(locale)].trim());
    let body = if let Some(template) = &route.template {
        let parameters: &[&str] = match text.notice() {
            Notice::Invitation => &[values.organization_name, values.job_title, values.link],
            Notice::Cancelled => &[values.job_title, values.start_local],
            Notice::Confirmation | Notice::Reminder => {
                &[values.job_title, values.start_local, video_link]
            }
        };
        OutboundBody::Template {
            name: template.name.clone(),
            language: template.languages.code(locale).to_owned(),
            parameters: parameters
                .iter()
                .map(|value| Secret::new((*value).to_owned()))
                .collect(),
            buttons: Vec::new(),
        }
    } else {
        let templates = match text {
            Text::Invitation => pack.invitation,
            Text::Confirmation => pack.confirmation,
            Text::Cancelled => pack.cancelled,
            Text::ReminderDay => pack.day,
            Text::ReminderHour => pack.hour,
        };
        OutboundBody::Text(Secret::new(fill(
            templates[language(locale)].trim(),
            &[
                ("{organization_name}", values.organization_name),
                ("{job_title}", values.job_title),
                ("{start_local}", values.start_local),
                ("{video_link}", video_link),
                ("{link}", values.link),
            ],
        )))
    };
    OutboundMessage {
        recipient: Secret::new(route.number.clone()),
        body,
    }
}

/// A message ready for its provider: built under the claim, sent with no lock held.
#[derive(Clone)]
pub struct Prepared {
    channel: Arc<dyn MessagingChannel>,
    account: ChannelAccount,
    message: OutboundMessage,
}

/// Opens the route's account for `message`.
pub async fn prepare(
    tx: &mut TenantTx,
    messaging: &Messaging,
    route: &Route,
    message: OutboundMessage,
) -> Result<Prepared, DbError> {
    let channel = messaging
        .channels
        .iter()
        .find(|channel| channel.kind() == route.kind)
        .ok_or_else(|| DbError::Query("a route with no adapter".into()))?;
    let account =
        crate::messaging::delivery::account(tx, Some(&messaging.secret_keys), route.account)
            .await?;
    Ok(Prepared {
        channel: Arc::clone(channel),
        account,
        message,
    })
}

/// Hands the message to its provider, once.
pub async fn send(prepared: &Prepared, deadline: Duration) -> Result<(), SendFailure> {
    // Interview messages are outside any conversation, so WhatsApp takes templates only.
    let window = if prepared.channel.capabilities().templates {
        WindowDecision::TemplateRequired
    } else {
        WindowDecision::NotApplicable
    };
    let send = prepared
        .channel
        .send(Some(&prepared.account), &prepared.message, window);
    tokio::time::timeout(deadline, send)
        .await
        .unwrap_or(Err(SendFailure::Retryable))
        .map(|_| ())
}

/// Records the stop a provider reported for the number.
pub async fn suppress(
    tx: &mut TenantTx,
    messaging: &Messaging,
    unit: BusinessUnitId,
    route: &Route,
    now: jiff::Timestamp,
) -> Result<(), DbError> {
    let hash = messaging
        .hash_key
        .address_digest(tx.organization_id(), route.kind, &route.number);
    repo::messaging_sessions::lock_address(tx, &hash).await?;
    repo::messaging_sessions::suppress(tx, route.kind, &hash, Some(unit), "provider", now).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hint_shows_the_last_two_digits_only() {
        assert_eq!(hint("+5511999990042"), "•• •• 42");
    }

    fn placeholders(text: &str) -> Vec<&str> {
        text.split('{')
            .skip(1)
            .map(|part| part.split('}').next().unwrap_or_default())
            .collect()
    }

    #[test]
    fn every_messaging_text_uses_only_its_placeholders_and_only_the_invitation_the_link() {
        for pack in [GENERIC, BR, US] {
            for consent in pack.consent {
                assert!(consent.contains("{destination_hint}"), "{consent}");
                for name in placeholders(consent) {
                    assert!(
                        ["organization_name", "destination_hint"].contains(&name),
                        "{name}"
                    );
                }
            }
            for invitation in pack.invitation {
                assert_eq!(
                    placeholders(invitation),
                    ["organization_name", "job_title", "link"]
                );
            }
            for cancelled in pack.cancelled {
                assert_eq!(placeholders(cancelled), ["job_title", "start_local"]);
            }
            for later in [pack.confirmation, pack.day, pack.hour].concat() {
                assert_eq!(
                    placeholders(later),
                    ["job_title", "start_local", "video_link"]
                );
            }
        }
    }
}
