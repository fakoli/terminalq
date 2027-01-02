//! Opt-in offline and rate-limited bulk sync CLI for SEC EDGAR nightly
//! `companyfacts.zip` archives (PRD-12 R003 / D002 / D003).
//!
//! Uses a bounded pure-Rust ZIP reader (`miniz_oxide` + `crc32fast`, zero C
//! FFI, zero unsafe code) and indexes normalized company facts idempotently
//! into `<home>/live/cache/edgar_bulk.sqlite3` inside a single atomic
//! transaction per archive so truncated or corrupt inputs never cause partial
//! corruption.

#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use terminalq_live::adapters::sec_xbrl::{
    DEFAULT_MAX_COMPANYFACTS_BYTES, normalize_companyfacts_json_bounded,
};
use terminalq_live::archival_cache::DEFAULT_ARCHIVAL_CACHE_CAP_BYTES;
use terminalq_live::rate_limit::{
    EgressRateLimiter, RateLimitConfig, SEC_USER_AGENT_ENV_VAR, SecUserAgent, is_sec_gov_host,
};
use tokio::time::Instant as TokioInstant;

pub const USAGE: &str = "\
SEC EDGAR bulk companyfacts sync (live mode only)\n\n\
Usage:\n\
  tq edgar sync-bulk --archive <PATH> [--home <PATH>] [--mode live] [--cache-cap-bytes <N>] [--json]\n\
  tq edgar sync-bulk --download [--home <PATH>] [--mode live] [--cache-cap-bytes <N>] [--json]\n\n\
Options:\n\
  --archive <PATH>        Index a local offline companyfacts.zip (no network, no User-Agent needed)\n\
  --download              Politely download nightly companyfacts.zip (requires TERMINALQ_SEC_USER_AGENT)\n\
  --home <PATH>           Workspace home override ($TERMINALQ_HOME or ~/.terminalq-standalone)\n\
  --mode live             Explicitly select live mode (overrides TERMINALQ_MODE=synthetic)\n\
  --cache-cap-bytes <N>   Hard storage cap in bytes (default: 10737418240 / 10 GiB)\n\
  --json                  Emit machine-readable JSON summary";

/// Canonical SEC nightly bulk `companyfacts.zip` archive URL.
pub const SEC_BULK_COMPANYFACTS_URL: &str =
    "https://www.sec.gov/Archives/edgar/daily-index/xbrl/companyfacts.zip";
/// Default maximum archive file size (2 GiB).
pub const DEFAULT_MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum number of ZIP central-directory entries accepted.
pub const MAX_BULK_ENTRIES: usize = 50_000;
/// Maximum decompressed bytes per individual company JSON entry (32 MiB).
pub const MAX_ENTRY_DECOMPRESSED_BYTES: usize = DEFAULT_MAX_COMPANYFACTS_BYTES;
/// Maximum ZIP End-of-Central-Directory search window (65 KiB comment + 22-byte EOCD).
const MAX_EOCD_SCAN_BYTES: u64 = 65_535 + 22;
const EOCD_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
const CD_SIGNATURE: u32 = 0x0201_4b50;
const LFH_SIGNATURE: u32 = 0x0403_4b50;
const MAX_CENTRAL_DIRECTORY_BYTES: u64 = 64 * 1024 * 1024;
const DEFLATE_FRAMING_HEADROOM_BYTES: u64 = 65_536;

/// Machine-readable report emitted by `tq edgar sync-bulk`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkSyncReport {
    pub ok: bool,
    pub source_kind: String,
    pub db_path: String,
    pub archive_bytes: u64,
    pub archive_sha256: String,
    pub companies_indexed: u64,
    pub companies_skipped: u64,
    pub decompressed_bytes: u64,
    pub cache_cap_bytes: u64,
}

#[derive(Debug)]
enum SyncSource {
    Archive(PathBuf),
    Download,
}

#[derive(Debug)]
struct ParsedArgs {
    source: SyncSource,
    mode_explicit_live: bool,
    home: Option<PathBuf>,
    cache_cap_bytes: u64,
    json: bool,
}

