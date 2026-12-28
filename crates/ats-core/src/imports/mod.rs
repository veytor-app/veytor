//! The migration importer (migration importer spec, ADR 0024): the file reader ([`reader`],
//! §6.1), the mapping suggestions ([`suggest`], §6.2), the types of a batch and its rows
//! ([`model`]), the one function that ends a batch ([`finish`]) and the candidate data of the
//! rows ([`privacy`], §7.9). The stored rows are read and written by [`crate::repo::imports`].

mod end;
pub mod model;
pub(crate) mod privacy;
pub mod reader;
mod suggest;

pub use end::finish;
pub use suggest::{Target, suggest};
