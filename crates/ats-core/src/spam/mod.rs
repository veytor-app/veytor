//! Suspected spam clusters (analytics and spam spec §8, ADR 0021 A3 and A5): groups of
//! applications that a person reviews. Nothing in this module rejects or moves an application.

pub mod detect;
pub mod model;
pub mod network;
pub(crate) mod privacy;
pub mod rules;
pub mod synthetic_detector;
