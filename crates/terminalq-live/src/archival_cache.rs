//! Persistent bounded two-tier local archival cache under `workspace/live/cache/`
//! (PRD-12 R002 / D003).
//!
//! Guarantees:
//! - SQLite WAL metadata index + content-addressed SHA-256 blobs on local disk
//!   (no external cloud storage, zero new Cargo dependencies).
//! - Rejects symlinks on cache root, shard directories, and blob files; writes
//!   atomically via temp file (`0o600`, `O_NOFOLLOW | O_CLOEXEC`) + `hard_link`.
//! - Separates [`CacheTier::Immutable`] write-once archival records (per-accession
//!   SEC filings, past-date Treasury curves, historical FX dates, superseded BLS
//!   vintages — never evicted, never overwritten) from [`CacheTier::Volatile`]
//!   conditional-GET entries (rolling per-CIK `companyfacts`, quotes, RSS —
//!   TTL-bounded LRU eviction with `ETag`/`Last-Modified` `304 Not Modified`
//!   refresh).
//! - Accounts disk bytes strictly per unique `content_sha256` blob; unlinks a
//!   blob file only after its SQLite reference count reaches zero.
//! - Fails closed with [`ArchivalCacheError::CacheCapExceeded`] when immutable
//!   entries alone prevent fitting a new write within `max_bytes` after evicting
//!   all volatile entries, while continuing to serve existing cached reads.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;

use crate::portfolio_ingest::hex_lower;

/// Default archival cache disk budget (10 GiB, per PRD-12 D003).
pub const DEFAULT_ARCHIVAL_CACHE_CAP_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// Maximum single entry size accepted by [`ArchivalCache`] (256 MiB).
pub const MAX_SINGLE_CACHE_ENTRY_BYTES: usize = 256 * 1024 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Storage durability tier separating write-once archives from evictable entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheTier {
    /// Write-once historical artifacts (per-accession filings, past-date curves/FX).
    Immutable,
    /// TTL-bounded conditional-GET responses (rolling `companyfacts`, quotes, RSS).
    Volatile,
}

impl CacheTier {
    fn as_str(self) -> &'static str {
        match self {
            Self::Immutable => "immutable",
            Self::Volatile => "volatile",
        }
    }

    fn parse(raw: &str) -> Result<Self, ArchivalCacheError> {
        match raw {
            "immutable" => Ok(Self::Immutable),
            "volatile" => Ok(Self::Volatile),
            other => Err(ArchivalCacheError::CorruptState(format!(
                "unknown cache tier `{other}`"
            ))),
        }
    }
}

/// Persisted metadata for one archival cache entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivalEntryMeta {
    pub cache_key: String,
    pub provider_id: String,
    pub tier: CacheTier,
    pub content_sha256: String,
    pub byte_len: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
    pub stored_at: String,
    pub expires_at: Option<String>,
    pub last_accessed_at: String,
}

/// Result of reading an entry from [`ArchivalCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchivalLookup {
    /// Entry and verified blob exist locally. `expired` is always `false` for `Immutable`.
    Hit {
        meta: Box<ArchivalEntryMeta>,
        payload: Vec<u8>,
        expired: bool,
    },
    /// Key is not cached.
    Miss,
}

/// Aggregate disk and entry counts reported for telemetry/status APIs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivalCacheStats {
    pub used_bytes: u64,
    pub max_bytes: u64,
    pub entry_count: u64,
    pub immutable_count: u64,
    pub volatile_count: u64,
    pub blob_count: u64,
}

/// Fail-closed errors returned by [`ArchivalCache`].
#[derive(Debug, Error)]
pub enum ArchivalCacheError {
    #[error("invalid archival cache input for {field}: {reason}")]
    InvalidInput {
        field: &'static str,
        reason: &'static str,
    },

    #[error(
        "cache_cap_exceeded: cannot store {requested_bytes} bytes (used={used_bytes}, cap={max_bytes})"
    )]
    CacheCapExceeded {
        used_bytes: u64,
        requested_bytes: u64,
        max_bytes: u64,
    },

    #[error("immutable archive entry `{cache_key}` already exists with different content")]
    ImmutableConflict { cache_key: String },

    #[error("archival cache entry `{cache_key}` not found")]
    NotFound { cache_key: String },

    #[error("unsafe symlink path detected at `{path}`")]
    UnsafePath { path: PathBuf },

    #[error("corrupt archival cache blob for sha256 `{sha256}`: {reason}")]
    CorruptBlob { sha256: String, reason: String },

    #[error("archival cache I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("archival cache SQLite error: {0}")]
    Storage(#[from] sqlx::Error),

    #[error("corrupt archival cache state: {0}")]
    CorruptState(String),
}

impl ArchivalCacheError {
    /// Stable diagnostic code matching PRD-12 error vocabulary.
    pub const fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::CacheCapExceeded { .. } => "cache_cap_exceeded",
            Self::ImmutableConflict { .. } => "cache_immutable_conflict",
            Self::NotFound { .. } => "cache_entry_not_found",
            Self::UnsafePath { .. } => "cache_unsafe_path",
            Self::CorruptBlob { .. } => "cache_corrupt_blob",
            Self::InvalidInput { .. } => "cache_invalid_input",
            Self::Io(_) => "cache_io_error",
            Self::Storage(_) => "cache_storage_error",
            Self::CorruptState(_) => "cache_corrupt_state",
        }
    }
}

/// Optional HTTP conditional-GET validators and metadata stored with an entry.
#[derive(Debug, Clone, Default)]
pub struct PutOptions {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
    pub ttl: Option<Duration>,
}

