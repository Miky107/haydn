//! Haydn core: deterministic engineering facts from exact Git trees.
//!
//! The library holds the domain model, the use cases, and the port traits
//! (`coordinator::ports`, `repository::RepositoryProvider`).
//! Concrete adapters live in the adapter crates; only the binaries choose
//! which adapter implements each port.

pub mod agent_text;
pub mod architecture;
pub mod artifacts;
pub mod audit;
pub mod automation;
pub mod autonomy;
pub mod cases;
pub mod checkpoint;
pub mod coldread;
pub mod commands;
pub mod comparability;
pub mod concise;
pub mod contract;
pub mod coordinator;
pub mod coupling;
pub mod debug_tag;
pub mod design;
pub mod detect;
pub mod doctor;
pub mod egress;
pub mod enforcement;
pub mod environment;
pub mod evidence;
pub mod gate_integrity;
pub mod gates;
pub mod generated;
pub mod glossary;
pub mod graph;
pub mod home;
pub mod honest;
pub mod hooks;
pub mod hygiene;
pub mod independence;
pub mod isolation;
pub mod kinds;
pub mod latency;
pub mod lease;
pub mod lessons;
pub mod levers;
pub mod limits;
pub mod memory;
pub mod mutation;
pub mod notes;
pub mod operator;
pub mod outbound;
pub mod output;
pub mod performance;
pub mod playbook;
pub mod protocol;
pub mod quality;
pub mod recall;
pub mod receipts;
pub mod redact;
pub mod reduce;
pub mod reflect;
pub mod relay;
pub mod reports;
pub mod repository;
pub mod research;
pub mod review;
pub mod seeded;
pub mod signals;
pub mod store;
pub mod strict_json;
pub mod subject;
pub mod taste;
pub mod ticket;
pub mod transfer;
pub mod tree_archive;
pub mod triggers;
pub mod user_config;
pub mod weakening;
pub mod worktree;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
