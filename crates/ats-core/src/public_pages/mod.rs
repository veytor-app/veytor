//! What `ats-api` serves as HTML under `/careers/` (ADR 0025): the escaping of stored values and
//! the built web app shell that the pages are inserted into, and what each page holds.

pub mod discovery;
pub mod escape;
pub mod pages;
pub mod shell;
