//! The values of clusters and their members, as the tables store them.

/// Declares a closed set stored as text, with the same word in the database and in the API.
macro_rules! stored_words {
    ($(#[$doc:meta])* $name:ident { $($(#[$variant_doc:meta])* $variant:ident => $word:literal,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[derive(serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$variant_doc])* #[serde(rename = $word)] $variant,)*
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $word,)*
                }
            }

            /// The value stored as `word`, or `None` for a word outside the set.
            pub fn parse(word: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.as_str() == word)
            }
        }
    };
}

stored_words! {
    ClusterStatus {
        /// Waiting for a person's review.
        Open => "open",
        ConfirmedSpam => "confirmed_spam",
        Dismissed => "dismissed",
        /// Absorbed by another cluster.
        Merged => "merged",
    }
}

stored_words! {
    /// Why an application is in a cluster. The order is the order stored.
    ClusterReason {
        NearDuplicateResume => "near_duplicate_resume",
        NetworkBurst => "network_burst",
        ApplicationBurst => "application_burst",
        MatchesConfirmedSpam => "matches_confirmed_spam",
    }
}

stored_words! {
    /// What the review decided about a member.
    MemberOutcome {
        Rejected => "rejected",
        Kept => "kept",
    }
}

stored_words! {
    ReviewDecision {
        ConfirmSpam => "confirm_spam",
        Dismiss => "dismiss",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_word_parses_back_and_serializes_as_stored() {
        for reason in ClusterReason::ALL {
            assert_eq!(ClusterReason::parse(reason.as_str()), Some(*reason));
            assert_eq!(serde_json::to_value(reason).unwrap(), reason.as_str());
        }
        for status in ClusterStatus::ALL {
            assert_eq!(ClusterStatus::parse(status.as_str()), Some(*status));
        }
        assert_eq!(ClusterStatus::parse("closed"), None);
    }
}
