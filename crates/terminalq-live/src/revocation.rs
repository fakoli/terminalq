//! Durable SQLite-backed service binding revocation persistence and fail-closed
//! lookup enforcement across restarts (PRD R004 / TQ-117).
//!
//! Guarantees:
//! - Persists revoked `ServiceBinding`s, revoked principals, minimum active
//!   `policy_version` floors, and monotonic `revocation_epoch` counters durably
//!   in SQLite WAL tables (`live_revoked_bindings`, `live_revocation_state`,
//!   `live_revoked_binding_epochs`, `live_revoked_principals`, and
//!   `live_policy_version_floors`).
//! - Preserves full schema parity with `live_revoked_bindings` so revocations
//!   recorded by API/sidecar writers are immediately respected and hydrated
//!   across restarts.
//! - Fails closed on EVERY SQLite/store error — never treating a database
//!   error as "not revoked" (zero `.unwrap_or(0)` fallbacks).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use terminalq_domain::identity::PrincipalId;
use terminalq_runtime::revocation_bus::{
    RevocationBus as RuntimeRevocationBus, RevocationError as RuntimeRevocationError,
};
use thiserror::Error;

use crate::cache::{AdapterCacheKey, RevocationBus, RevocationEvent, RevocationReason};

/// Fail-closed errors returned by [`SqliteRevocationStore`].
#[derive(Debug, Error)]
pub enum RevocationStoreError {
    #[error("invalid revocation store identifier for {field}: {reason}")]
    InvalidIdentifier {
        field: &'static str,
        reason: &'static str,
    },

    #[error("revocation store SQLite operation failed: {0}")]
    Storage(#[from] sqlx::Error),

    #[error("corrupt persisted revocation store state: {0}")]
    CorruptState(String),
}

/// Persisted `ServiceBinding` revocation record reloaded across restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedRevokedBinding {
    pub binding_id: String,
    pub owner_principal_id: String,
    pub revocation_epoch: u64,
    pub revoked_at: DateTime<Utc>,
}

/// Persisted principal revocation record reloaded across restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedRevokedPrincipal {
    pub principal_id: String,
    pub revocation_epoch: u64,
    pub revoked_at: DateTime<Utc>,
}

/// Persisted minimum active `policy_version` floor for a principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedPolicyVersionFloor {
    pub principal_id: String,
    pub min_policy_version: u64,
    pub revocation_epoch: u64,
    pub updated_at: DateTime<Utc>,
}

/// Point-in-time consistent snapshot of all durable revocation state loaded from SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedRevocationSnapshot {
    pub epoch: u64,
    pub revoked_bindings: Vec<PersistedRevokedBinding>,
    pub revoked_principals: Vec<PersistedRevokedPrincipal>,
    pub policy_version_floors: Vec<PersistedPolicyVersionFloor>,
}

/// Durable SQLite store for `ServiceBinding` revocations, principal revocations,
/// policy-version floors, and monotonic `revocation_epoch` persistence.
///
/// Every lookup propagates SQLite errors fail-closed rather than defaulting to
/// "not revoked".
#[derive(Debug, Clone)]
pub struct SqliteRevocationStore {
    pool: SqlitePool,
}

