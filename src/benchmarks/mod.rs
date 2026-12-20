//! Palinex Benchmark Studio & Live Arena backend.
//!
//! Modules:
//! - `schema`: shared JSON/DB types and portable export format.
//! - `verifiers`: deterministic Rust verifiers + task validation gate.
//! - `builder`: CRUD, NL/session generation, import/export.
//! - `runner`: concurrent multi-model arena runner + mock provider.
//! - `harness`: tasks run by a coding agent on this computer.
//! - `leaderboard`: aggregation, workload-weighted pass rate, recommendations.
//! - `api`: Axum sub-router (`routes()`).

use anyhow::Result;
use rusqlite::Connection;

pub mod agent_loop;
pub mod api;
pub mod attribution;
pub mod builder;
pub mod grounded;
pub mod harness;
pub mod leaderboard;
pub mod model_advisor;
pub mod python_exec;
pub mod runner;
pub mod schema;
pub mod suite_builder;
pub mod templates;
pub mod verifiers;

pub const CONTEXT_AB_MIGRATION: &str = include_str!("../../migrations/009_context_ab.sql");

/// Apply the Context A/B Arena migration (`009_context_ab.sql`) idempotently.
pub fn apply_ab_migration(conn: &Connection) -> Result<()> {
    conn.execute_batch(CONTEXT_AB_MIGRATION)?;
    Ok(())
}
