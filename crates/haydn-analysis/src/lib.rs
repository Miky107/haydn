//! Haydn analysis: the ports the core reads evidence through, the pure
//! definition, symbol, and reconciliation logic behind them, and the wire
//! protocols of the bundled providers. It depends on no other Haydn crate.

pub mod complexity_protocol;
pub mod definitions;
pub mod ports;
pub mod reconcile;
pub mod source;
pub mod symbols;
pub mod syntax_protocol;
pub mod unit_protocol;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