/// Persistent SQLite WAL + content-addressed two-tier archival cache.
#[derive(Debug, Clone)]
pub struct ArchivalCache {
    root: PathBuf,
    blobs_dir: PathBuf,
    pool: SqlitePool,
    max_bytes: u64,
    /// Serializes local blob writes, evictions, reads, and orphan unlinks across
    /// cloned handles so concurrent operations can never unlink a live blob.
    io_lock: Arc<AsyncMutex<()>>,
}

impl ArchivalCache {
    /// Opens (or initializes) a persistent archival cache under `root` with `max_bytes` cap.
    pub async fn open(root: &Path, max_bytes: u64) -> Result<Self, ArchivalCacheError> {
        if max_bytes == 0 {
            return Err(ArchivalCacheError::InvalidInput {
                field: "max_bytes",
                reason: "must be >= 1",
            });
        }
        ensure_private_dir_nofollow(root)?;
        let blobs_dir = root.join("blobs");
        ensure_private_dir_nofollow(&blobs_dir)?;
        let db_path = root.join("archival_cache.sqlite3");
        reject_if_symlink(&db_path)?;

        let opts = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;

        let cache = Self {
            root: root.to_path_buf(),
            blobs_dir,
            pool,
            max_bytes,
            io_lock: Arc::new(AsyncMutex::new(())),
        };
        cache.ensure_schema().await?;
        Ok(cache)
    }

