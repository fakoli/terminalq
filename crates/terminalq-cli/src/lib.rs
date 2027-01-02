//! TerminalQ CLI library modules used by the `tq` binary and its integration tests.

#![forbid(unsafe_code)]

pub mod backup;
pub mod config;
pub mod diagnose;
pub mod edgar_bulk;
pub mod portfolio_import;
pub mod privacy_admin;
pub mod setup;
pub mod start;

/// Binary name installed by Cargo.
pub const BINARY_NAME: &str = "tq";
