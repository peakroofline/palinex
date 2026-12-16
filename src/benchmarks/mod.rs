//! Palinex Benchmark Studio & Live Arena backend.
//!
//! Modules:
//! - `schema`: shared JSON/DB types and portable export format.
//! - `verifiers`: deterministic Rust verifiers + task validation gate.
//! - `builder`: CRUD, NL/session generation, import/export.
//! - `runner`: concurrent multi-model arena runner + mock provider.
//! - `leaderboard`: aggregation, workload-weighted pass rate, recommendations.
//! - `api`: Axum sub-router (`routes()`).

pub mod api;
pub mod builder;
pub mod leaderboard;
pub mod runner;
pub mod schema;
pub mod verifiers;
