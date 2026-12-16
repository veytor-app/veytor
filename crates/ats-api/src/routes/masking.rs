//! Passes the PII fields of the people shown in one business unit through the build's
//! [`PiiMasker`] (multi-tenant spec §9.1, consent and privacy spec §4), for one caller. Shared by
//! every response that shows a person: the member directory and candidates.

use ats_core::extensions::pii::{PiiField, PiiMasker, Viewer};
use ats_core::ids::BusinessUnitId;

pub(crate) struct PersonMasker<'a> {
    pub masker: &'a dyn PiiMasker,
    pub viewer: Viewer<'a>,
    pub business_unit: BusinessUnitId,
}

impl PersonMasker<'_> {
    /// Whether the caller sees `field` unmasked. A value is not needed: masking depends on the
    /// viewer, the unit and the field.
    pub fn reveals(&self, field: PiiField) -> bool {
        self.masker
            .mask(self.viewer, self.business_unit, field, "x")
            .into_option()
            .is_some()
    }

    /// The value to serialize as `name`: `None` when masked, with `name` added to
    /// `masked_fields`.
    pub fn field(
        &self,
        field: PiiField,
        name: &'static str,
        value: &str,
        masked_fields: &mut Vec<String>,
    ) -> Option<String> {
        let view = self
            .masker
            .mask(self.viewer, self.business_unit, field, value)
            .into_option();
        if view.is_none() {
            masked_fields.push(name.to_owned());
        }
        view
    }

    /// [`PersonMasker::field`] for a field that may hold no value (a phone never given, or a
    /// field erased by anonymization). `masked_fields` names the field whenever the caller may
    /// not see it, whether or not it holds a value, so it never tells a masked caller whether a
    /// value exists.
    pub fn optional_field(
        &self,
        field: PiiField,
        name: &'static str,
        value: Option<&str>,
        masked_fields: &mut Vec<String>,
    ) -> Option<String> {
        let shown = self.field(field, name, value.unwrap_or_default(), masked_fields);
        value.and(shown)
    }
}
