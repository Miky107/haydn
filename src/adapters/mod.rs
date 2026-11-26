//! Driven adapters not yet in their own crate. Only the binaries name them;
//! the core reaches them through the ports in `coordinator::ports`,
//! `repository` and `haydn_analysis::ports`.

pub mod analysis;
pub mod git;
pub mod lsp;
pub mod oci;
pub mod sqlite;
