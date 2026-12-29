//! Link validity and write admission use the server clock (ADR 0013 A1 and A2).

use std::time::Duration;

use jiff::Timestamp;
use serde::Serialize;

use crate::ai::clock::add;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Invited,
    Started,
    Submitted,
    TimedOut,
    Cancelled,
    Expired,
}

impl Status {
    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "invited" => Some(Self::Invited),
            "started" => Some(Self::Started),
            "submitted" => Some(Self::Submitted),
            "timed_out" => Some(Self::TimedOut),
            "cancelled" => Some(Self::Cancelled),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }

    pub fn accepts(self, now: Timestamp, expires: Timestamp, finalized: Option<Timestamp>) -> bool {
        match self {
            Self::Invited => now < expires,
            Self::Started => true,
            Self::Submitted | Self::TimedOut => {
                finalized.is_some_and(|at| now < expires.max(add(at, Duration::from_secs(3600))))
            }
            Self::Cancelled | Self::Expired => false,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Deadline(Timestamp);

impl Deadline {
    pub fn stored(at: Timestamp) -> Self {
        Self(at)
    }

    pub fn at_start(start: Timestamp, expires: Timestamp, minutes: Option<u16>) -> Self {
        Self(minutes.map_or(expires, |limit| {
            add(start, Duration::from_secs(u64::from(limit) * 60))
        }))
    }

    pub fn at(self) -> Timestamp {
        self.0
    }

    pub fn cutoff(self) -> Timestamp {
        add(self.0, Duration::from_secs(30))
    }

    pub fn is_late(self, received: Timestamp) -> bool {
        received > self.cutoff()
    }
}
