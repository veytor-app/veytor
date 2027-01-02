//! Shared enrollment check and locked write decision (outbound sourcing §7.4).

use crate::{
    enrollment_contract::{
        ChannelAvailability, ChannelReason, EnrollmentCheck, RecipientAvailability, RecipientReason,
    },
    error::ApiError,
};
use ats_core::{
    country_packs::{BusinessCalendar, CountryCode, CountryPackRegistry},
    outreach::{
        Channel, Step,
        calendar::next_send_time,
        render::{Facts, missing_facts},
    },
    scheduling::tz::{Zone, zone},
};
use jiff::Timestamp;

/// Ownership of a current address by another active enrollment.
#[derive(Clone, Copy, Default)]
pub enum Ownership {
    #[default]
    Free,
    /// The caller has organization-wide scope.
    Visible,
    /// The caller has unit scope.
    Hidden,
}

#[derive(Clone, Copy, Default)]
pub struct Address {
    pub present: bool,
    /// At least one stop visible to the caller.
    pub visible_stop: bool,
    /// At least one stop outside the caller's scope, including a unitless stop for unit scope.
    pub hidden_stop: bool,
    pub ownership: Ownership,
}

impl Address {
    fn hidden(self) -> bool {
        self.hidden_stop || matches!(self.ownership, Ownership::Hidden)
    }

    fn availability(self, channels: &[&PhoneChannel]) -> ChannelAvailability {
        let reason = if !self.present {
            Some(ChannelReason::NoAddress)
        } else if channels.iter().any(|channel| channel.suppressed) {
            Some(ChannelReason::Suppressed)
        } else if channels.iter().any(|channel| !channel.account_active) {
            Some(ChannelReason::NoChannelAccount)
        } else if matches!(self.ownership, Ownership::Visible) {
            Some(ChannelReason::EnrolledElsewhere)
        } else {
            None
        };
        ChannelAvailability {
            available: reason.is_none(),
            reason,
        }
    }
}

pub struct PhoneChannel {
    pub account_active: bool,
    pub suppressed: bool,
}

/// Use the caller's own prospect and sequence. For a write, read the blockers again
/// under the candidate and address locks, including addresses the sequence never uses.
pub struct Inputs<'a> {
    pub steps: &'a [Step],
    pub facts: Facts<'a>,
    pub now: Timestamp,
    pub country: CountryCode,
    pub calendar: &'a BusinessCalendar,
    pub profile_zone: Option<&'a Zone>,
    pub request_zone: Option<&'a Zone>,
    pub candidate_stop: bool,
    pub email: Address,
    pub phone: Address,
    pub sms: PhoneChannel,
    pub whatsapp: PhoneChannel,
}

impl Inputs<'_> {
    fn recipient(&self) -> RecipientAvailability {
        let reason = if self.candidate_stop || self.email.visible_stop || self.phone.visible_stop {
            Some(RecipientReason::OptedOut)
        } else if self.email.hidden() || self.phone.hidden() {
            Some(RecipientReason::Unavailable)
        } else {
            None
        };
        RecipientAvailability {
            available: reason.is_none(),
            reason,
        }
    }
}

impl EnrollmentCheck {
    fn recipient_and_channels_available(&self) -> bool {
        self.recipient.available
            && self.email.as_ref().is_none_or(|email| email.available)
            && self.phone.as_ref().is_none_or(|phone| phone.available)
    }
}

pub struct Decision {
    check: EnrollmentCheck,
    first_send: Option<Timestamp>,
}

impl Decision {
    pub fn into_check(self) -> EnrollmentCheck {
        self.check
    }

    /// Keep the timestamp for the scheduled message without parsing the wire representation.
    pub fn into_enrollment(self) -> Result<(EnrollmentCheck, Timestamp), ApiError> {
        let check = self.check;
        if !check.recipient_and_channels_available() {
            return Err(ApiError::OutreachRecipientUnavailable {
                check: Box::new(check),
            });
        }
        match self.first_send {
            Some(first_send) => Ok((check, first_send)),
            None => Err(ApiError::OutreachMissingFact {
                missing_facts: check.missing_facts,
            }),
        }
    }
}

/// Invalid stored templates fail closed. Missing facts are reported on the check.
pub fn evaluate(input: &Inputs<'_>) -> Result<Decision, ApiError> {
    if input.steps.is_empty() {
        return Err(ApiError::internal("empty stored outreach sequence"));
    }
    let missing_facts = missing_facts(input.steps, &input.facts)
        .ok_or_else(|| ApiError::internal("invalid stored outreach template"))?;
    let default_zone;
    let recipient_zone = match input.profile_zone.or(input.request_zone) {
        Some(zone) => zone,
        None => {
            default_zone = zone(CountryPackRegistry::default_time_zone(input.country))
                .map_err(ApiError::internal)?;
            &default_zone
        }
    };
    let recipient = input.recipient();
    let email = input
        .steps
        .iter()
        .any(|step| step.channel == Channel::Email)
        .then(|| input.email.availability(&[]));
    let phone_channels = input
        .steps
        .iter()
        .filter_map(|step| match step.channel {
            Channel::Email => None,
            Channel::Sms => Some(&input.sms),
            Channel::Whatsapp => Some(&input.whatsapp),
        })
        .collect::<Vec<_>>();
    let phone = (!phone_channels.is_empty()).then(|| input.phone.availability(&phone_channels));
    let mut check = EnrollmentCheck {
        recipient,
        email,
        phone,
        missing_facts,
        recipient_timezone: recipient_zone.name().to_owned(),
        recipient_country: input.country.as_str().to_owned(),
        first_send_at: None,
    };
    let eligible = check.recipient_and_channels_available() && check.missing_facts.is_empty();
    let first_send = eligible.then(|| next_send_time(input.now, recipient_zone, input.calendar));
    check.first_send_at = first_send.map(|time| time.to_string());
    Ok(Decision { check, first_send })
}

#[cfg(test)]
mod tests;
