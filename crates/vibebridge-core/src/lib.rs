//! Core pure-Rust domain logic for VibeBridge.
//!
//! All pure types, pack loading/merging, repo radar, vocabulary mastery ledger,
//! shadow checkpoints, and frontline prompt transpilation live here, isolated
//! from ACP transport and CLI I/O glue.

pub mod checkpoint;
pub mod config;
pub mod ledger;
pub mod packs;
pub mod radar;
pub mod session;
pub mod transpiler;
