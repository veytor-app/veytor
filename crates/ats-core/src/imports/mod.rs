//! The migration importer (migration importer spec). This module holds its pure parts: the file
//! reader ([`reader`], §6.1) and the mapping suggestions ([`suggest`], §6.2).

pub mod reader;
mod suggest;

pub use suggest::{Target, suggest};