    /// Returns the configured byte cap.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Returns the cache root path.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the underlying SQLite WAL pool (allowing callers to share the DB
    /// with [`crate::quota_store::SqliteQuotaStore`]).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    async fn ensure_schema(&self) -> Result<(), ArchivalCacheError> {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS archival_blobs (
                content_sha256 TEXT PRIMARY KEY,
                byte_len       INTEGER NOT NULL CHECK (byte_len >= 0),
                ref_count      INTEGER NOT NULL CHECK (ref_count >= 0),
                created_at     TEXT NOT NULL
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS archival_entries (
                cache_key        TEXT PRIMARY KEY,
                provider_id      TEXT NOT NULL,
                tier             TEXT NOT NULL CHECK (tier IN ('immutable', 'volatile')),
                content_sha256   TEXT NOT NULL,
                byte_len         INTEGER NOT NULL CHECK (byte_len >= 0),
                etag             TEXT,
                last_modified    TEXT,
                content_type     TEXT,
                stored_at        TEXT NOT NULL,
                expires_at       TEXT,
                last_accessed_at TEXT NOT NULL
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_archival_volatile_lru ON archival_entries(tier, last_accessed_at, cache_key)",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Stores a payload under `cache_key` in the specified durability `tier`.
    ///
    /// - Rejects overwrites of `Immutable` entries with different content.
    /// - Evicts oldest `Volatile` entries (by `last_accessed_at`) when needed.
    /// - Fails closed with [`ArchivalCacheError::CacheCapExceeded`] when
    ///   immutable entries alone leave insufficient space within `max_bytes`.
    pub async fn put(
        &self,
        cache_key: &str,
        provider_id: &str,
        tier: CacheTier,
        payload: &[u8],
        options: PutOptions,
        now: DateTime<Utc>,
    ) -> Result<ArchivalEntryMeta, ArchivalCacheError> {
        validate_cache_key(cache_key)?;
        validate_provider(provider_id)?;
        if payload.len() > MAX_SINGLE_CACHE_ENTRY_BYTES {
            return Err(ArchivalCacheError::InvalidInput {
                field: "payload",
                reason: "exceeds MAX_SINGLE_CACHE_ENTRY_BYTES",
            });
        }
        let sha256 = sha256_hex(payload);
        let byte_len = payload.len() as u64;
        let byte_len_i64 =
            i64::try_from(byte_len).map_err(|_| ArchivalCacheError::InvalidInput {
                field: "payload",
                reason: "byte length overflow",
            })?;
        let etag = sanitize_optional_header(options.etag, 256);
        let last_modified = sanitize_optional_header(options.last_modified, 128);
        let content_type = sanitize_optional_header(options.content_type, 128);
        let stored_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let expires_at = match (tier, options.ttl) {
            (CacheTier::Volatile, Some(ttl)) => compute_expires_at(now, ttl),
            _ => None,
        };

        let _io_guard = self.io_lock.lock().await;
        self.put_tx(
            cache_key,
            provider_id,
            tier,
            &sha256,
            payload,
            byte_len,
            byte_len_i64,
            etag,
            last_modified,
            content_type,
            stored_at,
            expires_at,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_tx(
        &self,
        cache_key: &str,
        provider_id: &str,
        tier: CacheTier,
        sha256: &str,
        payload: &[u8],
        byte_len: u64,
        byte_len_i64: i64,
        etag: Option<String>,
        last_modified: Option<String>,
        content_type: Option<String>,
        stored_at: String,
        expires_at: Option<String>,
    ) -> Result<ArchivalEntryMeta, ArchivalCacheError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let existing =
            sqlx::query("SELECT tier, content_sha256 FROM archival_entries WHERE cache_key = ?1")
                .bind(cache_key)
                .fetch_optional(&mut *tx)
                .await?;

        let mut old_sha_to_dec: Option<String> = None;
        let mut replacing_same_sha = false;
        if let Some(row) = existing {
            let existing_tier = CacheTier::parse(&row.try_get::<String, _>("tier")?)?;
            let existing_sha: String = row.try_get("content_sha256")?;
            if existing_tier == CacheTier::Immutable {
                if existing_sha == sha256 && tier == CacheTier::Immutable {
                    // Identical immutable write-once hit: return existing metadata without mutating.
                    let meta = self.read_meta_tx(&mut tx, cache_key).await?;
                    tx.commit().await?;
                    return Ok(meta);
                }
                tx.rollback().await?;
                return Err(ArchivalCacheError::ImmutableConflict {
                    cache_key: cache_key.to_string(),
                });
            }
            if existing_sha == sha256 {
                replacing_same_sha = true;
            } else {
                old_sha_to_dec = Some(existing_sha);
            }
        }

        // Decrement old volatile entry's blob ONLY when content hash actually changed
        // so overwriting a volatile entry with identical bytes never deletes a ref_count == 1 blob.
        let mut blobs_to_unlink: Vec<String> = Vec::new();
        if let Some(ref old_sha) = old_sha_to_dec {
            if let Some(zero_sha) = decrement_blob_ref(&mut tx, old_sha).await? {
                blobs_to_unlink.push(zero_sha);
            }
        }

        // Check whether this exact blob hash is already accounted for in archival_blobs.
        let blob_row =
            sqlx::query("SELECT ref_count FROM archival_blobs WHERE content_sha256 = ?1")
                .bind(sha256)
                .fetch_optional(&mut *tx)
                .await?;
        let blob_already_indexed = blob_row.is_some();
        let added_bytes = if replacing_same_sha || blob_already_indexed {
            0u64
        } else {
            byte_len
        };

        let mut used_bytes = sum_blob_bytes(&mut tx).await?;
        if used_bytes.saturating_add(added_bytes) > self.max_bytes {
            // Evict oldest volatile entries (excluding the cache_key being replaced AND
            // any entry sharing the incoming `sha256` so `blob_already_indexed` stays invariant
            // under this BEGIN IMMEDIATE transaction).
            let victims = sqlx::query(
                r#"
                SELECT cache_key, content_sha256
                FROM archival_entries
                WHERE tier = 'volatile' AND cache_key != ?1 AND content_sha256 != ?2
                ORDER BY last_accessed_at ASC, cache_key ASC
                "#,
            )
            .bind(cache_key)
            .bind(sha256)
            .fetch_all(&mut *tx)
            .await?;

            for victim in victims {
                if used_bytes.saturating_add(added_bytes) <= self.max_bytes {
                    break;
                }
                let victim_key: String = victim.try_get("cache_key")?;
                let victim_sha: String = victim.try_get("content_sha256")?;
                sqlx::query("DELETE FROM archival_entries WHERE cache_key = ?1")
                    .bind(&victim_key)
                    .execute(&mut *tx)
                    .await?;
                if let Some(zero_sha) = decrement_blob_ref(&mut tx, &victim_sha).await? {
                    blobs_to_unlink.push(zero_sha);
                    used_bytes = sum_blob_bytes(&mut tx).await?;
                }
            }
        }

        if used_bytes.saturating_add(added_bytes) > self.max_bytes {
            tx.rollback().await?;
            return Err(ArchivalCacheError::CacheCapExceeded {
                used_bytes,
                requested_bytes: added_bytes,
                max_bytes: self.max_bytes,
            });
        }

        // Write/verify the blob file while holding SQLite's cross-process BEGIN IMMEDIATE lock
        // so orphan cleanup in another handle or process cannot unlink a blob we commit.
        let wrote_new_blob = self.write_blob_if_absent(sha256, payload)?;

        let write_res: Result<(), ArchivalCacheError> = async {
            if !replacing_same_sha {
                if blob_already_indexed {
                    sqlx::query(
                        "UPDATE archival_blobs SET ref_count = ref_count + 1 WHERE content_sha256 = ?1",
                    )
                    .bind(sha256)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    sqlx::query(
                        "INSERT INTO archival_blobs (content_sha256, byte_len, ref_count, created_at) VALUES (?1, ?2, 1, ?3)",
                    )
                    .bind(sha256)
                    .bind(byte_len_i64)
                    .bind(&stored_at)
                    .execute(&mut *tx)
                    .await?;
                }
            }

            sqlx::query(
                r#"
                INSERT INTO archival_entries (
                    cache_key, provider_id, tier, content_sha256, byte_len,
                    etag, last_modified, content_type, stored_at, expires_at, last_accessed_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                ON CONFLICT(cache_key) DO UPDATE SET
                    provider_id      = excluded.provider_id,
                    tier             = excluded.tier,
                    content_sha256   = excluded.content_sha256,
                    byte_len         = excluded.byte_len,
                    etag             = excluded.etag,
                    last_modified    = excluded.last_modified,
                    content_type     = excluded.content_type,
                    stored_at        = excluded.stored_at,
                    expires_at       = excluded.expires_at,
                    last_accessed_at = excluded.last_accessed_at
                "#,
            )
            .bind(cache_key)
            .bind(provider_id)
            .bind(tier.as_str())
            .bind(sha256)
            .bind(byte_len_i64)
            .bind(&etag)
            .bind(&last_modified)
            .bind(&content_type)
            .bind(&stored_at)
            .bind(&expires_at)
            .bind(&stored_at)
            .execute(&mut *tx)
            .await?;
            Ok(())
        }
        .await;

        if let Err(err) = write_res {
            if wrote_new_blob {
                let _ = self.unlink_blob_file(sha256);
            }
            let _ = tx.rollback().await;
            return Err(err);
        }

        if let Err(err) = tx.commit().await {
            if wrote_new_blob {
                self.remove_blob_if_unreferenced(sha256).await;
            }
            return Err(err.into());
        }

        // Clean up evicted zero-reference blob files under BEGIN IMMEDIATE so independent
        // handles or processes cannot race against a concurrent put for the same SHA-256.
        for orphan_sha in blobs_to_unlink {
            if orphan_sha != sha256 {
                self.remove_blob_if_unreferenced(&orphan_sha).await;
            }
        }

        Ok(ArchivalEntryMeta {
            cache_key: cache_key.to_string(),
            provider_id: provider_id.to_string(),
            tier,
            content_sha256: sha256.to_string(),
            byte_len,
            etag,
            last_modified,
            content_type,
            stored_at: stored_at.clone(),
            expires_at,
            last_accessed_at: stored_at,
        })
    }

    /// Reads and SHA-256-verifies a cached entry, updating LRU `last_accessed_at`.
    pub async fn get(
        &self,
        cache_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ArchivalLookup, ArchivalCacheError> {
        validate_cache_key(cache_key)?;
        let _io_guard = self.io_lock.lock().await;
        let row = sqlx::query(
            r#"
            SELECT cache_key, provider_id, tier, content_sha256, byte_len,
                   etag, last_modified, content_type, stored_at, expires_at, last_accessed_at
            FROM archival_entries
            WHERE cache_key = ?1
            "#,
        )
        .bind(cache_key)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(ArchivalLookup::Miss);
        };
        let meta = row_to_meta(&row)?;
        let payload = match self.read_verified_blob(&meta.content_sha256) {
            Ok(bytes) => bytes,
            Err(ArchivalCacheError::NotFound { .. }) => {
                // Handle cross-process eviction between row fetch and blob read.
                let still_there =
                    sqlx::query("SELECT content_sha256 FROM archival_entries WHERE cache_key = ?1")
                        .bind(cache_key)
                        .fetch_optional(&self.pool)
                        .await?;
                match still_there {
                    None => return Ok(ArchivalLookup::Miss),
                    Some(r) if r.try_get::<String, _>("content_sha256")? != meta.content_sha256 => {
                        return Ok(ArchivalLookup::Miss);
                    }
                    Some(_) => {
                        return Err(ArchivalCacheError::CorruptBlob {
                            sha256: meta.content_sha256,
                            reason: "blob file missing for committed entry".to_string(),
                        });
                    }
                }
            }
            Err(err) => return Err(err),
        };

        let accessed_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        sqlx::query("UPDATE archival_entries SET last_accessed_at = ?1 WHERE cache_key = ?2")
            .bind(&accessed_at)
            .bind(cache_key)
            .execute(&self.pool)
            .await?;

        let expired = match (meta.tier, meta.expires_at.as_deref()) {
            (CacheTier::Immutable, _) => false,
            (CacheTier::Volatile, Some(exp)) => match DateTime::parse_from_rfc3339(exp) {
                Ok(parsed) => now >= parsed.with_timezone(&Utc),
                Err(_) => true,
            },
            (CacheTier::Volatile, None) => false,
        };

        let mut updated_meta = meta;
        updated_meta.last_accessed_at = accessed_at;
        Ok(ArchivalLookup::Hit {
            meta: Box::new(updated_meta),
            payload,
            expired,
        })
    }

    /// Looks up metadata validators (`ETag`, `Last-Modified`) without reading the blob body.
    pub async fn peek_meta(
        &self,
        cache_key: &str,
    ) -> Result<Option<ArchivalEntryMeta>, ArchivalCacheError> {
        validate_cache_key(cache_key)?;
        let row = sqlx::query(
            r#"
            SELECT cache_key, provider_id, tier, content_sha256, byte_len,
                   etag, last_modified, content_type, stored_at, expires_at, last_accessed_at
            FROM archival_entries
            WHERE cache_key = ?1
            "#,
        )
        .bind(cache_key)
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some(r) => Ok(Some(row_to_meta(&r)?)),
            None => Ok(None),
        }
    }

    /// Refreshes a volatile entry's validators and expiration after an upstream
    /// `304 Not Modified` without re-downloading the body.
    ///
    /// Fails closed with [`ArchivalCacheError::NotFound`] if either the metadata
    /// row or its backing blob file is absent.
    pub async fn refresh_not_modified(
        &self,
        cache_key: &str,
        new_etag: Option<String>,
        new_last_modified: Option<String>,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> Result<ArchivalEntryMeta, ArchivalCacheError> {
        validate_cache_key(cache_key)?;
        let _io_guard = self.io_lock.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query(
            r#"
            SELECT cache_key, provider_id, tier, content_sha256, byte_len,
                   etag, last_modified, content_type, stored_at, expires_at, last_accessed_at
            FROM archival_entries
            WHERE cache_key = ?1
            "#,
        )
        .bind(cache_key)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Err(ArchivalCacheError::NotFound {
                cache_key: cache_key.to_string(),
            });
        };
        let mut meta = row_to_meta(&row)?;
        if meta.tier == CacheTier::Immutable {
            tx.rollback().await?;
            return Err(ArchivalCacheError::InvalidInput {
                field: "tier",
                reason: "cannot refresh_not_modified on an immutable archival entry",
            });
        }
        let blob_path = self.blob_path(&meta.content_sha256)?;
        reject_if_symlink(&blob_path)?;
        if !blob_path.exists() {
            tx.rollback().await?;
            return Err(ArchivalCacheError::NotFound {
                cache_key: cache_key.to_string(),
            });
        }

        if let Some(etag) = sanitize_optional_header(new_etag, 256) {
            meta.etag = Some(etag);
        }
        if let Some(lm) = sanitize_optional_header(new_last_modified, 128) {
            meta.last_modified = Some(lm);
        }
        let accessed_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        meta.expires_at = compute_expires_at(now, ttl);
        meta.last_accessed_at = accessed_at.clone();

        sqlx::query(
            r#"
            UPDATE archival_entries
            SET etag = ?1, last_modified = ?2, expires_at = ?3, last_accessed_at = ?4
            WHERE cache_key = ?5
            "#,
        )
        .bind(&meta.etag)
        .bind(&meta.last_modified)
        .bind(&meta.expires_at)
        .bind(&meta.last_accessed_at)
        .bind(cache_key)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(meta)
    }

    /// Returns current disk usage, cap, and entry counts for telemetry APIs.
    pub async fn stats(&self) -> Result<ArchivalCacheStats, ArchivalCacheError> {
        let blob_row = sqlx::query(
            "SELECT COALESCE(SUM(byte_len), 0) AS used_bytes, COUNT(*) AS blob_count FROM archival_blobs",
        )
        .fetch_one(&self.pool)
        .await?;
        let used_i64: i64 = blob_row.try_get("used_bytes")?;
        let blob_i64: i64 = blob_row.try_get("blob_count")?;

        let entry_row = sqlx::query(
            r#"
            SELECT
                COUNT(*) AS entry_count,
                COALESCE(SUM(CASE WHEN tier = 'immutable' THEN 1 ELSE 0 END), 0) AS imm_count,
                COALESCE(SUM(CASE WHEN tier = 'volatile' THEN 1 ELSE 0 END), 0) AS vol_count
            FROM archival_entries
            "#,
        )
        .fetch_one(&self.pool)
        .await?;
        let entry_i64: i64 = entry_row.try_get("entry_count")?;
        let imm_i64: i64 = entry_row.try_get("imm_count")?;
        let vol_i64: i64 = entry_row.try_get("vol_count")?;

        Ok(ArchivalCacheStats {
            used_bytes: u64::try_from(used_i64.max(0)).unwrap_or(0),
            max_bytes: self.max_bytes,
            entry_count: u64::try_from(entry_i64.max(0)).unwrap_or(0),
            immutable_count: u64::try_from(imm_i64.max(0)).unwrap_or(0),
            volatile_count: u64::try_from(vol_i64.max(0)).unwrap_or(0),
            blob_count: u64::try_from(blob_i64.max(0)).unwrap_or(0),
        })
    }

    async fn read_meta_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        cache_key: &str,
    ) -> Result<ArchivalEntryMeta, ArchivalCacheError> {
        let row = sqlx::query(
            r#"
            SELECT cache_key, provider_id, tier, content_sha256, byte_len,
                   etag, last_modified, content_type, stored_at, expires_at, last_accessed_at
            FROM archival_entries
            WHERE cache_key = ?1
            "#,
        )
        .bind(cache_key)
        .fetch_one(&mut **tx)
        .await?;
        row_to_meta(&row)
    }

    fn blob_path(&self, sha256: &str) -> Result<PathBuf, ArchivalCacheError> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ArchivalCacheError::CorruptState(format!(
                "invalid sha256 key `{sha256}`"
            )));
        }
        let shard = self.blobs_dir.join(&sha256[..2]);
        reject_if_symlink(&shard)?;
        Ok(shard.join(format!("{sha256}.bin")))
    }

    fn write_blob_if_absent(
        &self,
        sha256: &str,
        payload: &[u8],
    ) -> Result<bool, ArchivalCacheError> {
        let shard = self.blobs_dir.join(&sha256[..2]);
        ensure_private_dir_nofollow(&shard)?;
        let final_path = shard.join(format!("{sha256}.bin"));
        reject_if_symlink(&final_path)?;
        if final_path.exists() {
            let existing = read_file_nofollow(&final_path)?;
            let existing_sha = sha256_hex(&existing);
            if existing_sha != sha256 {
                return Err(ArchivalCacheError::CorruptBlob {
                    sha256: sha256.to_string(),
                    reason: "existing content-addressed blob hash mismatch".to_string(),
                });
            }
            return Ok(false);
        }

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_path = shard.join(format!(
            ".tmp-{}-{seq}-{}",
            std::process::id(),
            &sha256[..12]
        ));
        struct TempFileGuard(PathBuf);
        impl Drop for TempFileGuard {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let mut file = opts.open(&temp_path)?;
        let _temp_guard = TempFileGuard(temp_path);
        file.write_all(payload).and_then(|()| file.sync_all())?;
        drop(file);

        match fs::hard_link(&_temp_guard.0, &final_path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                // Concurrent writer won the race; verify hash matches.
                let existing = read_file_nofollow(&final_path)?;
                if sha256_hex(&existing) != sha256 {
                    Err(ArchivalCacheError::CorruptBlob {
                        sha256: sha256.to_string(),
                        reason: "raced blob hash mismatch".to_string(),
                    })
                } else {
                    Ok(false)
                }
            }
            Err(err) => Err(ArchivalCacheError::Io(err)),
        }
    }

    fn read_verified_blob(&self, sha256: &str) -> Result<Vec<u8>, ArchivalCacheError> {
        let path = self.blob_path(sha256)?;
        reject_if_symlink(&path)?;
        let bytes = read_file_nofollow(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ArchivalCacheError::NotFound {
                    cache_key: sha256.to_string(),
                }
            } else {
                ArchivalCacheError::CorruptBlob {
                    sha256: sha256.to_string(),
                    reason: format!("failed to read blob file: {e}"),
                }
            }
        })?;
        if sha256_hex(&bytes) != sha256 {
            return Err(ArchivalCacheError::CorruptBlob {
                sha256: sha256.to_string(),
                reason: "SHA-256 verification failed".to_string(),
            });
        }
        Ok(bytes)
    }

    async fn remove_blob_if_unreferenced(&self, sha256: &str) {
        let Ok(mut tx) = self.pool.begin_with("BEGIN IMMEDIATE").await else {
            return;
        };
        let row = sqlx::query("SELECT ref_count FROM archival_blobs WHERE content_sha256 = ?1")
            .bind(sha256)
            .fetch_optional(&mut *tx)
            .await;
        if let Ok(None) = row {
            let _ = self.unlink_blob_file(sha256);
        }
        let _ = tx.rollback().await;
    }

    fn unlink_blob_file(&self, sha256: &str) -> Result<(), ArchivalCacheError> {
        let path = self.blob_path(sha256)?;
        if path.exists() {
            reject_if_symlink(&path)?;
            let _ = fs::remove_file(&path);
        }
        Ok(())
    }
}