/// Drop guard removing temporary download files inside the workspace cache dir.
struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug)]
struct ZipEntry {
    name: String,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

/// CLI entrypoint for `tq edgar ...` (receives arguments after `edgar`).
pub fn run_cli(args: &[String]) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "--help" | "-h" | "help") {
        println!("{USAGE}");
        return 0;
    }
    if args[0] != "sync-bulk" {
        eprintln!("error: unknown edgar subcommand {:?}", args[0]);
        eprintln!("{USAGE}");
        return 2;
    }
    let parsed = match parse_sync_args(&args[1..]) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 2;
        }
    };

    if !parsed.mode_explicit_live {
        let raw_env_mode = match std::env::var_os("TERMINALQ_MODE") {
            None => None,
            Some(os) => match os.into_string() {
                Ok(s) => Some(s),
                Err(_) => {
                    eprintln!(
                        "error: TERMINALQ_MODE is not valid UTF-8; use live or pass --mode live"
                    );
                    return 2;
                }
            },
        };
        if let Err(msg) = resolve_live_mode_from_raw(false, raw_env_mode.as_deref()) {
            eprintln!("error: {msg}");
            return 2;
        }
    }

    let home = match parsed.home {
        Some(h) => h,
        None => match std::env::var("TERMINALQ_HOME") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
            _ => match std::env::var("HOME") {
                Ok(h) if !h.trim().is_empty() => PathBuf::from(h).join(".terminalq-standalone"),
                _ => {
                    eprintln!("error: cannot resolve workspace home; pass --home <PATH>");
                    return 2;
                }
            },
        },
    };

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: failed to initialize async runtime: {e}");
            return 1;
        }
    };

    let res = rt.block_on(async {
        match &parsed.source {
            SyncSource::Download => {
                // Fail closed BEFORE touching disk or network when SEC identity is missing/invalid.
                let sec_ua = SecUserAgent::from_env().map_err(|err| {
                    format!("{SEC_USER_AGENT_ENV_VAR} required for --download: {err}")
                })?;
                let cache_dir = home.join("live").join("cache");
                fs::create_dir_all(&cache_dir)
                    .map_err(|e| format!("cannot create {}: {e}", cache_dir.display()))?;
                let tmp_path = cache_dir.join(format!(
                    "companyfacts-{}-{}.zip.part",
                    std::process::id(),
                    now_nanos()
                ));
                let _tmp_guard = TempFileGuard::new(tmp_path.clone());
                download_bulk_archive(
                    SEC_BULK_COMPANYFACTS_URL,
                    &tmp_path,
                    &sec_ua,
                    parsed.cache_cap_bytes.min(DEFAULT_MAX_ARCHIVE_BYTES),
                )
                .await?;
                sync_archive_to_sqlite(&tmp_path, &cache_dir, parsed.cache_cap_bytes, "download")
                    .await
            }
            SyncSource::Archive(archive_path) => {
                let cache_dir = home.join("live").join("cache");
                sync_archive_to_sqlite(archive_path, &cache_dir, parsed.cache_cap_bytes, "archive")
                    .await
            }
        }
    });

    match res {
        Ok(report) => {
            if parsed.json {
                match serde_json::to_string(&report) {
                    Ok(line) => println!("{line}"),
                    Err(e) => {
                        eprintln!("error: failed to serialize JSON report: {e}");
                        return 1;
                    }
                }
            } else {
                println!(
                    "edgar sync-bulk complete: source={} indexed={} skipped={} archive_bytes={} db={}",
                    report.source_kind,
                    report.companies_indexed,
                    report.companies_skipped,
                    report.archive_bytes,
                    report.db_path
                );
            }
            0
        }
        Err(msg) => {
            eprintln!("error: edgar sync-bulk failed: {msg}");
            1
        }
    }
}

fn resolve_live_mode_from_raw(
    mode_explicit_live: bool,
    env_mode: Option<&str>,
) -> Result<(), String> {
    if mode_explicit_live {
        return Ok(());
    }
    match env_mode.map(str::trim) {
        None | Some("") | Some("live") => Ok(()),
        Some("synthetic") => Err(
            "TERMINALQ_MODE=synthetic is forbidden for tq edgar sync-bulk; pass --mode live (zero writes or network requests performed)".to_owned(),
        ),
        Some(other) => Err(format!(
            "invalid TERMINALQ_MODE value {other:?}; use live or pass --mode live"
        )),
    }
}

fn parse_sync_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut archive: Option<PathBuf> = None;
    let mut download = false;
    let mut mode_explicit_live = false;
    let mut home: Option<PathBuf> = None;
    let mut cache_cap_bytes = DEFAULT_ARCHIVAL_CACHE_CAP_BYTES;
    let mut json = false;
    let mut idx = 0usize;

    while idx < args.len() {
        match args[idx].as_str() {
            "--download" => {
                download = true;
                idx += 1;
            }
            "--json" => {
                json = true;
                idx += 1;
            }
            "--archive" => {
                let val = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --archive".to_owned())?;
                if val.trim().is_empty() {
                    return Err("empty value for --archive".to_owned());
                }
                archive = Some(PathBuf::from(val));
                idx += 2;
            }
            "--home" => {
                let val = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --home".to_owned())?;
                if val.trim().is_empty() {
                    return Err("empty value for --home".to_owned());
                }
                home = Some(PathBuf::from(val));
                idx += 2;
            }
            "--cache-cap-bytes" => {
                let val = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --cache-cap-bytes".to_owned())?;
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid integer for --cache-cap-bytes: {val:?}"))?;
                if parsed == 0 {
                    return Err("--cache-cap-bytes must be > 0".to_owned());
                }
                cache_cap_bytes = parsed;
                idx += 2;
            }
            "--mode" => {
                let val = args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value for --mode".to_owned())?;
                if val != "live" {
                    return Err(
                        "tq edgar sync-bulk operates only on live/cache storage (--mode live)"
                            .to_owned(),
                    );
                }
                mode_explicit_live = true;
                idx += 2;
            }
            other => return Err(format!("unknown option {other:?}")),
        }
    }

    let source = match (archive, download) {
        (Some(_), true) => {
            return Err("specify either --archive <PATH> or --download, not both".to_owned());
        }
        (Some(path), false) => SyncSource::Archive(path),
        (None, true) => SyncSource::Download,
        (None, false) => {
            return Err("either --archive <PATH> or --download is required".to_owned());
        }
    };

    Ok(ParsedArgs {
        source,
        mode_explicit_live,
        home,
        cache_cap_bytes,
        json,
    })
}

