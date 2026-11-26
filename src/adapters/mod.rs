//! Driven adapters. Only this tree and `main.rs` (the composition root) may name them;
//! the core reaches them through the ports in `coordinator::ports`, `repository` and `analysis::ports`.

pub mod analysis;
pub mod artifacts;
pub mod git;
pub mod grouping;
pub mod lsp;
pub mod oci;
pub mod process;
pub mod sqlite;
pub mod staging;
pub mod supervisor;
pub mod system;
pub mod terminal;
pub mod trials;
