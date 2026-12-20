#![allow(
    dead_code,
    clippy::too_many_arguments,
    clippy::useless_format,
    clippy::write_literal,
    clippy::derivable_impls,
    clippy::manual_range_contains,
    clippy::if_same_then_else,
    clippy::type_complexity,
    clippy::manual_flatten,
    clippy::needless_range_loop,
    clippy::manual_unwrap_or_default
)]

//! Task-aware context retrieval for offline agent handoffs.
//!
//! Given an upcoming task, this module deterministically retrieves the
//! smallest useful set of project knowledge from local SQLite telemetry:
//! verified commands, user constraints, file activity, historical errors
//! and recoveries, task objectives, indexed instruction files, and (when
//! present) `project_memory` rows. Retrieval is strictly scoped to the
//! canonical project, uses lexical scoring only (no vector database),
//! keeps unknown evidence unknown, and redacts secret-like values while
//! preserving repo-relative paths.
//!
//! Ranking outcomes are always explained: every returned item carries
//! human-readable `ranking_reasons` and inspectable evidence refs.

pub mod assembler;
pub mod eval;
pub mod query;
pub mod ranker;
pub(crate) mod recipe;
pub(crate) mod symbols;

#[cfg(test)]
pub(crate) mod tests;

#[allow(unused_imports)]
pub use assembler::{
    assemble_task_handoff, render_handoff_markdown, AssembledHandoff, AssemblyStats, HandoffEntry,
    HandoffSection,
};
#[allow(unused_imports)]
pub use eval::{
    evaluate_retrieval, load_retrieval_fixture, RetrievalEvalQuery, RetrievalEvalResult,
};
pub(crate) use recipe::recorded_recipes;
pub(crate) use symbols::name_stems;

#[allow(unused_imports)]
pub use query::{
    retrieve_context, tokenize, ContextBudget, ContextItem, ContextQuery, RetrievedContext,
};

/// Version of the retrieval + ranking + assembly pipeline. Bump when
/// scoring or selection behavior changes.
pub const CONTEXT_RETRIEVAL_VERSION: &str = "3";