async fn download_bulk_archive(
    url: &str,
    dest: &Path,
    sec_ua: &SecUserAgent,
    max_bytes: u64,
) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("bulk SEC download requires https://".to_owned());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "bulk SEC URL missing host".to_owned())?
        .to_owned();
    if !is_sec_gov_host(&host) {
        return Err(format!(
            "refusing to send SEC identity to non-sec.gov host {host}"
        ));
    }

    let limiter = EgressRateLimiter::new(RateLimitConfig::default())
        .map_err(|e| format!("rate limiter init failed: {e}"))?;
    limiter
        .acquire(&host, TokioInstant::now() + Duration::from_secs(30))
        .await
        .map_err(|e| format!("SEC rate limit slot unavailable: {e}"))?;

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .user_agent(sec_ua.as_str())
        .build()
        .map_err(|e| format!("HTTP client build failed: {e}"))?;

    let mut resp = client
        .get(parsed)
        .header("Accept", "application/zip, application/octet-stream")
        .send()
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "SEC bulk download returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    if let Some(cl) = resp.content_length() {
        if cl > max_bytes {
            return Err(format!(
                "bulk archive Content-Length ({cl} bytes) exceeds cap ({max_bytes} bytes)"
            ));
        }
    }

    let mut file = File::create(dest).map_err(|e| format!("cannot create temp archive: {e}"))?;
    let mut written = 0u64;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("stream read failed: {e}"))?
    {
        written = written.saturating_add(chunk.len() as u64);
        if written > max_bytes {
            return Err(format!(
                "bulk archive exceeded maximum allowed {max_bytes} bytes"
            ));
        }
        file.write_all(&chunk)
            .map_err(|e| format!("temp archive write failed: {e}"))?;
    }
    file.sync_all()
        .map_err(|e| format!("temp archive sync failed: {e}"))?;
    limiter.record_success(&host);
    Ok(())
}