impl SqliteRevocationStore {
    /// Opens (or creates) a private SQLite WAL revocation database at `path`
    /// and initializes all required revocation tables.
    pub async fn open(path: &Path) -> Result<Self, RevocationStoreError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(sqlx::Error::Io)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
                }
            }
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Self::from_pool(pool).await
    }

    /// Initializes the revocation schema on an existing SQLite pool.
    pub async fn from_pool(pool: SqlitePool) -> Result<Self, RevocationStoreError> {
        let store = Self { pool };
        store.init_schema().await?;
        Ok(store)
    }

    /// Wraps an existing SQLite pool without running `CREATE TABLE` migrations.
    ///
    /// Useful when reading an already-initialized database (or in fault-injection
    /// tests verifying fail-closed behavior when revocation tables are missing or
    /// unreadable).
    pub fn from_existing_pool_unchecked(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Returns a reference to the underlying SQLite connection pool.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Creates all durable revocation tables idempotently and seeds the monotonic
    /// epoch row (`id = 1`, `epoch = 1`) if absent.
    pub async fn init_schema(&self) -> Result<(), RevocationStoreError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS live_revoked_bindings (
                binding_id TEXT NOT NULL PRIMARY KEY,
                owner_principal_id TEXT NOT NULL,
                revoked_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS live_revocation_state (
                id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
                epoch INTEGER NOT NULL CHECK (epoch >= 1),
                updated_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "INSERT OR IGNORE INTO live_revocation_state (id, epoch, updated_at)
             VALUES (1, 1, '1970-01-01T00:00:00Z')",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS live_revoked_binding_epochs (
                binding_id TEXT NOT NULL PRIMARY KEY,
                owner_principal_id TEXT NOT NULL,
                revocation_epoch INTEGER NOT NULL CHECK (revocation_epoch >= 1),
                revoked_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS live_revoked_principals (
                principal_id TEXT NOT NULL PRIMARY KEY,
                revocation_epoch INTEGER NOT NULL CHECK (revocation_epoch >= 1),
                revoked_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS live_policy_version_floors (
                principal_id TEXT NOT NULL PRIMARY KEY,
                min_policy_version INTEGER NOT NULL CHECK (min_policy_version >= 1),
                revocation_epoch INTEGER NOT NULL CHECK (revocation_epoch >= 1),
                updated_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Durably revokes `binding_id` inside an atomic SQLite transaction, advancing
    /// the monotonic revocation epoch and updating both `live_revoked_bindings`
    /// and `live_revoked_binding_epochs`.
    pub async fn revoke_service_binding(
        &self,
        owner_principal_id: &str,
        binding_id: &str,
        revoked_at: DateTime<Utc>,
    ) -> Result<RevocationEvent, RevocationStoreError> {
        let binding_id = normalize_prefixed_binding_id(binding_id)?;
        let owner_principal_id = normalize_non_empty(owner_principal_id, "owner_principal_id")?;
        let revoked_at_str = format_utc(revoked_at);

        let mut tx = self.pool.begin().await?;
        let epoch = advance_epoch_in_tx(&mut tx, &revoked_at_str).await?;
        let epoch_i64 = u64_to_i64(epoch, "revocation_epoch")?;

        sqlx::query(
            "INSERT OR REPLACE INTO live_revoked_bindings (
                binding_id, owner_principal_id, revoked_at
             ) VALUES (?, ?, ?)",
        )
        .bind(&binding_id)
        .bind(&owner_principal_id)
        .bind(&revoked_at_str)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT OR REPLACE INTO live_revoked_binding_epochs (
                binding_id, owner_principal_id, revocation_epoch, revoked_at
             ) VALUES (?, ?, ?, ?)",
        )
        .bind(&binding_id)
        .bind(&owner_principal_id)
        .bind(epoch_i64)
        .bind(&revoked_at_str)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(RevocationEvent::ServiceBindingRevoked {
            service_binding_id: binding_id,
            epoch,
            revoked_at,
        })
    }

    /// Durably revokes `principal_id` inside an atomic SQLite transaction,
    /// advancing the monotonic revocation epoch.
    pub async fn revoke_principal(
        &self,
        principal_id: &PrincipalId,
        revoked_at: DateTime<Utc>,
    ) -> Result<RevocationEvent, RevocationStoreError> {
        let principal_str = principal_id.as_str().to_string();
        let revoked_at_str = format_utc(revoked_at);

        let mut tx = self.pool.begin().await?;
        let epoch = advance_epoch_in_tx(&mut tx, &revoked_at_str).await?;
        let epoch_i64 = u64_to_i64(epoch, "revocation_epoch")?;

        sqlx::query(
            "INSERT OR REPLACE INTO live_revoked_principals (
                principal_id, revocation_epoch, revoked_at
             ) VALUES (?, ?, ?)",
        )
        .bind(&principal_str)
        .bind(epoch_i64)
        .bind(&revoked_at_str)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(RevocationEvent::PrincipalRevoked {
            principal_id: principal_str,
            epoch,
            revoked_at,
        })
    }

    /// Durably advances the minimum active `policy_version` floor for `principal_id`
    /// inside an atomic SQLite transaction, advancing the monotonic revocation epoch.
    pub async fn advance_policy_version(
        &self,
        principal_id: &PrincipalId,
        min_policy_version: u64,
        updated_at: DateTime<Utc>,
    ) -> Result<RevocationEvent, RevocationStoreError> {
        let principal_str = principal_id.as_str().to_string();
        let updated_at_str = format_utc(updated_at);

        let mut tx = self.pool.begin().await?;
        let epoch = advance_epoch_in_tx(&mut tx, &updated_at_str).await?;
        let epoch_i64 = u64_to_i64(epoch, "revocation_epoch")?;

        let existing_min: Option<i64> = sqlx::query_scalar(
            "SELECT min_policy_version FROM live_policy_version_floors WHERE principal_id = ?",
        )
        .bind(&principal_str)
        .fetch_optional(&mut *tx)
        .await?;
        let existing_u64 = match existing_min {
            Some(v) => i64_to_positive_u64(v, "live_policy_version_floors.min_policy_version")?,
            None => 1,
        };
        let effective_min = existing_u64.max(min_policy_version.max(1));
        let effective_min_i64 = u64_to_i64(effective_min, "min_policy_version")?;

        sqlx::query(
            "INSERT OR REPLACE INTO live_policy_version_floors (
                principal_id, min_policy_version, revocation_epoch, updated_at
             ) VALUES (?, ?, ?, ?)",
        )
        .bind(&principal_str)
        .bind(effective_min_i64)
        .bind(epoch_i64)
        .bind(&updated_at_str)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(RevocationEvent::PolicyVersionAdvanced {
            principal_id: principal_str,
            min_policy_version: effective_min,
            epoch,
            updated_at,
        })
    }

    /// Checks whether `binding_id` is revoked in `live_revoked_bindings`.
    ///
    /// Fails closed on ANY SQLite error (never defaulting to `false`).
    pub async fn is_binding_revoked(&self, binding_id: &str) -> Result<bool, RevocationStoreError> {
        let binding_id = normalize_non_empty(binding_id, "binding_id")?;
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM live_revoked_bindings WHERE binding_id = ?")
                .bind(&binding_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(count > 0)
    }

    /// Returns the persisted monotonic revocation epoch, failing closed on any
    /// SQLite error or corrupt state.
    pub async fn current_epoch(&self) -> Result<u64, RevocationStoreError> {
        let epoch_opt: Option<i64> =
            sqlx::query_scalar("SELECT epoch FROM live_revocation_state WHERE id = 1")
                .fetch_optional(&self.pool)
                .await?;
        let Some(epoch_i64) = epoch_opt else {
            return Err(RevocationStoreError::CorruptState(
                "live_revocation_state singleton row is missing".to_string(),
            ));
        };
        i64_to_positive_u64(epoch_i64, "live_revocation_state.epoch")
    }

    /// Performs an authoritative fail-closed SQLite check for `key` (verifying
    /// principal revocation, `ServiceBinding` revocation, and `policy_version`
    /// floor directly against SQLite).
    ///
    /// Any SQLite query error returns
    /// [`RevocationReason::RevocationStoreUnavailable`] so callers fail closed
    /// with zero external network access.
    pub async fn verify_key_active(&self, key: &AdapterCacheKey) -> Result<u64, RevocationReason> {
        let map_store_err = |err: sqlx::Error| RevocationReason::RevocationStoreUnavailable {
            detail: err.to_string(),
        };

        let mut tx = self.pool.begin().await.map_err(map_store_err)?;

        let epoch_opt: Option<i64> =
            sqlx::query_scalar("SELECT epoch FROM live_revocation_state WHERE id = 1")
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_store_err)?;
        let current_epoch = match epoch_opt {
            Some(v) => i64_to_positive_u64(v, "live_revocation_state.epoch").map_err(|err| {
                RevocationReason::RevocationStoreUnavailable {
                    detail: err.to_string(),
                }
            })?,
            None => {
                return Err(RevocationReason::RevocationStoreUnavailable {
                    detail: "live_revocation_state singleton row is missing".to_string(),
                });
            }
        };

        let principal_rev_epoch: Option<i64> = sqlx::query_scalar(
            "SELECT revocation_epoch FROM live_revoked_principals WHERE principal_id = ?",
        )
        .bind(&key.principal_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_store_err)?;
        if let Some(rev_epoch_i64) = principal_rev_epoch {
            let rev_epoch = u64::try_from(rev_epoch_i64)
                .ok()
                .filter(|&v| v >= 1)
                .unwrap_or(current_epoch);
            return Err(RevocationReason::PrincipalRevoked {
                principal_id: key.principal_id.clone(),
                epoch: rev_epoch,
            });
        }

        if let Some(binding_id) = &key.service_binding_id {
            let binding_row = sqlx::query(
                "SELECT r.binding_id, e.revocation_epoch
                 FROM live_revoked_bindings r
                 LEFT JOIN live_revoked_binding_epochs e ON r.binding_id = e.binding_id
                 WHERE r.binding_id = ?",
            )
            .bind(binding_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_store_err)?;
            if let Some(row) = binding_row {
                let row_epoch_opt: Option<i64> =
                    row.try_get("revocation_epoch").map_err(map_store_err)?;
                let rev_epoch = row_epoch_opt
                    .and_then(|v| u64::try_from(v).ok())
                    .filter(|&v| v >= 1)
                    .unwrap_or(current_epoch);
                return Err(RevocationReason::ServiceBindingRevoked {
                    service_binding_id: binding_id.clone(),
                    epoch: rev_epoch,
                });
            }
        }

        let floor_row = sqlx::query(
            "SELECT min_policy_version, revocation_epoch
             FROM live_policy_version_floors
             WHERE principal_id = ?",
        )
        .bind(&key.principal_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_store_err)?;
        if let Some(row) = floor_row {
            let min_pv_i64: i64 = row.try_get("min_policy_version").map_err(map_store_err)?;
            let rev_epoch_i64: i64 = row.try_get("revocation_epoch").map_err(map_store_err)?;
            let min_pv = i64_to_positive_u64(min_pv_i64, "min_policy_version").map_err(|err| {
                RevocationReason::RevocationStoreUnavailable {
                    detail: err.to_string(),
                }
            })?;
            if key.policy_version < min_pv {
                let rev_epoch = u64::try_from(rev_epoch_i64)
                    .ok()
                    .filter(|&v| v >= 1)
                    .unwrap_or(current_epoch);
                return Err(RevocationReason::PolicyVersionSuperseded {
                    principal_id: key.principal_id.clone(),
                    policy_version: key.policy_version,
                    min_active_policy_version: min_pv,
                    epoch: rev_epoch,
                });
            }
        }

        Ok(current_epoch)
    }

    /// Loads a consistent point-in-time snapshot of all durable revocation state
    /// from SQLite, failing closed on any SQLite or deserialization error.
    pub async fn load_snapshot(&self) -> Result<PersistedRevocationSnapshot, RevocationStoreError> {
        let mut tx = self.pool.begin().await?;

        let epoch_opt: Option<i64> =
            sqlx::query_scalar("SELECT epoch FROM live_revocation_state WHERE id = 1")
                .fetch_optional(&mut *tx)
                .await?;
        let mut max_epoch = match epoch_opt {
            Some(v) => i64_to_positive_u64(v, "live_revocation_state.epoch")?,
            None => {
                return Err(RevocationStoreError::CorruptState(
                    "live_revocation_state singleton row is missing".to_string(),
                ));
            }
        };

        let binding_rows = sqlx::query(
            "SELECT r.binding_id, r.owner_principal_id, r.revoked_at, e.revocation_epoch
             FROM live_revoked_bindings r
             LEFT JOIN live_revoked_binding_epochs e ON r.binding_id = e.binding_id
             ORDER BY COALESCE(e.revocation_epoch, 0) ASC, r.binding_id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;

        let mut bindings_by_id: BTreeMap<String, PersistedRevokedBinding> = BTreeMap::new();
        for row in binding_rows {
            let binding_id: String = row.try_get("binding_id")?;
            let owner_principal_id: String = row.try_get("owner_principal_id")?;
            let revoked_at_raw: String = row.try_get("revoked_at")?;
            let row_epoch_opt: Option<i64> = row.try_get("revocation_epoch")?;
            let revoked_at =
                parse_rfc3339_utc(&revoked_at_raw, "live_revoked_bindings.revoked_at")?;
            let revocation_epoch = match row_epoch_opt {
                Some(v) => i64_to_positive_u64(v, "live_revoked_binding_epochs.revocation_epoch")?,
                None => max_epoch,
            };
            max_epoch = max_epoch.max(revocation_epoch);
            bindings_by_id.insert(
                binding_id.clone(),
                PersistedRevokedBinding {
                    binding_id,
                    owner_principal_id,
                    revocation_epoch,
                    revoked_at,
                },
            );
        }

        let principal_rows = sqlx::query(
            "SELECT principal_id, revocation_epoch, revoked_at
             FROM live_revoked_principals
             ORDER BY revocation_epoch ASC, principal_id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut revoked_principals = Vec::with_capacity(principal_rows.len());
        for row in principal_rows {
            let principal_id: String = row.try_get("principal_id")?;
            let rev_epoch_i64: i64 = row.try_get("revocation_epoch")?;
            let revoked_at_raw: String = row.try_get("revoked_at")?;
            let revocation_epoch =
                i64_to_positive_u64(rev_epoch_i64, "live_revoked_principals.revocation_epoch")?;
            let revoked_at =
                parse_rfc3339_utc(&revoked_at_raw, "live_revoked_principals.revoked_at")?;
            max_epoch = max_epoch.max(revocation_epoch);
            revoked_principals.push(PersistedRevokedPrincipal {
                principal_id,
                revocation_epoch,
                revoked_at,
            });
        }

        let floor_rows = sqlx::query(
            "SELECT principal_id, min_policy_version, revocation_epoch, updated_at
             FROM live_policy_version_floors
             ORDER BY revocation_epoch ASC, principal_id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut policy_version_floors = Vec::with_capacity(floor_rows.len());
        for row in floor_rows {
            let principal_id: String = row.try_get("principal_id")?;
            let min_pv_i64: i64 = row.try_get("min_policy_version")?;
            let rev_epoch_i64: i64 = row.try_get("revocation_epoch")?;
            let updated_at_raw: String = row.try_get("updated_at")?;
            let min_policy_version =
                i64_to_positive_u64(min_pv_i64, "live_policy_version_floors.min_policy_version")?;
            let revocation_epoch =
                i64_to_positive_u64(rev_epoch_i64, "live_policy_version_floors.revocation_epoch")?;
            let updated_at =
                parse_rfc3339_utc(&updated_at_raw, "live_policy_version_floors.updated_at")?;
            max_epoch = max_epoch.max(revocation_epoch);
            policy_version_floors.push(PersistedPolicyVersionFloor {
                principal_id,
                min_policy_version,
                revocation_epoch,
                updated_at,
            });
        }

        Ok(PersistedRevocationSnapshot {
            epoch: max_epoch,
            revoked_bindings: bindings_by_id.into_values().collect(),
            revoked_principals,
            policy_version_floors,
        })
    }

    /// Hydrates a live adapter [`RevocationBus`] from SQLite, preserving exact
    /// persisted revocation epochs and synchronously purging any attached caches.
    pub async fn hydrate_live_bus(&self, bus: &RevocationBus) -> Result<u64, RevocationStoreError> {
        let snapshot = self.load_snapshot().await?;
        let epoch = snapshot.epoch;
        bus.hydrate_from_snapshot(&snapshot);
        Ok(epoch)
    }

    /// Opens a fresh [`RevocationBus`] attached to this durable SQLite store and
    /// pre-hydrated with all persisted revocations and monotonic revocation epochs.
    pub async fn open_live_bus(&self) -> Result<Arc<RevocationBus>, RevocationStoreError> {
        RevocationBus::open_with_store(Arc::new(self.clone())).await
    }

    /// Hydrates a `terminalq-runtime` [`RuntimeRevocationBus`] from durable SQLite
    /// revocation state across server restarts.
    ///
    /// Fails closed on any unparseable identifier or rejected revocation replay
    /// (allowing only idempotent `PolicyVersionRegression` when re-hydrating an
    /// already-advanced bus).
    pub async fn hydrate_runtime_bus(
        &self,
        runtime_bus: &RuntimeRevocationBus,
    ) -> Result<u64, RevocationStoreError> {
        let snapshot = self.load_snapshot().await?;
        for binding in &snapshot.revoked_bindings {
            runtime_bus
                .revoke_service_binding(&binding.binding_id, binding.revoked_at)
                .map_err(|err| {
                    RevocationStoreError::CorruptState(format!(
                        "failed to hydrate revoked service binding {:?}: {err}",
                        binding.binding_id
                    ))
                })?;
        }
        for principal in &snapshot.revoked_principals {
            let parsed = PrincipalId::parse(&principal.principal_id).map_err(|err| {
                RevocationStoreError::CorruptState(format!(
                    "invalid persisted revoked principal_id {:?}: {err}",
                    principal.principal_id
                ))
            })?;
            runtime_bus
                .revoke_principal(&parsed, principal.revoked_at)
                .map_err(|err| {
                    RevocationStoreError::CorruptState(format!(
                        "failed to hydrate revoked principal {:?}: {err}",
                        principal.principal_id
                    ))
                })?;
        }
        for floor in &snapshot.policy_version_floors {
            let parsed = PrincipalId::parse(&floor.principal_id).map_err(|err| {
                RevocationStoreError::CorruptState(format!(
                    "invalid persisted policy_version_floor principal_id {:?}: {err}",
                    floor.principal_id
                ))
            })?;
            match runtime_bus.advance_policy_version(
                &parsed,
                floor.min_policy_version,
                floor.updated_at,
            ) {
                Ok(_) | Err(RuntimeRevocationError::PolicyVersionRegression { .. }) => {}
                Err(err) => {
                    return Err(RevocationStoreError::CorruptState(format!(
                        "failed to hydrate policy_version_floor for {:?}: {err}",
                        floor.principal_id
                    )));
                }
            }
        }
        Ok(snapshot.epoch)
    }
}

async fn advance_epoch_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    now_rfc3339: &str,
) -> Result<u64, RevocationStoreError> {
    sqlx::query(
        "UPDATE live_revocation_state
         SET epoch = epoch + 1, updated_at = ?
         WHERE id = 1",
    )
    .bind(now_rfc3339)
    .execute(&mut **tx)
    .await?;

    let epoch_opt: Option<i64> =
        sqlx::query_scalar("SELECT epoch FROM live_revocation_state WHERE id = 1")
            .fetch_optional(&mut **tx)
            .await?;
    let Some(epoch_i64) = epoch_opt else {
        return Err(RevocationStoreError::CorruptState(
            "live_revocation_state singleton row is missing".to_string(),
        ));
    };
    i64_to_positive_u64(epoch_i64, "live_revocation_state.epoch")
}

fn normalize_prefixed_binding_id(raw: &str) -> Result<String, RevocationStoreError> {
    let trimmed = normalize_non_empty(raw, "binding_id")?;
    let Some((prefix, rest)) = trimmed.split_once('_') else {
        return Err(RevocationStoreError::InvalidIdentifier {
            field: "binding_id",
            reason: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        });
    };
    let prefix_ok = prefix
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase())
        && prefix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = rest
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && rest
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'));
    if !prefix_ok || !rest_ok {
        return Err(RevocationStoreError::InvalidIdentifier {
            field: "binding_id",
            reason: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        });
    }
    Ok(trimmed)
}

fn normalize_non_empty(raw: &str, field: &'static str) -> Result<String, RevocationStoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(|c| c.is_control()) {
        return Err(RevocationStoreError::InvalidIdentifier {
            field,
            reason: "identifier must be 1..=128 non-blank printable characters",
        });
    }
    Ok(trimmed.to_string())
}

fn format_utc(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_rfc3339_utc(raw: &str, field: &str) -> Result<DateTime<Utc>, RevocationStoreError> {
    DateTime::parse_from_rfc3339(raw.trim())
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|err| RevocationStoreError::CorruptState(format!("invalid {field}: {err}")))
}

fn i64_to_positive_u64(raw: i64, field: &str) -> Result<u64, RevocationStoreError> {
    u64::try_from(raw).ok().filter(|&v| v >= 1).ok_or_else(|| {
        RevocationStoreError::CorruptState(format!("{field} must be >= 1, found {raw}"))
    })
}

fn u64_to_i64(raw: u64, field: &str) -> Result<i64, RevocationStoreError> {
    i64::try_from(raw).map_err(|_| {
        RevocationStoreError::CorruptState(format!("{field} exceeds SQLite i64 range: {raw}"))
    })
}
