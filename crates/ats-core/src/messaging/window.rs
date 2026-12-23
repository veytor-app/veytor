//! The provider's service window (spec §7.7, ADR 0018 A4), pure. The delivery job applies it with
//! the database clock at the moment it claims a message.

use std::time::Duration;

use jiff::Timestamp;

use super::{Capabilities, WindowDecision};

/// Whether a free-form message may be sent at `now`. In a channel with a window of `W` it may
/// only while `now - last_inbound_at < W`; at exactly `W`, after it, and when the candidate has
/// never written, a template is required.
pub fn outbound_kind(
    now: Timestamp,
    last_inbound_at: Option<Timestamp>,
    capabilities: Capabilities,
) -> WindowDecision {
    let Some(window) = capabilities.service_window else {
        return WindowDecision::NotApplicable;
    };
    let Some(last) = last_inbound_at else {
        return WindowDecision::TemplateRequired;
    };
    let window = i128::try_from(window.as_micros()).unwrap_or(i128::MAX);
    // A provider clock ahead of ours never lengthens the window.
    let elapsed = i128::from(now.as_microsecond()) - i128::from(last.as_microsecond());
    let remaining = window.saturating_sub(elapsed.max(0));
    match u64::try_from(remaining) {
        Ok(micros) if micros > 0 => WindowDecision::FreeForm {
            remaining: Duration::from_micros(micros),
        },
        _ => WindowDecision::TemplateRequired,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const DAY: i64 = 86_400_000_000;

    fn at(micros: i64) -> Timestamp {
        Timestamp::from_microsecond(1_700_000_000_000_000 + micros).unwrap()
    }

    fn whatsapp(elapsed: i64) -> WindowDecision {
        outbound_kind(at(elapsed), Some(at(0)), Capabilities::WHATSAPP)
    }

    #[test]
    fn the_window_closes_at_exactly_twenty_four_hours() {
        assert_eq!(
            whatsapp(DAY - 1),
            WindowDecision::FreeForm {
                remaining: Duration::from_micros(1)
            }
        );
        assert_eq!(whatsapp(DAY), WindowDecision::TemplateRequired);
        assert_eq!(
            outbound_kind(at(0), None, Capabilities::WHATSAPP),
            WindowDecision::TemplateRequired
        );
        assert_eq!(
            outbound_kind(at(0), None, Capabilities::NONE),
            WindowDecision::NotApplicable
        );
    }

    proptest! {
        #[test]
        fn free_form_needs_an_inbound_message_within_the_window(elapsed in -DAY..2 * DAY) {
            match whatsapp(elapsed) {
                WindowDecision::FreeForm { remaining } => {
                    prop_assert!(elapsed < DAY);
                    prop_assert!(remaining <= Duration::from_secs(86_400));
                }
                decision => {
                    prop_assert_eq!(decision, WindowDecision::TemplateRequired);
                    prop_assert!(elapsed >= DAY);
                }
            }
        }
    }
}
