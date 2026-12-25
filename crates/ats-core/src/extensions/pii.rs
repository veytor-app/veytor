//! The PII masking seam (spec §9.1, ADR 0003 §5).
//!
//! Response serializers pass every PII field of a person shown in a business unit through the
//! build's [`PiiMasker`] before the value is written. The Community implementation,
//! [`CommunityMasker`], returns every value unchanged: the role that triggers masking
//! (`client_reviewer`) cannot be granted there. The Enterprise implementation is composed only
//! by the Enterprise binary.
//!
//! A masked value never leaves the server: the serializer writes `null` and lists the field in
//! the object's `masked_fields`, and neither the value nor the [`FieldView`] that carries it is
//! ever logged.

use std::collections::BTreeMap;
use std::fmt;

use crate::auth::permissions::BusinessUnitRole;
use crate::ids::BusinessUnitId;

/// A PII field of a person (spec §9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PiiField {
    FullName,
    Email,
    Phone,
    PostalAddress,
    PersonalTaxId,
    BirthDate,
    ProfileUrl,
    /// The pay and contract types a candidate wants.
    JobPreferences,
}

impl PiiField {
    pub const ALL: [Self; 8] = [
        Self::FullName,
        Self::Email,
        Self::Phone,
        Self::PostalAddress,
        Self::PersonalTaxId,
        Self::BirthDate,
        Self::ProfileUrl,
        Self::JobPreferences,
    ];
}

/// What a viewer may see of one PII field.
#[derive(Clone, PartialEq, Eq)]
pub enum FieldView {
    /// The value to write, possibly shortened (a full name shows the given name and the initial
    /// of the last name to a masked viewer).
    Visible(String),
    /// Written as `null`, with the field listed in `masked_fields`.
    Masked,
}

impl FieldView {
    /// The value to serialize: `None` when masked.
    pub fn into_option(self) -> Option<String> {
        match self {
            Self::Visible(value) => Some(value),
            Self::Masked => None,
        }
    }
}

impl fmt::Debug for FieldView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Personal data: never in a log line or a panic message.
        match self {
            Self::Visible(_) => f.write_str("Visible([REDACTED])"),
            Self::Masked => f.write_str("Masked"),
        }
    }
}

/// Who reads a person's fields: the part of the caller's `AuthContext` that masking depends on,
/// the business unit role the caller acts with in each unit. Owners, admins, and
/// organization-wide keys act in every unit through their organization role and have no unit
/// role.
#[derive(Debug, Clone, Copy)]
pub struct Viewer<'a> {
    unit_roles: &'a BTreeMap<BusinessUnitId, BusinessUnitRole>,
}

impl<'a> Viewer<'a> {
    /// A viewer with these business unit roles (empty for owners and admins).
    pub fn new(unit_roles: &'a BTreeMap<BusinessUnitId, BusinessUnitRole>) -> Self {
        Self { unit_roles }
    }

    /// The viewer's business unit role in `business_unit`, if it acts there through one.
    pub fn role_in(&self, business_unit: BusinessUnitId) -> Option<BusinessUnitRole> {
        self.unit_roles.get(&business_unit).copied()
    }
}

/// Decides, per viewer, unit, and field, what a response may carry of a person's PII.
pub trait PiiMasker: Send + Sync + fmt::Debug {
    /// The view of `value`, the `field` of a person shown in `business_unit`, for `viewer`.
    fn mask(
        &self,
        viewer: Viewer<'_>,
        business_unit: BusinessUnitId,
        field: PiiField,
        value: &str,
    ) -> FieldView;

    /// Whether `viewer` sees every one of `fields` of a person shown in `business_unit` in full:
    /// a value-free question, so a search over those fields answers the same whatever the
    /// stored values are (spec `pipeline-and-scorecards` §7.11, ADR 0008 §6). It fails closed:
    /// a masker that does not answer it reveals nothing.
    fn reveals(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        _fields: &[PiiField],
    ) -> bool {
        false
    }
}

/// The Community masker: every value is visible, unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommunityMasker;

impl PiiMasker for CommunityMasker {
    fn mask(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        _field: PiiField,
        value: &str,
    ) -> FieldView {
        FieldView::Visible(value.to_owned())
    }

    fn reveals(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        _fields: &[PiiField],
    ) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn unit_role() -> impl Strategy<Value = Option<BusinessUnitRole>> {
        prop::option::of(prop::sample::select(BusinessUnitRole::ALL.to_vec()))
    }

    proptest! {
        /// Spec §9.1 in the Community build: for any viewer (an owner or admin without unit
        /// roles, or a member with any role in the unit, `client_reviewer` included), any field,
        /// and any value, the value is returned unchanged.
        #[test]
        fn the_community_masker_returns_every_value_unchanged(
            role in unit_role(),
            other_role in unit_role(),
            field in prop::sample::select(PiiField::ALL.to_vec()),
            value in any::<String>(),
        ) {
            let unit = BusinessUnitId::new();
            let mut roles = BTreeMap::new();
            if let Some(role) = role {
                roles.insert(unit, role);
            }
            if let Some(other_role) = other_role {
                roles.insert(BusinessUnitId::new(), other_role);
            }
            let view = CommunityMasker.mask(Viewer::new(&roles), unit, field, &value);
            prop_assert_eq!(view, FieldView::Visible(value));
        }
    }

    /// A masker that implements only `mask` reveals nothing: the default answer fails closed.
    #[derive(Debug)]
    struct MaskOnly;

    impl PiiMasker for MaskOnly {
        fn mask(
            &self,
            _viewer: Viewer<'_>,
            _business_unit: BusinessUnitId,
            _field: PiiField,
            value: &str,
        ) -> FieldView {
            FieldView::Visible(value.to_owned())
        }
    }

    proptest! {
        /// Spec §7.11: the Community masker reveals every field to every viewer, and a masker
        /// that does not answer the question reveals none, whatever it shows.
        #[test]
        fn reveals_is_true_for_the_community_masker_and_false_by_default(
            role in unit_role(),
            fields in prop::collection::vec(prop::sample::select(PiiField::ALL.to_vec()), 0..4),
        ) {
            let unit = BusinessUnitId::new();
            let mut roles = BTreeMap::new();
            if let Some(role) = role {
                roles.insert(unit, role);
            }
            prop_assert!(CommunityMasker.reveals(Viewer::new(&roles), unit, &fields));
            prop_assert!(!MaskOnly.reveals(Viewer::new(&roles), unit, &fields));
        }
    }

    #[test]
    fn a_field_view_never_shows_its_value_in_debug_output() {
        let view = FieldView::Visible("ana@example.com".to_owned());
        assert_eq!(format!("{view:?}"), "Visible([REDACTED])");
        assert_eq!(view.into_option().as_deref(), Some("ana@example.com"));
        assert_eq!(FieldView::Masked.into_option(), None);
    }

    #[test]
    fn a_viewer_reports_its_role_per_unit() {
        let unit = BusinessUnitId::new();
        let roles = BTreeMap::from([(unit, BusinessUnitRole::ClientReviewer)]);
        let viewer = Viewer::new(&roles);
        assert_eq!(viewer.role_in(unit), Some(BusinessUnitRole::ClientReviewer));
        assert_eq!(viewer.role_in(BusinessUnitId::new()), None);
    }
}
