//! The publish rule (spec §7.5): what a publish does, given what is published now.

use crate::ids::CareerSiteRevisionId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishDecision {
    /// Archive the current revision, if any, and publish the target.
    Replace {
        previous: Option<CareerSiteRevisionId>,
    },
    /// The target is already live: nothing changes.
    AlreadyPublished,
    /// Another publish came first.
    Conflict {
        current: Option<CareerSiteRevisionId>,
    },
}

/// Publishing the live revision again succeeds, so a retried request is safe.
pub fn decide(
    current: Option<CareerSiteRevisionId>,
    expected: Option<CareerSiteRevisionId>,
    target: CareerSiteRevisionId,
) -> PublishDecision {
    if current == Some(target) {
        PublishDecision::AlreadyPublished
    } else if current != expected {
        PublishDecision::Conflict { current }
    } else {
        PublishDecision::Replace { previous: current }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_publish_replaces_only_the_revision_it_expected() {
        let [a, b] = [CareerSiteRevisionId::new(), CareerSiteRevisionId::new()];
        assert_eq!(
            decide(None, None, a),
            PublishDecision::Replace { previous: None }
        );
        assert_eq!(
            decide(Some(a), Some(a), b),
            PublishDecision::Replace { previous: Some(a) }
        );
        assert_eq!(
            decide(Some(a), None, b),
            PublishDecision::Conflict { current: Some(a) }
        );
        assert_eq!(
            decide(None, Some(a), b),
            PublishDecision::Conflict { current: None }
        );
        assert_eq!(decide(Some(a), None, a), PublishDecision::AlreadyPublished);
    }
}
