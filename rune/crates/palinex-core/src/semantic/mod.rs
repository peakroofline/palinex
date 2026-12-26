//! Semantic programming intelligence pipeline.
//!
//! Raw indexed events -> provenance filtering -> candidate task segmentation ->
//! compact evidence -> local redaction -> structured inference -> schema and
//! evidence validation -> persistent task inventory -> cross-task findings.

pub mod api;
pub mod cache;
pub mod config;
pub mod cross_task;
pub mod demo;
pub mod fixtures;
pub mod mock;
pub mod pipeline;
pub mod prompt;
pub mod schema;

#[cfg(test)]
mod tests;
