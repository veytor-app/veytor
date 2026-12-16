//! Per-organization guardrail counters and usage records.
//!
//! - **Rate window:** one UTC minute, starting at its first second.
//! - **Budget window:** one UTC calendar month, starting at its first instant.
//! - **Reservation:** before a provider call, the gateway reserves its estimated tokens. The
//!   reservation succeeds only when used plus reserved plus the new tokens stay within the
//!   limit, in one atomic step. After the call it is settled: the reservation is replaced with
//!   the tokens the provider reported (zero when the call failed before an answer).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use uuid::Uuid;

use crate::ai::BoxFuture;
use crate::ai::provider::ProviderKind;
use crate::db::DbError;

/// The first second of the UTC minute containing `now`, and of the next one.
pub fn rate_window(now: Timestamp) -> (Timestamp, Timestamp) {
    let start = now.as_second().div_euclid(60) * 60;
    (second(start), second(start + 60))
}

/// The first instant of the UTC month containing `now`, and of the next one.
pub fn budget_window(now: Timestamp) -> (Timestamp, Timestamp) {
    let date = now.to_zoned(TimeZone::UTC).date();
    let start = Date::new(date.year(), date.month(), 1).expect("the first of a month exists");
    let next = if date.month() == 12 {
        Date::new(date.year() + 1, 1, 1)
    } else {
        Date::new(date.year(), date.month() + 1, 1)
    }
    .expect("the first of a month exists");
    (midnight_utc(start), midnight_utc(next))
}

fn midnight_utc(date: Date) -> Timestamp {
    date.to_zoned(TimeZone::UTC)
        .expect("midnight UTC exists")
        .timestamp()
}

fn second(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).expect("the window is within the supported range")
}

/// A budget window's counter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BudgetCounter {
    /// Tokens the provider reported for settled calls.
    pub used: u64,
    /// Tokens held by calls in flight.
    pub reserved: u64,
}

/// Counters behind the guardrails. Every check-and-increment is one atomic step: two
/// concurrent calls can never both pass a check that only one of them fits.
pub trait UsageStore: Send + Sync {
    /// Takes one call slot in the rate window starting at `window_start`. Returns `false`, and
    /// changes nothing, when `limit` slots are already taken.
    fn take_rate_slot(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        limit: u32,
    ) -> BoxFuture<'_, Result<bool, DbError>>;

    /// Reserves `tokens` in the budget window starting at `window_start`. The limit is the
    /// organization's override, or `default_limit`. Returns the counter after the reservation,
    /// or `None`, and changes nothing, when used plus reserved plus `tokens` would exceed it.
    fn reserve(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        tokens: u64,
        default_limit: u64,
    ) -> BoxFuture<'_, Result<Option<BudgetCounter>, DbError>>;

    /// Replaces a reservation of `reserved` tokens with `actual` used tokens. `actual` is never
    /// refused: the provider already spent it.
    fn settle(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        reserved: u64,
        actual: u64,
    ) -> BoxFuture<'_, Result<BudgetCounter, DbError>>;

    /// The counter of a budget window (zero when no call happened in it).
    fn budget_counter(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
    ) -> BoxFuture<'_, Result<BudgetCounter, DbError>>;

    /// Sets (or, with `None`, removes) the organization's monthly token budget override.
    fn set_budget_override(
        &self,
        organization_id: Uuid,
        monthly_tokens: Option<u64>,
    ) -> BoxFuture<'_, Result<(), DbError>>;

    /// Writes one usage record.
    fn record<'a>(&'a self, record: &'a UsageRecord) -> BoxFuture<'a, Result<(), DbError>>;
}

/// What a gateway call was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Structured,
    Embed,
}

impl Operation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Structured => "structured",
            Self::Embed => "embed",
        }
    }
}

/// How a gateway call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageOutcome {
    Success,
    BudgetExhausted,
    RateLimited,
    InputTooLarge,
    NotConfigured,
    AuthenticationFailed,
    ProviderRateLimited,
    ProviderUnavailable,
    Timeout,
    ProviderRejected,
    SchemaViolation,
    Unsupported,
    StorageFailed,
    /// An outbound attempt of a candidate call was refused by its authorization.
    AttemptRefused,
}

impl UsageOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::BudgetExhausted => "budget_exhausted",
            Self::RateLimited => "rate_limited",
            Self::InputTooLarge => "input_too_large",
            Self::NotConfigured => "not_configured",
            Self::AuthenticationFailed => "authentication_failed",
            Self::ProviderRateLimited => "provider_rate_limited",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::Timeout => "timeout",
            Self::ProviderRejected => "provider_rejected",
            Self::SchemaViolation => "schema_violation",
            Self::Unsupported => "unsupported",
            Self::StorageFailed => "storage_failed",
            Self::AttemptRefused => "attempt_refused",
        }
    }
}