/// Validates and indexes a local `companyfacts.zip` into
/// `<cache_dir>/edgar_bulk.sqlite3` inside a single atomic SQLite transaction.
pub async fn sync_archive_to_sqlite(
    archive_path: &Path,
    cache_dir: &Path,
    cache_cap_bytes: u64,
    source_kind: &str,
) -> Result<BulkSyncReport, String> {
    let meta = fs::symlink_metadata(archive_path)
        .map_err(|e| format!("cannot inspect archive {}: {e}", archive_path.display()))?;
    if meta.file_type().is_symlink() {
        return Err("archive path must not be a symlink".to_owned());
    }
    if !meta.is_file() {
        return Err("archive path must be a regular file".to_owned());
    }
    let archive_bytes = meta.len();
    let max_archive = DEFAULT_MAX_ARCHIVE_BYTES.min(cache_cap_bytes);
    if archive_bytes == 0 {
        return Err("archive file is empty".to_owned());
    }
    if archive_bytes > max_archive {
        return Err(format!(
            "archive size ({archive_bytes} bytes) exceeds cap ({max_archive} bytes)"
        ));
    }

    let archive_sha256 = sha256_file(archive_path)?;
    let mut file =
        File::open(archive_path).map_err(|e| format!("cannot open archive file: {e}"))?;
    let entries = read_zip_central_directory(&mut file, archive_bytes)?;

    fs::create_dir_all(cache_dir)
        .map_err(|e| format!("cannot create cache dir {}: {e}", cache_dir.display()))?;
    let db_path = cache_dir.join("edgar_bulk.sqlite3");

    let connect_opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(connect_opts)
        .await
        .map_err(|e| format!("cannot open bulk SQLite index: {e}"))?;

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS edgar_bulk_companies (
            cik TEXT PRIMARY KEY,
            entity_name TEXT NOT NULL,
            source_entry TEXT NOT NULL,
            raw_sha256 TEXT NOT NULL,
            normalized_json TEXT NOT NULL,
            annual_count INTEGER NOT NULL,
            quarterly_count INTEGER NOT NULL,
            has_ttm INTEGER NOT NULL,
            indexed_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS edgar_bulk_runs (
            run_id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_kind TEXT NOT NULL,
            archive_sha256 TEXT NOT NULL,
            companies_indexed INTEGER NOT NULL,
            companies_skipped INTEGER NOT NULL,
            started_at TEXT NOT NULL,
            completed_at TEXT NOT NULL
        );
        "#,
    )
    .execute(&pool)
    .await
    .map_err(|e| format!("schema init failed: {e}"))?;

    let started_at = now_rfc3339();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| format!("failed to start transaction: {e}"))?;

    let mut companies_indexed = 0u64;
    let mut companies_skipped = 0u64;
    let mut total_decompressed = 0u64;
    let existing_disk_bytes = sqlite_family_bytes(&db_path);
    if existing_disk_bytes > cache_cap_bytes {
        let _ = tx.rollback().await;
        return Err(format!(
            "existing bulk SQLite storage ({existing_disk_bytes} bytes) already exceeds cache cap ({cache_cap_bytes} bytes)"
        ));
    }

    for entry in &entries {
        if !entry.name.to_ascii_lowercase().ends_with(".json") {
            companies_skipped += 1;
            continue;
        }
        let max_entry = MAX_ENTRY_DECOMPRESSED_BYTES.min(
            usize::try_from(cache_cap_bytes.saturating_sub(total_decompressed))
                .unwrap_or(usize::MAX),
        );
        if max_entry == 0 {
            let _ = tx.rollback().await;
            return Err("decompressed archive payload exceeded cache cap".to_owned());
        }
        let bytes = match read_zip_entry_bytes(&mut file, archive_bytes, entry, max_entry) {
            Ok(b) => b,
            Err(err) => {
                let _ = tx.rollback().await;
                return Err(format!("entry '{}' rejected: {err}", entry.name));
            }
        };
        total_decompressed = total_decompressed.saturating_add(bytes.len() as u64);
        if total_decompressed > cache_cap_bytes {
            let _ = tx.rollback().await;
            return Err(format!(
                "decompressed bytes ({total_decompressed}) exceeded cache cap ({cache_cap_bytes})"
            ));
        }

        let raw_json = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => {
                let _ = tx.rollback().await;
                return Err(format!("entry '{}' is not valid UTF-8", entry.name));
            }
        };
        let raw_sha256 = sha256_hex(raw_json.as_bytes());
        let facts =
            match normalize_companyfacts_json_bounded(&raw_json, DEFAULT_MAX_COMPANYFACTS_BYTES) {
                Ok(f) => f,
                Err(err) => {
                    let _ = tx.rollback().await;
                    return Err(format!(
                        "entry '{}' failed companyfacts normalization: {err}",
                        entry.name
                    ));
                }
            };
        let normalized_json = serde_json::to_string(&facts)
            .map_err(|e| format!("failed to serialize normalized facts: {e}"))?;

        let indexed_at = now_rfc3339();
        let annual_count = i64::try_from(facts.annual.len()).unwrap_or(i64::MAX);
        let quarterly_count = i64::try_from(facts.quarterly.len()).unwrap_or(i64::MAX);
        let has_ttm = i64::from(facts.ttm.is_some());

        sqlx::query(
            r#"
            INSERT INTO edgar_bulk_companies (
                cik, entity_name, source_entry, raw_sha256, normalized_json,
                annual_count, quarterly_count, has_ttm, indexed_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(cik) DO UPDATE SET
                entity_name     = excluded.entity_name,
                source_entry    = excluded.source_entry,
                raw_sha256      = excluded.raw_sha256,
                normalized_json = excluded.normalized_json,
                annual_count    = excluded.annual_count,
                quarterly_count = excluded.quarterly_count,
                has_ttm         = excluded.has_ttm,
                indexed_at      = excluded.indexed_at
            "#,
        )
        .bind(&facts.cik)
        .bind(&facts.entity_name)
        .bind(&entry.name)
        .bind(&raw_sha256)
        .bind(&normalized_json)
        .bind(annual_count)
        .bind(quarterly_count)
        .bind(has_ttm)
        .bind(&indexed_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("failed to upsert companyfacts row: {e}"))?;

        companies_indexed += 1;
    }

    let completed_at = now_rfc3339();
    sqlx::query(
        r#"
        INSERT INTO edgar_bulk_runs (
            source_kind, archive_sha256, companies_indexed, companies_skipped,
            started_at, completed_at
        )
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        "#,
    )
    .bind(source_kind)
    .bind(&archive_sha256)
    .bind(i64::try_from(companies_indexed).unwrap_or(i64::MAX))
    .bind(i64::try_from(companies_skipped).unwrap_or(i64::MAX))
    .bind(&started_at)
    .bind(&completed_at)
    .execute(&mut *tx)
    .await
    .map_err(|e| format!("failed to record bulk sync run: {e}"))?;

    // Check exact post-upsert stored payload total and current DB/WAL/SHM size
    // before committing so idempotent re-syncs never double-count replaced CIKs
    // and growth beyond cache_cap_bytes rolls back atomically.
    let post_stored_bytes: i64 = sqlx::query(
        "SELECT COALESCE(SUM(LENGTH(CAST(normalized_json AS BLOB))), 0) AS b FROM edgar_bulk_companies",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| format!("failed to measure post-sync bulk index bytes: {e}"))?
    .try_get("b")
    .map_err(|e| format!("failed to decode post-sync bulk index bytes: {e}"))?;
    let post_stored_u64 = u64::try_from(post_stored_bytes).unwrap_or(u64::MAX);
    if post_stored_u64 > cache_cap_bytes {
        let _ = tx.rollback().await;
        return Err(format!(
            "normalized index bytes ({post_stored_u64}) exceeded cache cap ({cache_cap_bytes})"
        ));
    }
    let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format!("failed to read SQLite page_count: {e}"))?;
    let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format!("failed to read SQLite page_size: {e}"))?;
    let logical_db_bytes = u64::try_from(page_count)
        .unwrap_or(u64::MAX)
        .saturating_mul(u64::try_from(page_size).unwrap_or(u64::MAX));
    if logical_db_bytes > cache_cap_bytes {
        let _ = tx.rollback().await;
        return Err(format!(
            "bulk SQLite logical size ({logical_db_bytes} bytes) exceeded cache cap ({cache_cap_bytes} bytes)"
        ));
    }

    tx.commit()
        .await
        .map_err(|e| format!("failed to commit bulk sync transaction: {e}"))?;

    // Truncate idle WAL frames after commit so repeated syncs do not leave
    // stale WAL overhead that could trigger the startup disk-cap check.
    let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&pool)
        .await;

    Ok(BulkSyncReport {
        ok: true,
        source_kind: source_kind.to_owned(),
        db_path: db_path.display().to_string(),
        archive_bytes,
        archive_sha256,
        companies_indexed,
        companies_skipped,
        decompressed_bytes: total_decompressed,
        cache_cap_bytes,
    })
}

