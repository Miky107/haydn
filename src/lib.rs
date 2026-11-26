//! Haydn core: deterministic engineering facts from exact Git trees.
//!
//! The library holds the domain model, the use cases, and the port traits
//! (`coordinator::ports`, `analysis::ports`, `repository::RepositoryProvider`).
//! Concrete adapters live in `adapters`; only the binary in `main.rs` chooses
//! which adapter implements each port.

pub mod adapters;
pub mod analysis;
pub mod artifacts;
pub mod cases;
pub mod checkpoint;
pub mod commands;
pub mod complexity_protocol;
pub mod contract;
pub mod coordinator;
pub mod dependencies;
pub mod generated;
pub mod limits;
pub mod output;
pub mod packages;
pub mod performance;
pub mod provider_report;
pub mod repository;
pub mod repository_metrics;
pub mod repository_syntax;
pub mod review;
pub mod source;
pub mod store;
pub mod strict_json;
pub mod subject;
pub mod syntax_protocol;
pub mod transfer;
pub mod unit_protocol;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
