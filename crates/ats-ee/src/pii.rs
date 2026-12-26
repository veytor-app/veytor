//! External-client PII masking (spec §9.1).
//!
//! A `client_reviewer` works for an agency's client and acts only in that client's
//! external-client business unit. It sees the people of the unit with their full name shortened
//! to the given name and the initial of the last name, and every other PII field masked. Every
//! other viewer (owners, admins, and the other unit roles) sees every value unchanged.
//!
//! `client_reviewer` is granted only in external-client units
//! (`BusinessUnitRole::grantable_in`). The masker does not rely on that: it masks for a
//! `client_reviewer` in any unit, so a unit that stops being an external client never exposes
//! its reviewers to unmasked values.

use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::BusinessUnitId;

/// The Enterprise masker.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExternalClientMasker;

impl PiiMasker for ExternalClientMasker {
    fn mask(
        &self,
        viewer: Viewer<'_>,
        business_unit: BusinessUnitId,
        field: PiiField,
        value: &str,
    ) -> FieldView {
        if shows_in_full(viewer, business_unit) {
            return FieldView::Visible(value.to_owned());
        }
        match field {
            PiiField::FullName => FieldView::Visible(shortened_name(value)),
            PiiField::Email
            | PiiField::Phone
            | PiiField::PostalAddress
            | PiiField::PersonalTaxId
            | PiiField::BirthDate
            | PiiField::ProfileUrl
            | PiiField::JobPreferences => FieldView::Masked,
        }
    }

    fn reveals(
        &self,
        viewer: Viewer<'_>,
        business_unit: BusinessUnitId,
        _fields: &[PiiField],
    ) -> bool {
        shows_in_full(viewer, business_unit)
    }
}

/// The viewers shown both the name and the email in full, which is what a search needs: every
/// viewer except a `client_reviewer` of the unit (the rule `mask` applies).
fn shows_in_full(viewer: Viewer<'_>, business_unit: BusinessUnitId) -> bool {
    viewer.role_in(business_unit) != Some(BusinessUnitRole::ClientReviewer)
}

/// The given name and the initial of the last name: `Ana Maria Souza` becomes `Ana S.`. A name
/// of one word is shown as it is.
pub fn shortened_name(full_name: &str) -> String {
    let mut words = full_name.split_whitespace();
    let Some(given) = words.next() else {
        return String::new();
    };
    match words.next_back().and_then(|last| last.chars().next()) {
        Some(initial) => format!("{given} {initial}."),
        None => given.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// ATS-004 S7 AC 4: `reveals` is true exactly when `mask` returns both the full name and
        /// the email unchanged, for every viewer kind and every sample value.
        #[test]
        fn reveals_is_true_exactly_when_mask_returns_the_name_and_email_unchanged(
            role in unit_role(),
            other_role in unit_role(),
            name in value(),
            email in value(),
        ) {
            let masker = crate::extensions(&crate::license::keys::production()).expect("the Enterprise extensions are configured").pii_masker;
            let unit = BusinessUnitId::new();
            let mut roles = BTreeMap::new();
            if let Some(role) = role {
                roles.insert(unit, role);
            }
            if let Some(other_role) = other_role {
                roles.insert(BusinessUnitId::new(), other_role);
            }
            let viewer = Viewer::new(&roles);
            let unchanged = |field, text: &String| {
                masker.mask(viewer, unit, field, text) == FieldView::Visible(text.clone())
            };
            let both = unchanged(PiiField::FullName, &name) && unchanged(PiiField::Email, &email);
            prop_assert_eq!(
                masker.reveals(viewer, unit, &[PiiField::FullName, PiiField::Email]),
                both
            );
        }
    }

    #[test]
    fn names_keep_the_given_name_and_the_initial_of_the_last_name() {
        assert_eq!(shortened_name("Ana Souza"), "Ana S.");
        assert_eq!(shortened_name("  Ana Maria   de Souza "), "Ana S.");
        assert_eq!(shortened_name("Émile Zola"), "Émile Z.");
        assert_eq!(shortened_name("Cher"), "Cher");
        assert_eq!(shortened_name(""), "");
    }

    fn unit_role() -> impl Strategy<Value = Option<BusinessUnitRole>> {
        prop::option::of(prop::sample::select(BusinessUnitRole::ALL.to_vec()))
    }

    /// Arbitrary text, and names made of several words.
    fn value() -> impl Strategy<Value = String> {
        prop_oneof![
            any::<String>(),
            prop::collection::vec("[\\p{L}'-]{1,12}", 1..5).prop_map(|words| words.join(" ")),
        ]
    }

    proptest! {
        /// ATS-001 S10 AC 3: for any viewer (an owner or admin with no unit role, or a member
        /// with any role in the unit and in other units), any field, and any value, a
        /// `client_reviewer` of the unit never receives the value of a masked field and sees
        /// only the shortened name; every other viewer receives the value unchanged. The masker
        /// is the one the Enterprise binary composes.
        #[test]
        fn only_a_client_reviewer_of_the_unit_gets_masked_values(
            role in unit_role(),
            other_role in unit_role(),
            field in prop::sample::select(PiiField::ALL.to_vec()),
            value in value(),
        ) {
            let masker = crate::extensions(&crate::license::keys::production()).expect("the Enterprise extensions are configured").pii_masker;
            let unit = BusinessUnitId::new();
            let mut roles = BTreeMap::new();
            if let Some(role) = role {
                roles.insert(unit, role);
            }
            if let Some(other_role) = other_role {
                roles.insert(BusinessUnitId::new(), other_role);
            }
            let view = masker.mask(Viewer::new(&roles), unit, field, &value);
            if role != Some(BusinessUnitRole::ClientReviewer) {
                prop_assert_eq!(view, FieldView::Visible(value));
            } else if field != PiiField::FullName {
                prop_assert_eq!(view, FieldView::Masked);
            } else {
                let FieldView::Visible(shown) = view else {
                    panic!("a full name is shortened, never masked");
                };
                let words: Vec<&str> = value.split_whitespace().collect();
                let shown_words: Vec<&str> = shown.split_whitespace().collect();
                prop_assert_eq!(shown_words.first(), words.first());
                if words.len() > 1 {
                    // The given name, then one letter and a period: no other word survives.
                    prop_assert_eq!(shown_words.len(), 2);
                    let initial: String = words[words.len() - 1].chars().take(1).collect();
                    prop_assert_eq!(shown_words[1], format!("{initial}."));
                } else {
                    prop_assert!(shown_words.len() == words.len());
                }
            }
        }
    }
}
