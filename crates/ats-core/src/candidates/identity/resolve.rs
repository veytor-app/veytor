//! The pure core of identity resolution (career-site-and-fast-apply spec §7.8, ADR 0010 §4):
//! which candidate a confirmed submission reaches, and which submitted fields differ from that
//! candidate's stored values. Only the proven contact key is read to decide.

use crate::fast_apply::IdentityField;
use crate::ids::CandidateId;

use super::{Digest, ProofKind};

/// A candidate of the submission's unit that holds, or was recorded as holding, the proven key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Holder {
    pub candidate_id: CandidateId,
    /// The candidate's `phone_revision`; ignored for an email proof.
    pub phone_revision: i32,
}

/// What a confirmation does with the proven key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Attach the submission to this holder.
    Attach(CandidateId),
    /// Create a candidate that holds only the proven key.
    Create,
    /// The phone proof reaches nobody (`422 code.invalid`): a new code is needed.
    Refuse,
}

/// Decides for the proven key. `holders` are the unit's non-anonymized holders of it now.
/// `recorded_holders` and `unit_mark_newer` describe the phone challenge and are ignored for an
/// email proof. The result does not depend on the order of either list.
pub fn resolve(
    proven: ProofKind,
    holders: &[Holder],
    recorded_holders: &[Holder],
    unit_mark_newer: bool,
) -> Decision {
    let eligible = holders
        .iter()
        .filter(|holder| proven == ProofKind::Email || recorded_holders.contains(holder))
        .map(|holder| holder.candidate_id)
        .min();
    match eligible {
        Some(candidate) => Decision::Attach(candidate),
        None if proven == ProofKind::Email => Decision::Create,
        None if holders.is_empty() && !unit_mark_newer => Decision::Create,
        None => Decision::Refuse,
    }
}

/// The identity values of a submission or of a stored candidate, each in its normalized form.
/// No `Debug`: these are candidate PII.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct IdentityValues<'a> {
    pub full_name: &'a str,
    pub email: Option<&'a str>,
    pub phone: Option<&'a str>,
    pub linkedin_url: Option<&'a str>,
    pub tax_id: Option<&'a Digest>,
}

/// The fields of `submitted` that differ from `stored`, in the order of [`IdentityField::ALL`].
/// A field the submission did not give never differs; one the candidate does not hold differs
/// when the submission gave it. Nothing is ever written back to the candidate.
pub fn identity_mismatch(
    submitted: IdentityValues<'_>,
    stored: IdentityValues<'_>,
) -> Vec<IdentityField> {
    fn differs<T: PartialEq>(submitted: Option<T>, stored: Option<T>) -> bool {
        submitted.is_some() && submitted != stored
    }
    IdentityField::ALL
        .iter()
        .copied()
        .filter(|field| match field {
            IdentityField::FullName => submitted.full_name != stored.full_name,
            IdentityField::Email => differs(submitted.email, stored.email),
            IdentityField::Phone => differs(submitted.phone, stored.phone),
            IdentityField::LinkedinUrl => differs(submitted.linkedin_url, stored.linkedin_url),
            IdentityField::TaxId => differs(submitted.tax_id, stored.tax_id),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;

    fn holder() -> impl Strategy<Value = Holder> {
        // A small space, so that holders and recorded holders often coincide.
        (0u128..4, 0i32..3).prop_map(|(id, phone_revision)| Holder {
            candidate_id: CandidateId::from_uuid(Uuid::from_u128(id)),
            phone_revision,
        })
    }

    fn holders() -> impl Strategy<Value = Vec<Holder>> {
        prop::collection::vec(holder(), 0..3)
    }

    fn kind() -> impl Strategy<Value = ProofKind> {
        prop_oneof![Just(ProofKind::Email), Just(ProofKind::Phone)]
    }

    proptest! {
        #[test]
        fn the_decision_ignores_the_order_of_the_holders(
            proven in kind(), mut now in holders(), mut recorded in holders(), newer: bool,
        ) {
            let first = resolve(proven, &now, &recorded, newer);
            now.reverse();
            recorded.reverse();
            prop_assert_eq!(first, resolve(proven, &now, &recorded, newer));
        }

        #[test]
        fn it_attaches_only_to_a_holder_and_for_a_phone_only_to_a_recorded_one(
            proven in kind(), now in holders(), recorded in holders(), newer: bool,
        ) {
            if let Decision::Attach(candidate) = resolve(proven, &now, &recorded, newer) {
                prop_assert!(now.iter().any(|h| h.candidate_id == candidate
                    && (proven == ProofKind::Email || recorded.contains(h))));
            }
        }

        #[test]
        fn it_creates_only_without_a_holder_and_without_a_newer_mark(
            proven in kind(), now in holders(), recorded in holders(), newer: bool,
        ) {
            match resolve(proven, &now, &recorded, newer) {
                Decision::Create => {
                    prop_assert!(now.is_empty());
                    prop_assert!(proven == ProofKind::Email || !newer);
                }
                Decision::Refuse => prop_assert_eq!(proven, ProofKind::Phone),
                Decision::Attach(_) => {}
            }
        }

        #[test]
        fn a_created_candidate_is_never_created_again(
            proven in kind(), recorded in holders(), created in holder(),
        ) {
            let again = resolve(proven, &[created], &recorded, false);
            prop_assert_ne!(again, Decision::Create);
            if proven == ProofKind::Email {
                prop_assert_eq!(again, Decision::Attach(created.candidate_id));
            }
        }

        #[test]
        fn a_mismatch_names_exactly_the_given_fields_that_differ(
            name_a in "[ab]", name_b in "[ab]",
            email_a in prop::option::of("[ab]"), email_b in prop::option::of("[ab]"),
            phone_a in prop::option::of("[ab]"), phone_b in prop::option::of("[ab]"),
            url_a in prop::option::of("[ab]"), url_b in prop::option::of("[ab]"),
        ) {
            let submitted = IdentityValues {
                full_name: &name_a,
                email: email_a.as_deref(),
                phone: phone_a.as_deref(),
                linkedin_url: url_a.as_deref(),
                tax_id: None,
            };
            let stored = IdentityValues {
                full_name: &name_b,
                email: email_b.as_deref(),
                phone: phone_b.as_deref(),
                linkedin_url: url_b.as_deref(),
                tax_id: None,
            };
            let mut expected = Vec::new();
            if name_a != name_b {
                expected.push(IdentityField::FullName);
            }
            for (field, given, held) in [
                (IdentityField::Email, &email_a, &email_b),
                (IdentityField::Phone, &phone_a, &phone_b),
                (IdentityField::LinkedinUrl, &url_a, &url_b),
            ] {
                if given.is_some() && given != held {
                    expected.push(field);
                }
            }
            prop_assert_eq!(identity_mismatch(submitted, stored), expected);
        }
    }
}
