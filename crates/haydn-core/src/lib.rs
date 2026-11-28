//! Haydn core: deterministic engineering facts from exact Git trees.
//!
//! The library holds the domain model, the use cases, and the port traits
//! (`coordinator::ports`, `repository::RepositoryProvider`); the analysis
//! ports live in the `haydn-analysis` crate.
//! Concrete adapters live in the adapter crates; only the binaries choose
//! which adapter implements each port.

pub mod analysis;
pub mod artifacts;
pub mod automation;
pub mod cases;
pub mod catalog;
pub mod checkpoint;
pub mod commands;
pub mod contract;
pub mod coordinator;
pub mod dependencies;
pub mod doctor;
pub mod environment;
pub mod evidence;
pub mod gates;
pub mod generated;
pub mod hooks;
pub mod integrity;
pub mod isolation;
pub mod limits;
pub mod mutation;
pub mod notes;
pub mod outbound;
pub mod output;
pub mod packages;
pub mod performance;
pub mod provider_report;
pub mod receipts;
pub mod redact;
pub mod relay;
pub mod repository;
pub mod repository_metrics;
pub mod repository_syntax;
pub mod review;
pub mod store;
pub mod strict_json;
pub mod subject;
pub mod ticket;
pub mod trace;
pub mod transfer;
pub mod user_config;
pub mod worktree;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
