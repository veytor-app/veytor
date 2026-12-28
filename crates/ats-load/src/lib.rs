//! The shared volume harness (spec `docs/specs/pipeline-and-scorecards.md` §7.9).
//!
//! A scenario seeds a profile in SQL from a fixed seed, drives the built API with a fixed number
//! of operations from 50 people at work, and compares the server-side p95 of every operation with
//! the budgets file of the scenario. `.github/workflows/volume.yml` runs it on a
//! schedule and on demand; it is never part of the pull request gate.

pub mod api;
pub mod budgets;
pub mod cpu;
pub mod daily;
pub mod locks;
pub mod paced;
pub mod probe;
pub mod report;
pub mod rng;
pub mod run;
pub mod scenario;
pub mod stats;
