//! Persistent SQLite-backed UTC-day API quota ledger (PRD-12 R002).
//!
//! Guarantees:
//! - Persists per-provider UTC-day request counters in SQLite WAL
//!   (`daily_api_quotas`) so process restarts never reset upstream quotas.
//! - Uses `BEGIN IMMEDIATE` transactions for atomic check-and-increment.
//! - Fails closed with [`QuotaError::QuotaExceeded`] when consuming `amount`
//!   would exceed `daily_limit`, and never silently resets or ignores SQLite errors.

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use thiserror::Error;

/// Default BLS keyless public API UTC-day ceiling (strictly below 25/day limit).
pub const BLS_KEYLESS_DAILY_LIMIT: u64 = 20;

/// Default BLS registered API UTC-day ceiling (strictly below 500/day limit).
pub const BLS_REGISTERED_DAILY_LIMIT: u64 = 450;

/// Fail-closed errors returned by [`SqliteQuotaStore`].
#[derive(Debug, Error)]
pub enum QuotaError {
    #[error("invalid quota request for {field}: {reason}")]
    InvalidInput {
        field: &'static str,
        reason: &'static str,
    },

    #[error("daily quota exceeded for provider `{provider_id}` on {utc_day} ({used}/{limit})")]
    QuotaExceeded {
        provider_id: String,
        utc_day: String,
        used: u64,
        limit: u64,
    },

    #[error("quota ledger SQLite operation failed: {0}")]
    Storage(#[from] sqlx::Error),

    #[error("corrupt quota ledger row: {0}")]
    CorruptState(String),
}

/// Snapshot of one provider's UTC-day quota state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaStatus {
    pub provider_id: String,
    pub utc_day: String,
    pub used_count: u64,
    pub daily_limit: u64,
    pub remaining: u64,
    pub updated_at: String,
}

/// Persistent SQLite WAL store tracking UTC-day upstream API quotas.
#[derive(Debug, Clone)]
pub struct SqliteQuotaStore {
    pool: SqlitePool,
}

impl SqliteQuotaStore {
    /// Opens (or creates) a SQLite WAL quota database at `db_path`.
    pub async fn open(db_path: &Path) -> Result<Self, QuotaError> {
        let opts = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;
        let store = Self { pool };
        store.ensure_schema().await?;
        Ok(store)
    }

    /// Attaches to an existing SQLite WAL pool and ensures the quota table exists.
    pub async fn from_pool(pool: SqlitePool) -> Result<Self, QuotaError> {
        let store = Self { pool };
        store.ensure_schema().await?;
        Ok(store)
    }

