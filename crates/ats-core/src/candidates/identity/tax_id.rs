//! The person tax ID (ADR 0010 section 2): validated and normalized by the Country Pack, never
//! stored.

use std::fmt;

use crate::country_packs::{
    CountryCode, CountryPackRegistry, TaxIdError, TaxIdKind, TaxIdSubject,
};

/// A validated person tax ID: its kind, and the value the pack normalized. `Debug` shows the kind
/// only.
#[derive(Clone, PartialEq, Eq)]
pub struct PersonTaxId {
    kind: TaxIdKind,
    normalized: String,
}

impl PersonTaxId {
    pub fn kind(&self) -> TaxIdKind {
        self.kind
    }

    /// The pack's normalized value, for the digest and nothing else.
    pub fn normalized(&self) -> &str {
        &self.normalized
    }
}

impl fmt::Debug for PersonTaxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersonTaxId")
            .field("kind", &self.kind)
            .field("normalized", &"[REDACTED]")
            .finish()
    }
}

/// Validates `input` as a tax ID of the person kind `kind_id` (such as `cpf`) in `country`, with
/// the pack of `country`, checksum included. A kind that is unknown, not a person's, or not used
/// in `country` is [`TaxIdError::UnsupportedKind`].
pub fn normalize_person_tax_id(
    country: CountryCode,
    kind_id: &str,
    input: &str,
) -> Result<PersonTaxId, TaxIdError> {
    let pack = CountryPackRegistry::for_country(country);
    let kind = pack
        .tax_id_kinds(country)
        .iter()
        .copied()
        .find(|kind| kind.subject() == TaxIdSubject::Person && kind.as_str() == kind_id)
        .ok_or(TaxIdError::UnsupportedKind)?;
    let tax_id = pack.validate_tax_id(country, kind, input)?;
    Ok(PersonTaxId {
        kind,
        normalized: tax_id.normalized().to_owned(),
    })
}
