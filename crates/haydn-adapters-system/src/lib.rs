//! Operating-system adapters: processes, supervision, staging directories,
//! artifact files, host-process execution, the clock and identifiers, the
//! terminal operator, trials, provider approvals (a file for tests, GitHub
//! through `gh`), change grouping, directory catalogs, version probes, the
//! user config file, and receipt signing (SSH signatures, plus a fake
//! signer for tests). Only the binaries name them; the core reaches them
//! through its ports.

pub mod approvals;
pub mod artifacts;
pub mod catalogs;
pub mod config;
mod confine;
pub mod github;
pub mod gitlab;
pub mod grouping;
pub mod host;
pub mod load;
pub mod probes;
pub mod process;
pub mod signing;
pub mod staging;
pub mod supervisor;
pub mod system;
pub mod terminal;
pub mod trials;
