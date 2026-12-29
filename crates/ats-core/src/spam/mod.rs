//! Suspected spam clusters (analytics and spam spec §8, ADR 0021 A3 and A5): groups of
//! applications that a person reviews. Only a person reviewing a cluster can move its applications.

pub mod cursor;
pub mod detect;
pub mod model;
pub mod network;
pub(crate) mod privacy;
pub mod review;
pub mod rules;
pub mod synthetic_detector;
