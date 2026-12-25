//! The version of a user's access (spec §7.5): an opaque digest of the stored organization role
//! and memberships, so that a user write can refuse a state its caller has not seen. It is
//! computed from the rows on every read, so no writer has to maintain it.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::auth::OrgRole;
use crate::auth::permissions::BusinessUnitRole;
use crate::ids::BusinessUnitId;

/// The version of this role and these memberships: 64 lower-case hex characters. Every stored
/// membership counts, in archived units and with inert roles too.
pub fn access_version(
    org_role: OrgRole,
    memberships: &BTreeMap<BusinessUnitId, BusinessUnitRole>,
) -> String {
    // Role names hold no NUL and a unit ID has a fixed length, so two states never share an
    // input. The map iterates by unit ID.
    let mut hash = Sha256::new();
    hash.update(b"veytor-user-access\0");
    hash.update(org_role.as_str());
    hash.update(b"\0");
    for (unit, role) in memberships {
        hash.update(unit.as_uuid().as_bytes());
        hash.update(role.as_str());
        hash.update(b"\0");
    }
    hex::encode(hash.finalize())
}

/// Whether `value` has the form of an access version.
pub fn is_well_formed(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;

    fn org_roles() -> impl Strategy<Value = OrgRole> {
        prop_oneof![
            Just(OrgRole::Owner),
            Just(OrgRole::Admin),
            Just(OrgRole::Member)
        ]
    }

    fn unit_roles() -> impl Strategy<Value = BusinessUnitRole> {
        prop_oneof![
            Just(BusinessUnitRole::Recruiter),
            Just(BusinessUnitRole::HiringManager),
            Just(BusinessUnitRole::Interviewer),
            Just(BusinessUnitRole::ClientReviewer),
        ]
    }

    /// Few unit IDs, so that two generated states are often equal or one change apart.
    fn states() -> impl Strategy<Value = (OrgRole, BTreeMap<BusinessUnitId, BusinessUnitRole>)> {
        let unit = (0u128..3).prop_map(|n| BusinessUnitId::from_uuid(Uuid::from_u128(n)));
        (
            org_roles(),
            prop::collection::btree_map(unit, unit_roles(), 0..3),
        )
    }

    proptest! {
        #[test]
        fn two_states_share_a_version_exactly_when_they_are_equal(a in states(), b in states()) {
            let (left, right) = (access_version(a.0, &a.1), access_version(b.0, &b.1));
            prop_assert!(is_well_formed(&left));
            prop_assert_eq!(a == b, left == right);
        }
    }

    #[test]
    fn only_64_lower_case_hex_characters_are_well_formed() {
        assert!(is_well_formed(&"0a".repeat(32)));
        for bad in [
            String::new(),
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(64),
            "g".repeat(64),
            "é".repeat(32),
        ] {
            assert!(!is_well_formed(&bad), "{bad:?}");
        }
    }
}