async fn sum_blob_bytes(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> Result<u64, ArchivalCacheError> {
    let row = sqlx::query("SELECT COALESCE(SUM(byte_len), 0) AS total FROM archival_blobs")
        .fetch_one(&mut **tx)
        .await?;
    let total_i64: i64 = row.try_get("total")?;
    Ok(u64::try_from(total_i64.max(0)).unwrap_or(0))
}

async fn decrement_blob_ref(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    sha256: &str,
) -> Result<Option<String>, ArchivalCacheError> {
    let row = sqlx::query("SELECT ref_count FROM archival_blobs WHERE content_sha256 = ?1")
        .bind(sha256)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let count: i64 = row.try_get("ref_count")?;
    if count <= 1 {
        sqlx::query("DELETE FROM archival_blobs WHERE content_sha256 = ?1")
            .bind(sha256)
            .execute(&mut **tx)
            .await?;
        Ok(Some(sha256.to_string()))
    } else {
        sqlx::query(
            "UPDATE archival_blobs SET ref_count = ref_count - 1 WHERE content_sha256 = ?1",
        )
        .bind(sha256)
        .execute(&mut **tx)
        .await?;
        Ok(None)
    }
}

fn row_to_meta(row: &sqlx::sqlite::SqliteRow) -> Result<ArchivalEntryMeta, ArchivalCacheError> {
    let byte_len_i64: i64 = row.try_get("byte_len")?;
    Ok(ArchivalEntryMeta {
        cache_key: row.try_get("cache_key")?,
        provider_id: row.try_get("provider_id")?,
        tier: CacheTier::parse(&row.try_get::<String, _>("tier")?)?,
        content_sha256: row.try_get("content_sha256")?,
        byte_len: u64::try_from(byte_len_i64.max(0)).unwrap_or(0),
        etag: row.try_get("etag")?,
        last_modified: row.try_get("last_modified")?,
        content_type: row.try_get("content_type")?,
        stored_at: row.try_get("stored_at")?,
        expires_at: row.try_get("expires_at")?,
        last_accessed_at: row.try_get("last_accessed_at")?,
    })
}

fn compute_expires_at(now: DateTime<Utc>, ttl: Duration) -> Option<String> {
    if ttl.is_zero() {
        return None;
    }
    let max_ttl = chrono::Duration::days(365 * 10);
    let dur = chrono::Duration::from_std(ttl)
        .ok()
        .map(|d| d.min(max_ttl))
        .unwrap_or(max_ttl);
    now.checked_add_signed(dur)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

fn validate_cache_key(raw: &str) -> Result<(), ArchivalCacheError> {
    if raw.is_empty() || raw.len() > 512 || raw.chars().any(char::is_control) {
        return Err(ArchivalCacheError::InvalidInput {
            field: "cache_key",
            reason: "must be 1..=512 non-control UTF-8 characters",
        });
    }
    Ok(())
}

fn validate_provider(raw: &str) -> Result<(), ArchivalCacheError> {
    if raw.is_empty()
        || raw.len() > 64
        || !raw.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
    {
        return Err(ArchivalCacheError::InvalidInput {
            field: "provider_id",
            reason: "must be 1..=64 ASCII lowercase alphanumeric, '_', '-', or '.' chars",
        });
    }
    Ok(())
}

fn sanitize_optional_header(raw: Option<String>, max_len: usize) -> Option<String> {
    raw.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= max_len && !s.chars().any(char::is_control))
}

fn reject_if_symlink(path: &Path) -> Result<(), ArchivalCacheError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ArchivalCacheError::UnsafePath {
            path: path.to_path_buf(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ArchivalCacheError::Io(err)),
    }
}