fn read_zip_central_directory(file: &mut File, archive_len: u64) -> Result<Vec<ZipEntry>, String> {
    if archive_len < 22 {
        return Err("archive too small to be a valid ZIP".to_owned());
    }
    let scan_len = archive_len.min(MAX_EOCD_SCAN_BYTES);
    let scan_start = archive_len - scan_len;
    file.seek(SeekFrom::Start(scan_start))
        .map_err(|e| format!("seek failed: {e}"))?;
    let mut tail = vec![0u8; usize::try_from(scan_len).map_err(|_| "tail overflow".to_owned())?];
    file.read_exact(&mut tail)
        .map_err(|e| format!("failed reading ZIP tail: {e}"))?;

    let eocd_rel = tail
        .windows(4)
        .rposition(|w| w == EOCD_SIGNATURE)
        .ok_or_else(|| "missing ZIP End-of-Central-Directory record".to_owned())?;
    if eocd_rel + 22 > tail.len() {
        return Err("truncated ZIP End-of-Central-Directory record".to_owned());
    }
    let eocd = &tail[eocd_rel..];
    let disk_no = read_u16(eocd, 4);
    let cd_disk = read_u16(eocd, 6);
    if disk_no != 0 || cd_disk != 0 {
        return Err("multi-disk ZIP archives are unsupported".to_owned());
    }
    let total_entries = usize::from(read_u16(eocd, 10));
    let cd_size = u64::from(read_u32(eocd, 12));
    let cd_offset = u64::from(read_u32(eocd, 16));
    if total_entries > MAX_BULK_ENTRIES {
        return Err(format!(
            "ZIP entry count ({total_entries}) exceeds limit ({MAX_BULK_ENTRIES})"
        ));
    }
    if cd_size > MAX_CENTRAL_DIRECTORY_BYTES {
        return Err(format!(
            "ZIP central directory size ({cd_size}) exceeds limit ({MAX_CENTRAL_DIRECTORY_BYTES})"
        ));
    }
    if cd_offset
        .checked_add(cd_size)
        .is_none_or(|end| end > archive_len)
    {
        return Err("ZIP central directory extends past end of file".to_owned());
    }
    let cd_buf_len =
        usize::try_from(cd_size).map_err(|_| "central directory too large".to_owned())?;
    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|e| format!("seek to central directory failed: {e}"))?;
    let mut cd = vec![0u8; cd_buf_len];
    file.read_exact(&mut cd)
        .map_err(|e| format!("truncated ZIP central directory: {e}"))?;

    let mut pos = 0usize;
    let mut entries = Vec::with_capacity(total_entries);
    for _ in 0..total_entries {
        if pos + 46 > cd.len() {
            return Err("truncated ZIP central directory entry header".to_owned());
        }
        if read_u32(&cd, pos) != CD_SIGNATURE {
            return Err("invalid ZIP central directory entry signature".to_owned());
        }
        let method = read_u16(&cd, pos + 10);
        let crc32 = read_u32(&cd, pos + 16);
        let compressed_size = u64::from(read_u32(&cd, pos + 20));
        let uncompressed_size = u64::from(read_u32(&cd, pos + 24));
        let name_len = usize::from(read_u16(&cd, pos + 28));
        let extra_len = usize::from(read_u16(&cd, pos + 30));
        let comment_len = usize::from(read_u16(&cd, pos + 32));
        let external_attrs = read_u32(&cd, pos + 38);
        let local_header_offset = u64::from(read_u32(&cd, pos + 42));

        let next_pos = pos + 46 + name_len + extra_len + comment_len;
        if next_pos > cd.len() {
            return Err("truncated ZIP central directory variable fields".to_owned());
        }
        if ((external_attrs >> 16) & 0o170000) == 0o120000 {
            return Err("ZIP archive must not contain symlinks".to_owned());
        }
        let name_bytes = &cd[pos + 46..pos + 46 + name_len];
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| "ZIP entry filename is not valid UTF-8".to_owned())?
            .to_owned();
        validate_zip_entry_name(&name)?;

        if uncompressed_size > MAX_ENTRY_DECOMPRESSED_BYTES as u64 {
            return Err(format!(
                "ZIP entry '{name}' uncompressed size ({uncompressed_size}) exceeds 32 MiB cap"
            ));
        }
        if local_header_offset >= archive_len {
            return Err(format!(
                "ZIP entry '{name}' local header offset out of bounds"
            ));
        }

        entries.push(ZipEntry {
            name,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        pos = next_pos;
    }

    Ok(entries)
}