    async fn ensure_schema(&self) -> Result<(), QuotaError> {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS daily_api_quotas (
                provider_id TEXT NOT NULL,
                utc_day     TEXT NOT NULL,
                used_count  INTEGER NOT NULL CHECK (used_count >= 0),
                daily_limit INTEGER NOT NULL CHECK (daily_limit >= 1),
                updated_at  TEXT NOT NULL,
                PRIMARY KEY (provider_id, utc_day)
            )
            "#,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Atomically checks and consumes `amount` units against `provider_id`'s
    /// UTC-day `daily_limit`. Fails closed with [`QuotaError::QuotaExceeded`]
    /// if the quota would be exceeded.
    pub async fn try_consume(
        &self,
        provider_id: &str,
        amount: u64,
        daily_limit: u64,
        now: DateTime<Utc>,
    ) -> Result<QuotaStatus, QuotaError> {
        let provider = validate_quota_provider_id(provider_id)?;
        if amount == 0 {
            return Err(QuotaError::InvalidInput {
                field: "amount",
                reason: "must be >= 1",
            });
        }
        if daily_limit == 0 {
            return Err(QuotaError::InvalidInput {
                field: "daily_limit",
                reason: "must be >= 1",
            });
        }
        let limit_i64 = i64::try_from(daily_limit).map_err(|_| QuotaError::InvalidInput {
            field: "daily_limit",
            reason: "exceeds SQLite INTEGER range",
        })?;

        let utc_day = utc_day_key(now);
        let updated_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query(
            "SELECT used_count FROM daily_api_quotas WHERE provider_id = ?1 AND utc_day = ?2",
        )
        .bind(&provider)
        .bind(&utc_day)
        .fetch_optional(&mut *tx)
        .await?;

        let current_used = match existing {
            Some(row) => {
                let raw: i64 = row.try_get("used_count")?;
                u64::try_from(raw)
                    .map_err(|_| QuotaError::CorruptState("negative used_count".to_string()))?
            }
            None => 0,
        };

        let Some(next_used) = current_used.checked_add(amount) else {
            tx.rollback().await?;
            return Err(QuotaError::QuotaExceeded {
                provider_id: provider,
                utc_day,
                used: current_used,
                limit: daily_limit,
            });
        };
        if next_used > daily_limit {
            tx.rollback().await?;
            return Err(QuotaError::QuotaExceeded {
                provider_id: provider,
                utc_day,
                used: current_used,
                limit: daily_limit,
            });
        }
        let next_used_i64 =
            i64::try_from(next_used).map_err(|_| QuotaError::CorruptState("overflow".into()))?;

        sqlx::query(
            r#"
            INSERT INTO daily_api_quotas (provider_id, utc_day, used_count, daily_limit, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(provider_id, utc_day) DO UPDATE SET
                used_count  = excluded.used_count,
                daily_limit = excluded.daily_limit,
                updated_at  = excluded.updated_at
            "#,
        )
        .bind(&provider)
        .bind(&utc_day)
        .bind(next_used_i64)
        .bind(limit_i64)
        .bind(&updated_at)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(QuotaStatus {
            provider_id: provider,
            utc_day,
            used_count: next_used,
            daily_limit,
            remaining: daily_limit.saturating_sub(next_used),
            updated_at,
        })
    }

    /// Returns the remaining quota for `provider_id` on `now`'s UTC day.
    pub async fn remaining(
        &self,
        provider_id: &str,
        daily_limit: u64,
        now: DateTime<Utc>,
    ) -> Result<u64, QuotaError> {
        let provider = validate_quota_provider_id(provider_id)?;
        let utc_day = utc_day_key(now);
        let row = sqlx::query(
            "SELECT used_count FROM daily_api_quotas WHERE provider_id = ?1 AND utc_day = ?2",
        )
        .bind(&provider)
        .bind(&utc_day)
        .fetch_optional(&self.pool)
        .await?;
        let used = match row {
            Some(r) => {
                let raw: i64 = r.try_get("used_count")?;
                u64::try_from(raw)
                    .map_err(|_| QuotaError::CorruptState("negative used_count".to_string()))?
            }
            None => 0,
        };
        Ok(daily_limit.saturating_sub(used))
    }

    /// Lists all provider quota rows recorded for `now`'s UTC day.
    pub async fn snapshot(&self, now: DateTime<Utc>) -> Result<Vec<QuotaStatus>, QuotaError> {
        let utc_day = utc_day_key(now);
        let rows = sqlx::query(
            r#"
            SELECT provider_id, utc_day, used_count, daily_limit, updated_at
            FROM daily_api_quotas
            WHERE utc_day = ?1
            ORDER BY provider_id ASC
            "#,
        )
        .bind(&utc_day)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let provider_id: String = row.try_get("provider_id")?;
            let day: String = row.try_get("utc_day")?;
            let used_i64: i64 = row.try_get("used_count")?;
            let limit_i64: i64 = row.try_get("daily_limit")?;
            let updated_at: String = row.try_get("updated_at")?;
            let used_count = u64::try_from(used_i64)
                .map_err(|_| QuotaError::CorruptState("negative used_count".to_string()))?;
            let daily_limit = u64::try_from(limit_i64)
                .map_err(|_| QuotaError::CorruptState("negative daily_limit".to_string()))?;
            out.push(QuotaStatus {
                provider_id,
                utc_day: day,
                used_count,
                daily_limit,
                remaining: daily_limit.saturating_sub(used_count),
                updated_at,
            });
        }
        Ok(out)
    }
}

fn utc_day_key(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%d").to_string()
}

fn validate_quota_provider_id(raw: &str) -> Result<String, QuotaError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
    {
        return Err(QuotaError::InvalidInput {
            field: "provider_id",
            reason: "must be 1..=64 ASCII lowercase alphanumeric, '_', '-', or '.' chars",
        });
    }
    Ok(trimmed)
}