fn ensure_private_dir_nofollow(path: &Path) -> Result<(), ArchivalCacheError> {
    reject_if_symlink(path)?;
    if !path.exists() {
        fs::create_dir_all(path)?;
    }
    reject_if_symlink(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY)
            .open(path)?;
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn read_file_nofollow(path: &Path) -> Result<Vec<u8>, std::io::Error> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = opts.open(path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota_store::{
        BLS_KEYLESS_DAILY_LIMIT, BLS_REGISTERED_DAILY_LIMIT, QuotaError, SqliteQuotaStore,
    };
    use chrono::TimeZone;

    fn temp_cache_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tq_archival_cache_test_{label}_{}_{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn immutable_entry_persists_across_restart_and_blocks_overwrite() {
        let dir = temp_cache_dir("immutable");
        let now = Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap();

        {
            let cache = ArchivalCache::open(&dir, 4096).await.expect("open");
            let meta = cache
                .put(
                    "sec:/Archives/edgar/data/320193/000032019326000012/doc.xml",
                    "sec_edgar",
                    CacheTier::Immutable,
                    b"<filing>v1</filing>",
                    PutOptions::default(),
                    now,
                )
                .await
                .expect("put");
            assert_eq!(meta.tier, CacheTier::Immutable);

            // Different payload for same immutable key fails closed.
            let err = cache
                .put(
                    "sec:/Archives/edgar/data/320193/000032019326000012/doc.xml",
                    "sec_edgar",
                    CacheTier::Immutable,
                    b"<filing>tampered</filing>",
                    PutOptions::default(),
                    now,
                )
                .await
                .expect_err("must reject overwrite");
            assert!(matches!(err, ArchivalCacheError::ImmutableConflict { .. }));
        }

        // Reopen cache simulating process restart.
        let cache2 = ArchivalCache::open(&dir, 4096).await.expect("reopen");
        let lookup = cache2
            .get(
                "sec:/Archives/edgar/data/320193/000032019326000012/doc.xml",
                now + chrono::Duration::days(365),
            )
            .await
            .expect("get");
        match lookup {
            ArchivalLookup::Hit {
                payload, expired, ..
            } => {
                assert_eq!(payload, b"<filing>v1</filing>");
                assert!(!expired, "immutable archive must never expire");
            }
            ArchivalLookup::Miss => panic!("expected immutable hit after restart"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn volatile_conditional_get_304_refresh_and_lru_eviction_and_cap_exceeded() {
        let dir = temp_cache_dir("volatile");
        let t0 = Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap();

        // Cap of 100 bytes.
        let cache = ArchivalCache::open(&dir, 100).await.expect("open");

        // Store 60-byte immutable entry.
        cache
            .put(
                "imm:treasury:2026-12-31",
                "treasury",
                CacheTier::Immutable,
                &[b'I'; 60],
                PutOptions::default(),
                t0,
            )
            .await
            .expect("imm put");

        // Store 35-byte volatile entry with ETag (total 95 / 100).
        cache
            .put(
                "vol:companyfacts:0000320193",
                "sec_edgar",
                CacheTier::Volatile,
                &[b'V'; 35],
                PutOptions {
                    etag: Some("\"etag-v1\"".to_string()),
                    ttl: Some(Duration::from_secs(60)),
                    ..PutOptions::default()
                },
                t0,
            )
            .await
            .expect("vol put");

        // After TTL expires, refresh_not_modified updates metadata without re-downloading.
        let t1 = t0 + chrono::Duration::seconds(120);
        let refreshed = cache
            .refresh_not_modified(
                "vol:companyfacts:0000320193",
                Some("\"etag-v2\"".to_string()),
                None,
                t1,
                Duration::from_secs(300),
            )
            .await
            .expect("304 refresh");
        assert_eq!(refreshed.etag.as_deref(), Some("\"etag-v2\""));
        let hit = cache
            .get("vol:companyfacts:0000320193", t1)
            .await
            .expect("get");
        assert!(matches!(hit, ArchivalLookup::Hit { expired: false, .. }));

        // Storing a 30-byte immutable entry evicts the 35-byte volatile entry cleanly (60+30=90 <= 100).
        cache
            .put(
                "imm:fx:2026-12-31",
                "frankfurter",
                CacheTier::Immutable,
                &[b'F'; 30],
                PutOptions::default(),
                t1,
            )
            .await
            .expect("evicts volatile to fit immutable");
        assert!(matches!(
            cache
                .get("vol:companyfacts:0000320193", t1)
                .await
                .expect("get"),
            ArchivalLookup::Miss
        ));

        // Now immutable entries occupy 90 / 100 bytes. Storing 20 more bytes fails closed.
        let err = cache
            .put(
                "imm:extra",
                "sec_edgar",
                CacheTier::Immutable,
                &[b'X'; 20],
                PutOptions::default(),
                t1,
            )
            .await
            .expect_err("must fail closed with cache_cap_exceeded");
        assert_eq!(err.diagnostic_code(), "cache_cap_exceeded");
        assert!(matches!(err, ArchivalCacheError::CacheCapExceeded { .. }));

        // Existing immutable reads keep succeeding after cap error.
        let still_ok = cache
            .get("imm:treasury:2026-12-31", t1)
            .await
            .expect("read");
        assert!(matches!(still_ok, ArchivalLookup::Hit { .. }));

        let stats = cache.stats().await.expect("stats");
        assert_eq!(stats.used_bytes, 90);
        assert_eq!(stats.immutable_count, 2);
        assert_eq!(stats.volatile_count, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sqlite_daily_quota_persists_across_restart_and_fails_closed() {
        let dir = temp_cache_dir("quota");
        fs::create_dir_all(&dir).expect("mkdir");
        let db_path = dir.join("quota.sqlite3");
        let day1 = Utc.with_ymd_and_hms(2027, 1, 2, 10, 0, 0).unwrap();
        let day2 = Utc.with_ymd_and_hms(2027, 1, 3, 0, 5, 0).unwrap();

        {
            let store = SqliteQuotaStore::open(&db_path).await.expect("open");
            let s = store
                .try_consume(
                    "bls",
                    BLS_KEYLESS_DAILY_LIMIT,
                    BLS_KEYLESS_DAILY_LIMIT,
                    day1,
                )
                .await
                .expect("consume 20/20");
            assert_eq!(s.remaining, 0);
        }

        // Reopen simulating restart — quota must remain exhausted for day1!
        let store2 = SqliteQuotaStore::open(&db_path).await.expect("reopen");
        let err = store2
            .try_consume("bls", 1, BLS_KEYLESS_DAILY_LIMIT, day1)
            .await
            .expect_err("must remain exhausted across restart");
        assert!(matches!(err, QuotaError::QuotaExceeded { .. }));
        assert_eq!(
            store2
                .remaining("bls", BLS_REGISTERED_DAILY_LIMIT, day1)
                .await
                .expect("rem"),
            BLS_REGISTERED_DAILY_LIMIT - BLS_KEYLESS_DAILY_LIMIT
        );

        // Next UTC day starts fresh.
        let s2 = store2
            .try_consume("bls", 1, BLS_KEYLESS_DAILY_LIMIT, day2)
            .await
            .expect("new UTC day");
        assert_eq!(s2.used_count, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hardening_same_sha_volatile_overwrite_immutable_refresh_and_corrupt_blob() {
        let dir = temp_cache_dir("hardening");
        let now = Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap();
        let cache = ArchivalCache::open(&dir, 4096).await.expect("open");

        // (a) Overwriting a volatile entry with identical bytes preserves ref_count == 1 and blob_count == 1.
        cache
            .put(
                "vol:same",
                "sec_edgar",
                CacheTier::Volatile,
                b"identical-payload",
                PutOptions {
                    etag: Some("\"v1\"".to_string()),
                    ttl: Some(Duration::from_secs(60)),
                    ..PutOptions::default()
                },
                now,
            )
            .await
            .expect("first put");
        let m2 = cache
            .put(
                "vol:same",
                "sec_edgar",
                CacheTier::Volatile,
                b"identical-payload",
                PutOptions {
                    etag: Some("\"v2\"".to_string()),
                    ttl: Some(Duration::from_secs(120)),
                    ..PutOptions::default()
                },
                now,
            )
            .await
            .expect("same-sha overwrite");
        assert_eq!(m2.etag.as_deref(), Some("\"v2\""));
        let stats = cache.stats().await.expect("stats");
        assert_eq!(stats.blob_count, 1);
        assert_eq!(stats.used_bytes, b"identical-payload".len() as u64);

        // (b) refresh_not_modified refuses immutable entries fail-closed.
        cache
            .put(
                "imm:doc",
                "sec_edgar",
                CacheTier::Immutable,
                b"write-once",
                PutOptions::default(),
                now,
            )
            .await
            .expect("imm put");
        let err = cache
            .refresh_not_modified("imm:doc", None, None, now, Duration::from_secs(60))
            .await
            .expect_err("must reject immutable refresh");
        assert!(matches!(err, ArchivalCacheError::InvalidInput { .. }));

        // (c) Tampered blob on disk fails closed with CorruptBlob on get.
        let sha = sha256_hex(b"write-once");
        let blob_path = dir.join("blobs").join(&sha[..2]).join(format!("{sha}.bin"));
        fs::write(&blob_path, b"corrupted!").expect("tamper copy");
        let err_get = cache
            .get("imm:doc", now)
            .await
            .expect_err("tampered blob must fail closed");
        assert!(matches!(err_get, ArchivalCacheError::CorruptBlob { .. }));

        // (d) Oversized TTL never panics (F4), and zero TTL produces None consistently (F6).
        let huge = cache
            .put(
                "vol:huge-ttl",
                "sec_edgar",
                CacheTier::Volatile,
                b"ttl-safe",
                PutOptions {
                    ttl: Some(Duration::from_secs(u64::MAX / 2)),
                    ..PutOptions::default()
                },
                now,
            )
            .await
            .expect("huge TTL must clamp without panicking");
        assert!(huge.expires_at.is_some());
        let zero = cache
            .refresh_not_modified("vol:huge-ttl", None, None, now, Duration::ZERO)
            .await
            .expect("zero TTL refresh");
        assert!(zero.expires_at.is_none());

        // (e) Reopening with a smaller cap and inserting a matching SHA preserves blob accounting (F2).
        drop(cache);
        let smaller = ArchivalCache::open(&dir, 40).await.expect("reopen smaller");
        smaller
            .put(
                "vol:reopen-same",
                "sec_edgar",
                CacheTier::Volatile,
                b"identical-payload",
                PutOptions::default(),
                now,
            )
            .await
            .expect("re-insert existing sha under smaller cap");
        let stats2 = smaller.stats().await.expect("stats2");
        assert!(stats2.blob_count >= 1);

        // (f) Two independently opened handles sharing a root stay consistent across
        // concurrent volatile writes/evictions of the same SHA-256.
        let handle_a = ArchivalCache::open(&dir, 4096).await.expect("open A");
        let handle_b = ArchivalCache::open(&dir, 4096).await.expect("open B");
        let shared = b"shared-cross-handle-blob";
        let alt = b"replacement-cross-handle-blob";
        let a_clone = handle_a.clone();
        let b_clone = handle_b.clone();
        let t1 = tokio::spawn(async move {
            for i in 0..8 {
                let body: &[u8] = if i % 2 == 0 { shared } else { alt };
                a_clone
                    .put(
                        "shared:k1",
                        "sec_edgar",
                        CacheTier::Volatile,
                        body,
                        PutOptions::default(),
                        now,
                    )
                    .await
                    .expect("handle_a put");
            }
        });
        let t2 = tokio::spawn(async move {
            for i in 0..8 {
                let body: &[u8] = if i % 2 == 0 { alt } else { shared };
                b_clone
                    .put(
                        "shared:k2",
                        "sec_edgar",
                        CacheTier::Volatile,
                        body,
                        PutOptions::default(),
                        now,
                    )
                    .await
                    .expect("handle_b put");
            }
        });
        t1.await.expect("t1");
        t2.await.expect("t2");
        for k in ["shared:k1", "shared:k2"] {
            let lookup = handle_a
                .get(k, now)
                .await
                .expect("get must not report CorruptBlob");
            assert!(matches!(lookup, ArchivalLookup::Hit { .. }));
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