fn validate_zip_entry_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains("..")
        || name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(format!("unsafe ZIP entry name '{name}'"));
    }
    // Allow at most a clean single basename or safe relative subdir without traversal.
    if name.contains('/') && name.split('/').any(|p| p.is_empty() || p == ".") {
        return Err(format!("unsafe ZIP entry path '{name}'"));
    }
    Ok(())
}

fn read_zip_entry_bytes(
    file: &mut File,
    archive_len: u64,
    entry: &ZipEntry,
    max_output_bytes: usize,
) -> Result<Vec<u8>, String> {
    file.seek(SeekFrom::Start(entry.local_header_offset))
        .map_err(|e| format!("seek failed: {e}"))?;
    let mut lfh = [0u8; 30];
    file.read_exact(&mut lfh)
        .map_err(|_| "truncated local file header".to_owned())?;
    if read_u32(&lfh, 0) != LFH_SIGNATURE {
        return Err("invalid local file header signature".to_owned());
    }
    let name_len = u64::from(read_u16(&lfh, 26));
    let extra_len = u64::from(read_u16(&lfh, 28));
    let data_offset = entry
        .local_header_offset
        .checked_add(30)
        .and_then(|v| v.checked_add(name_len))
        .and_then(|v| v.checked_add(extra_len))
        .ok_or_else(|| "local header offset overflow".to_owned())?;
    let data_end = data_offset
        .checked_add(entry.compressed_size)
        .ok_or_else(|| "compressed data offset overflow".to_owned())?;
    if data_end > archive_len {
        return Err("compressed entry data extends past end of archive".to_owned());
    }

    let max_out_u64 = max_output_bytes as u64;
    match entry.method {
        0 => {
            if entry.compressed_size != entry.uncompressed_size
                || entry.compressed_size > max_out_u64
            {
                return Err("stored entry exceeds size cap or has mismatched sizes".to_owned());
            }
        }
        8 => {
            let max_deflated = max_out_u64
                .saturating_add(DEFLATE_FRAMING_HEADROOM_BYTES)
                .min(
                    (MAX_ENTRY_DECOMPRESSED_BYTES as u64)
                        .saturating_add(DEFLATE_FRAMING_HEADROOM_BYTES),
                );
            if entry.compressed_size > max_deflated {
                return Err("deflated entry compressed size exceeds bound".to_owned());
            }
        }
        other => return Err(format!("unsupported ZIP compression method {other}")),
    }

    let comp_len = usize::try_from(entry.compressed_size)
        .map_err(|_| "compressed entry too large".to_owned())?;
    file.seek(SeekFrom::Start(data_offset))
        .map_err(|e| format!("seek to entry data failed: {e}"))?;
    let mut compressed = vec![0u8; comp_len];
    file.read_exact(&mut compressed)
        .map_err(|_| "truncated compressed entry data".to_owned())?;

    let decompressed = if entry.method == 0 {
        compressed
    } else {
        miniz_oxide::inflate::decompress_to_vec_with_limit(&compressed, max_output_bytes)
            .map_err(|e| format!("deflate decompression failed or hit size cap: {e:?}"))?
    };

    if decompressed.len() as u64 != entry.uncompressed_size {
        return Err(format!(
            "uncompressed size mismatch (header {}, actual {})",
            entry.uncompressed_size,
            decompressed.len()
        ));
    }
    let actual_crc = crc32fast::hash(&decompressed);
    if actual_crc != entry.crc32 {
        return Err(format!(
            "CRC-32 mismatch (header {:#010x}, actual {actual_crc:#010x})",
            entry.crc32
        ));
    }
    Ok(decompressed)
}

