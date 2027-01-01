//! Helpers for request bodies, shared by the routes that take them.

use ats_core::config_version;
use serde::{Deserialize, Deserializer};

use crate::error::{ApiError, FieldError};

/// An optional member that must be non-null when present.
pub(crate) fn non_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// A member that is present, possibly `null`: `Some(None)` for `null`, `Some(Some(_))` for a
/// value. A missing member stays `None` through `#[serde(default)]`.
pub(crate) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `422 expected_version.invalid` for an `expected_version` that is neither `null` nor a
/// version.
pub(crate) fn check_expected_version(expected: &Option<Option<String>>) -> Result<(), ApiError> {
    match expected {
        Some(Some(version)) if !config_version::is_well_formed(version) => {
            Err(ApiError::Validation(vec![FieldError::with_code(
                "/expected_version",
                "expected_version.invalid",
                "Send the version of the configuration that was read, or null for none.",
            )]))
        }
        _ => Ok(()),
    }
}