/// One gateway call, successful or not. It never contains prompt text, output text, or
/// candidate data: only IDs, names, counts, and the duration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRecord {
    /// The record's ID; an AI audit row names the record of its call.
    pub id: Uuid,
    pub organization_id: Uuid,
    pub purpose: &'static str,
    pub operation: Operation,
    /// `None` when the call failed before a provider was resolved.
    pub provider: Option<ProviderKind>,
    pub model: Option<String>,
    /// Summed over every provider attempt of the call.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Provider requests made, including transient retries and the repair attempt.
    pub attempts: u32,
    /// Untrusted inputs cut to the character limit.
    pub truncated_inputs: u32,
    pub duration: Duration,
    pub outcome: UsageOutcome,
    pub request_id: String,
    pub occurred_at: Timestamp,
}

/// The unit-test store. Same semantics as [`crate::ai::PgUsageStore`], kept in memory.
#[derive(Debug, Default)]
pub struct InMemoryUsageStore {
    state: Mutex<MemoryState>,
}

#[derive(Debug, Default)]
struct MemoryState {
    rates: HashMap<(Uuid, Timestamp), u32>,
    budgets: HashMap<(Uuid, Timestamp), BudgetCounter>,
    overrides: HashMap<Uuid, u64>,
    records: Vec<UsageRecord>,
}

impl InMemoryUsageStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every usage record written, in order.
    pub fn records(&self) -> Vec<UsageRecord> {
        self.lock().records.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryState> {
        self.state.lock().expect("usage store lock")
    }
}

impl UsageStore for InMemoryUsageStore {
    fn take_rate_slot(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        limit: u32,
    ) -> BoxFuture<'_, Result<bool, DbError>> {
        let mut state = self.lock();
        let calls = state
            .rates
            .entry((organization_id, window_start))
            .or_default();
        let taken = *calls < limit;
        if taken {
            *calls += 1;
        }
        Box::pin(async move { Ok(taken) })
    }

    fn reserve(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        tokens: u64,
        default_limit: u64,
    ) -> BoxFuture<'_, Result<Option<BudgetCounter>, DbError>> {
        let mut state = self.lock();
        let limit = state
            .overrides
            .get(&organization_id)
            .copied()
            .unwrap_or(default_limit);
        let counter = state
            .budgets
            .entry((organization_id, window_start))
            .or_default();
        let fits = counter
            .used
            .checked_add(counter.reserved)
            .and_then(|held| held.checked_add(tokens))
            .is_some_and(|total| total <= limit);
        let result = fits.then(|| {
            counter.reserved += tokens;
            *counter
        });
        Box::pin(async move { Ok(result) })
    }

    fn settle(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        reserved: u64,
        actual: u64,
    ) -> BoxFuture<'_, Result<BudgetCounter, DbError>> {
        let mut state = self.lock();
        let counter = state
            .budgets
            .entry((organization_id, window_start))
            .or_default();
        counter.reserved = counter.reserved.saturating_sub(reserved);
        counter.used = counter.used.saturating_add(actual);
        let counter = *counter;
        Box::pin(async move { Ok(counter) })
    }

    fn budget_counter(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
    ) -> BoxFuture<'_, Result<BudgetCounter, DbError>> {
        let counter = self
            .lock()
            .budgets
            .get(&(organization_id, window_start))
            .copied()
            .unwrap_or_default();
        Box::pin(async move { Ok(counter) })
    }

    fn set_budget_override(
        &self,
        organization_id: Uuid,
        monthly_tokens: Option<u64>,
    ) -> BoxFuture<'_, Result<(), DbError>> {
        let mut state = self.lock();
        match monthly_tokens {
            Some(tokens) => state.overrides.insert(organization_id, tokens),
            None => state.overrides.remove(&organization_id),
        };
        Box::pin(async move { Ok(()) })
    }

    fn record<'a>(&'a self, record: &'a UsageRecord) -> BoxFuture<'a, Result<(), DbError>> {
        self.lock().records.push(record.clone());
        Box::pin(async move { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn rate_windows_are_utc_minutes() {
        assert_eq!(
            rate_window(at("2026-11-30T10:15:42.5Z")),
            (at("2026-11-30T10:15:00Z"), at("2026-11-30T10:16:00Z"))
        );
        assert_eq!(
            rate_window(at("2026-11-30T10:15:00Z")).0,
            at("2026-11-30T10:15:00Z")
        );
    }

    #[test]
    fn budget_windows_are_utc_months() {
        assert_eq!(
            budget_window(at("2026-12-31T23:59:59.999Z")),
            (at("2026-12-01T00:00:00Z"), at("2027-01-01T00:00:00Z"))
        );
        assert_eq!(
            budget_window(at("2028-02-29T12:00:00Z")),
            (at("2028-02-01T00:00:00Z"), at("2028-03-01T00:00:00Z"))
        );
        assert_eq!(
            budget_window(at("2026-11-01T00:00:00Z")).0,
            at("2026-11-01T00:00:00Z")
        );
    }
}