fn sqlite_family_bytes(db_path: &Path) -> u64 {
    ["", "-wal", "-shm"]
        .iter()
        .map(|suffix| {
            let mut os = db_path.as_os_str().to_os_string();
            os.push(suffix);
            let p = PathBuf::from(os);
            fs::symlink_metadata(&p).map(|m| m.len()).unwrap_or(0)
        })
        .fold(0u64, u64::saturating_add)
}

fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("cannot open file for hashing: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed reading file for hashing: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(bytes_to_hex(&hasher.finalize()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    bytes_to_hex(&digest)
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn now_rfc3339() -> String {
    DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Row;

    fn build_test_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, data, deflate) in entries {
            let local_offset = out.len() as u32;
            let crc = crc32fast::hash(data);
            let (method, payload) = if deflate {
                (8u16, miniz_oxide::deflate::compress_to_vec(data, 6))
            } else {
                (0u16, data.to_vec())
            };
            let name_bytes = name.as_bytes();
            out.extend_from_slice(&LFH_SIGNATURE.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&payload);

            cd.extend_from_slice(&CD_SIGNATURE.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&EOCD_SIGNATURE);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    const SAMPLE_FACTS_A: &[u8] = br#"{"cik":320193,"entityName":"Acme Corp","facts":{"us-gaap":{"Revenues":{"units":{"USD":[{"start":"2025-01-01","end":"2025-12-31","val":1000000,"accn":"0000320193-26-000012","fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-12"}]}}}}}"#;
    const SAMPLE_FACTS_B: &[u8] = br#"{"cik":789019,"entityName":"Beta Inc","facts":{"us-gaap":{"Revenues":{"units":{"USD":[{"start":"2025-01-01","end":"2025-12-31","val":2000000,"accn":"0000789019-26-000001","fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"}]}}}}}"#;

    #[tokio::test]
    async fn offline_sync_indexes_stored_and_deflated_entries_idempotently() {
        let dir = std::env::temp_dir().join(format!("tq-edgar-bulk-{}", now_nanos()));
        fs::create_dir_all(&dir).expect("tmp dir");
        let zip_path = dir.join("companyfacts.zip");
        let zip_bytes = build_test_zip(&[
            ("CIK0000320193.json", SAMPLE_FACTS_A, false),
            ("CIK0000789019.json", SAMPLE_FACTS_B, true),
            ("README.txt", b"ignored", false),
        ]);
        fs::write(&zip_path, &zip_bytes).expect("write zip");

        let cache_dir = dir.join("live").join("cache");
        let r1 = sync_archive_to_sqlite(&zip_path, &cache_dir, 10 * 1024 * 1024, "archive")
            .await
            .expect("first sync");
        assert_eq!(r1.companies_indexed, 2);
        assert_eq!(r1.companies_skipped, 1);

        let r2 = sync_archive_to_sqlite(&zip_path, &cache_dir, 10 * 1024 * 1024, "archive")
            .await
            .expect("second idempotent sync");
        assert_eq!(r2.companies_indexed, 2);

        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::new().filename(cache_dir.join("edgar_bulk.sqlite3")),
            )
            .await
            .expect("open db");
        let count: i64 = sqlx::query("SELECT COUNT(*) AS c FROM edgar_bulk_companies")
            .fetch_one(&pool)
            .await
            .expect("count")
            .try_get("c")
            .expect("c");
        assert_eq!(count, 2);
        let runs: i64 = sqlx::query("SELECT COUNT(*) AS c FROM edgar_bulk_runs")
            .fetch_one(&pool)
            .await
            .expect("runs")
            .try_get("c")
            .expect("c");
        assert_eq!(runs, 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rejects_truncated_crc_mismatch_traversal_and_oversize_without_partial_rows() {
        let dir = std::env::temp_dir().join(format!("tq-edgar-bulk-bad-{}", now_nanos()));
        fs::create_dir_all(&dir).expect("tmp dir");
        let cache_dir = dir.join("live").join("cache");

        // Truncated ZIP.
        let trunc = dir.join("trunc.zip");
        fs::write(&trunc, b"PK\x03\x04short").expect("write trunc");
        assert!(
            sync_archive_to_sqlite(&trunc, &cache_dir, 1024 * 1024, "archive")
                .await
                .is_err()
        );

        // Path traversal entry.
        let trav = dir.join("trav.zip");
        fs::write(
            &trav,
            build_test_zip(&[("../evil.json", SAMPLE_FACTS_A, false)]),
        )
        .expect("write trav");
        assert!(
            sync_archive_to_sqlite(&trav, &cache_dir, 1024 * 1024, "archive")
                .await
                .is_err()
        );

        // Oversize cap.
        let cap = dir.join("cap.zip");
        fs::write(
            &cap,
            build_test_zip(&[("CIK0000320193.json", SAMPLE_FACTS_A, false)]),
        )
        .expect("write cap");
        assert!(
            sync_archive_to_sqlite(&cap, &cache_dir, 128, "archive")
                .await
                .is_err()
        );

        // Corrupt CRC rolls back valid earlier entry (zero partial corruption).
        let mut bad_crc = build_test_zip(&[
            ("CIK0000320193.json", SAMPLE_FACTS_A, false),
            ("CIK0000789019.json", SAMPLE_FACTS_B, false),
        ]);
        let needle = b"Beta Inc";
        let pos = bad_crc
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("needle");
        bad_crc[pos] = b'X';
        let crc_path = dir.join("bad_crc.zip");
        fs::write(&crc_path, &bad_crc).expect("write crc");
        assert!(
            sync_archive_to_sqlite(&crc_path, &cache_dir, 1024 * 1024, "archive")
                .await
                .is_err()
        );

        let db_file = cache_dir.join("edgar_bulk.sqlite3");
        assert!(
            db_file.exists(),
            "expected SQLite index to be initialized before entry 2 CRC failure"
        );
        let pool = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(&db_file))
            .await
            .expect("open db");
        let count: i64 = sqlx::query("SELECT COUNT(*) AS c FROM edgar_bulk_companies")
            .fetch_one(&pool)
            .await
            .expect("count")
            .try_get("c")
            .expect("c");
        assert_eq!(count, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deflated_entry_exceeding_decompressed_cap_is_rejected() {
        let dir = std::env::temp_dir().join(format!("tq-edgar-deflate-cap-{}", now_nanos()));
        fs::create_dir_all(&dir).expect("mkdir");
        let cache_dir = dir.join("cache");
        // Use a cap comfortably larger than the empty WAL/SHM SQLite baseline (~36 KiB)
        // while compressing a ~200 KiB payload down to < 2 KiB.
        let cap = 128 * 1024u64;
        let mut padded = SAMPLE_FACTS_A.to_vec();
        padded.extend_from_slice(&[b' '; 200 * 1024]);
        let zip_bytes = build_test_zip(&[("CIK0000320193.json", &padded, true)]);
        assert!(
            (zip_bytes.len() as u64) < cap,
            "expected compressed archive < {cap} bytes"
        );
        let cap_path = dir.join("bomb.zip");
        fs::write(&cap_path, &zip_bytes).expect("write bomb");
        let err = sync_archive_to_sqlite(&cap_path, &cache_dir, cap, "archive")
            .await
            .expect_err("expected deflate cap rejection");
        assert!(
            err.contains("deflate") || err.contains("size cap"),
            "unexpected error (should exercise decompression cap, not SQLite baseline): {err}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn synthetic_env_mode_is_rejected_without_explicit_live_override() {
        assert!(resolve_live_mode_from_raw(false, Some("synthetic")).is_err());
        assert!(resolve_live_mode_from_raw(true, Some("synthetic")).is_ok());
        assert!(resolve_live_mode_from_raw(false, Some("live")).is_ok());
        assert!(resolve_live_mode_from_raw(false, None).is_ok());
    }

    #[test]
    fn cli_arg_parser_rejects_ambiguous_missing_and_synthetic_mode() {
        assert!(parse_sync_args(&[]).is_err());
        assert!(
            parse_sync_args(&["--archive".into(), "a.zip".into(), "--download".into()]).is_err()
        );
        assert!(
            parse_sync_args(&[
                "--archive".into(),
                "a.zip".into(),
                "--mode".into(),
                "synthetic".into()
            ])
            .is_err()
        );
        assert!(
            parse_sync_args(&["--download".into(), "--cache-cap-bytes".into(), "0".into()])
                .is_err()
        );
        let ok =
            parse_sync_args(&["--archive".into(), "a.zip".into(), "--json".into()]).expect("valid");
        assert!(ok.json);
        assert!(matches!(ok.source, SyncSource::Archive(_)));
    }
}
