//! Independent reference for the advisory rubric in async screening §7.11.

/// The percentage of criteria with a verified quote, rounded half up.
pub fn score(verified: &[bool]) -> Option<i16> {
    if verified.is_empty() {
        return None;
    }
    let met = verified.iter().filter(|met| **met).count();
    Some((100.0 * met as f64 / verified.len() as f64).round() as i16)
}
