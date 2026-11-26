//! Operating-system adapters: processes, supervision, staging directories,
//! artifact files, the clock and identifiers, the terminal operator, trials,
//! and change grouping. Only the binaries name them; the core reaches them
//! through its ports.

pub mod artifacts;
pub mod grouping;
pub mod process;
pub mod staging;
pub mod supervisor;
pub mod system;
pub mod terminal;
pub mod trials;
