//! Schema-validated live portfolio, target-mix, and watchlist ingestion with
//! isolated live-store persistence for TerminalQ.
//!
//! Live mode fails closed on malformed, incomplete, oversized, symlink-escaped,
//! or unconfigured local books and never falls back to synthetic demo holdings.

#![forbid(unsafe_code)]

pub mod portfolio_ingest;
pub mod portfolio_store;
pub mod watchlist_ingest;

/// Short identifier of the live crate used in diagnostics and workspace checks.
pub const CRATE_NAME: &str = "terminalq-live";

/// Default maximum UTF-8 payload size accepted for local portfolio, target-mix,
/// and watchlist files (2 MiB).
pub const DEFAULT_MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

pub use portfolio_ingest::{
    IngestError, PortfolioIngestFormat, PortfolioIngestOptions, ValidatedPortfolioBook,
    ValidatedTargetMix, ValidationIssue, ingest_portfolio_file, ingest_target_mix_file,
    parse_portfolio_csv, parse_portfolio_json, parse_rfc4180_csv, parse_target_mix_csv,
    parse_target_mix_json, read_bounded_utf8_file,
};
pub use portfolio_store::{
    BindingAccessMode, ImportPortfolioRequest, LIVE_PORTFOLIO_OPERATION, LIVE_PORTFOLIO_ROOM_ID,
    LiveBookQueryState, LivePortfolioStore, LivePortfolioStoreError, PersistedPortfolioImport,
    PortfolioImportReceipt, PortfolioServiceBinding, validate_vault_ref,
};
pub use watchlist_ingest::{
    ValidatedWatchlist, WatchlistEntry, WatchlistPriority, ingest_watchlist_file,
    parse_watchlist_csv, parse_watchlist_json,
};
