//! Isolated live-mode SQLite persistence for validated local portfolio books.
//!
//! Uses `terminalq-store`'s transactional `AtomicMutationStore` (`BEGIN IMMEDIATE`)
//! on a dedicated live SQLite database (never seeded with synthetic demo holdings),
//! enforces principal-scoped `idempotency_key` replay and `409`-mapped conflict
//! detection, associates each book with an owner-scoped read-only `ServiceBinding`
//! with zero automatic bot/room access, and returns an explicit unconfigured state
//! before any local book has been imported.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::startup::{SEED_OWNER_PRINCIPAL_ID, open_local};
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent};
use thiserror::Error;

use crate::portfolio_ingest::{PortfolioIngestFormat, ValidatedPortfolioBook, hex_lower};

/// Dedicated live-store room identifier for owner-scoped portfolio imports.
pub const LIVE_PORTFOLIO_ROOM_ID: &str = "room_live_portfolio";

/// Idempotency operation name for live portfolio imports.
pub const LIVE_PORTFOLIO_OPERATION: &str = "portfolio.import";

/// Resource state `kind` tag persisted in `resource_states.state_json`.
const LIVE_PORTFOLIO_RESOURCE_KIND: &str = "live_portfolio_import";

/// Access mode for the owner-scoped portfolio `ServiceBinding` (PRD R005 / D006).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingAccessMode {
    ReadOnly,
}

/// Owner-scoped read-only `ServiceBinding` metadata linked to an imported live book.
///
/// Never grants automatic bot or room access and never stores literal credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortfolioServiceBinding {
    pub binding_id: String,
    pub owner_principal_id: String,
    pub access_mode: BindingAccessMode,
    pub automatic_bot_access: bool,
    pub automatic_room_access: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_ref: Option<String>,
}

/// Durable record persisted atomically inside the isolated live SQLite store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedPortfolioImport {
    pub kind: String,
    pub import_id: String,
    /// Monotonic committed room revision assigned transactionally by
    /// `AtomicMutationStore` via `final_room_revision_json_pointer`.
    pub room_revision: u64,
    pub owner_principal_id: String,
    pub source_format: PortfolioIngestFormat,
    pub imported_at: String,
    pub service_binding: PortfolioServiceBinding,
    pub book: ValidatedPortfolioBook,
}

/// Input request for committing a validated local portfolio book into the live store.
#[derive(Debug, Clone)]
pub struct ImportPortfolioRequest {
    pub owner_principal_id: PrincipalId,
    pub idempotency_key: IdempotencyKey,
    pub source_format: PortfolioIngestFormat,
    pub book: ValidatedPortfolioBook,
    pub imported_at: DateTime<Utc>,
    pub vault_ref: Option<String>,
}

/// Receipt returned after an atomic portfolio import or idempotent replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioImportReceipt {
    pub import_id: String,
    pub room_revision: u64,
    pub entity_revision: u64,
    pub replayed: bool,
    pub record: PersistedPortfolioImport,
}

/// Explicit result of querying live mode for the current local portfolio book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LiveBookQueryState {
    /// No local portfolio book has been imported yet; live mode never falls back
    /// to synthetic demo holdings.
    Unconfigured { message: String },
    /// A validated local portfolio book is persisted in the isolated live store.
    Configured {
        room_revision: u64,
        latest: Box<PersistedPortfolioImport>,
    },
}

/// Fail-closed live portfolio store errors.
#[derive(Debug, Error)]
pub enum LivePortfolioStoreError {
    #[error("live portfolio store is unconfigured: no local portfolio book has been imported")]
    Unconfigured,

    #[error(
        "idempotency key {idempotency_key:?} was already used for a different portfolio import"
    )]
    ImportConflict { idempotency_key: String },

    #[error("actor is not authorized to access the live portfolio store")]
    Unauthorized,

    #[error("refusing to open synthetic Night Wire store in live mode")]
    SyntheticStoreForbidden,

    #[error("invalid live store identifier: {0}")]
    InvalidIdentifier(String),

    #[error("live store storage failure: {0}")]
    Storage(#[from] sqlx::Error),

    #[error("live store mutation failure: {0}")]
    Mutation(#[from] MutationError),

    #[error("corrupt persisted live portfolio record: {0}")]
    CorruptState(String),
}

/// Lightweight deserialization probe to filter `resource_states.state_json`
/// without allocating a full `serde_json::Value` DOM for every resource.
#[derive(Debug, Deserialize)]
struct KindProbe<'a> {
    #[serde(default)]
    kind: Option<&'a str>,
}

/// Isolated live-mode portfolio store backed by `terminalq-store`'s `AtomicMutationStore`.
#[derive(Debug, Clone)]
pub struct LivePortfolioStore {
    pool: SqlitePool,
    mutations: AtomicMutationStore,
    room_id: RoomId,
    owner_principal_id: PrincipalId,
}

/// Inspects an existing SQLite file in strict read-only mode before `open_local`
/// touches permissions, WAL/SHM sidecars, or migrations, failing closed if it
/// is a synthetic Night Wire store.
async fn reject_existing_synthetic_store_readonly(
    path: &Path,
) -> Result<(), LivePortfolioStoreError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Ok(()),
    };
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Ok(());
    }

    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(true);
    let Ok(ro_pool) = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
    else {
        // Let `open_local` perform its canonical corrupt/incompatible store error handling.
        return Ok(());
    };

    let has_rooms_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'rooms'",
    )
    .fetch_one(&ro_pool)
    .await
    .unwrap_or(0);

    let synthetic_room_count: i64 = if has_rooms_table > 0 {
        sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
            .fetch_one(&ro_pool)
            .await
            .unwrap_or(0)
    } else {
        0
    };

    ro_pool.close().await;

    if synthetic_room_count > 0 {
        return Err(LivePortfolioStoreError::SyntheticStoreForbidden);
    }
    Ok(())
}

impl LivePortfolioStore {
    /// Opens or creates an isolated live SQLite store at `live_db_path` without
    /// seeding synthetic Night Wire demo data, and provisions the owner-only
    /// live portfolio scope.
    pub async fn open(live_db_path: &Path) -> Result<Self, LivePortfolioStoreError> {
        let owner = PrincipalId::parse(SEED_OWNER_PRINCIPAL_ID)
            .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))?;
        Self::open_for_owner(live_db_path, owner, "Local Owner").await
    }

    /// Opens or creates an isolated live SQLite store for an explicit human owner.
    pub async fn open_for_owner(
        live_db_path: &Path,
        owner_principal_id: PrincipalId,
        owner_display_name: &str,
    ) -> Result<Self, LivePortfolioStoreError> {
        // Inspect existing DB read-only first so rejecting a synthetic store
        // never mutates its permissions, WAL sidecars, or seed rows.
        reject_existing_synthetic_store_readonly(live_db_path).await?;

        let room_id = RoomId::parse(LIVE_PORTFOLIO_ROOM_ID)
            .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))?;

        // Never seed synthetic Night Wire room/demo holdings (`seed_night_wire = false`).
        let pool = open_local(live_db_path, false).await?;

        let init_result: Result<AtomicMutationStore, LivePortfolioStoreError> = async {
            // Double-check after open in case the DB was raced before open_local.
            let synthetic_room_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
                    .fetch_one(&pool)
                    .await?;
            if synthetic_room_count > 0 {
                return Err(LivePortfolioStoreError::SyntheticStoreForbidden);
            }

            // Check whether the live portfolio room already exists before inserting
            // any principal/room rows so an unauthorized caller never mutates state.
            let existing_owner: Option<String> =
                sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
                    .bind(room_id.as_str())
                    .fetch_optional(&pool)
                    .await?;
            match existing_owner {
                Some(persisted_owner) => {
                    if persisted_owner != owner_principal_id.as_str() {
                        return Err(LivePortfolioStoreError::Unauthorized);
                    }
                }
                None => {
                    // Provision the human owner principal and owner-only live portfolio room
                    // (zero bot members; SQLite triggers enforce owner is human).
                    let now_rfc3339 = "2026-01-10T09:00:00Z";
                    sqlx::query(
                        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
                         VALUES (?, 'human', ?, ?)",
                    )
                    .bind(owner_principal_id.as_str())
                    .bind(owner_display_name)
                    .bind(now_rfc3339)
                    .execute(&pool)
                    .await?;

                    sqlx::query(
                        "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
                         VALUES (?, ?, 'Live Portfolio Store', ?)",
                    )
                    .bind(room_id.as_str())
                    .bind(owner_principal_id.as_str())
                    .bind(now_rfc3339)
                    .execute(&pool)
                    .await?;
                }
            }

            let mutations = AtomicMutationStore::new(pool.clone());
            mutations.initialize().await?;
            Ok(mutations)
        }
        .await;

        let mutations = match init_result {
            Ok(mutations) => mutations,
            Err(error) => {
                pool.close().await;
                return Err(error);
            }
        };

        Ok(Self {
            pool,
            mutations,
            room_id,
            owner_principal_id,
        })
    }

    /// Returns a reference to the underlying `AtomicMutationStore`.
    pub const fn mutations(&self) -> &AtomicMutationStore {
        &self.mutations
    }

    /// Returns the live portfolio room identifier.
    pub const fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    /// Returns the human owner principal identifier.
    pub const fn owner_principal_id(&self) -> &PrincipalId {
        &self.owner_principal_id
    }

    /// Atomically persists a validated portfolio book via `AtomicMutationStore`,
    /// enforcing principal-scoped `idempotency_key` replay and conflict detection.
    pub async fn import_book(
        &self,
        mut request: ImportPortfolioRequest,
    ) -> Result<PortfolioImportReceipt, LivePortfolioStoreError> {
        let occurred_at = request.imported_at.format("%Y-%m-%dT%H:%M:%SZ").to_string();

        // Always recompute the canonical book digest over all semantic fields
        // instead of trusting a caller-supplied `content_sha256`.
        let canonical_book_sha256 = request.book.recompute_content_sha256();
        request.book.content_sha256 = canonical_book_sha256.clone();

        // Semantic request fingerprint excludes wall-clock timestamps so transport
        // retries with the same key and book replay cleanly, while conflicting
        // books or options under the same key fail closed with ImportConflict (409).
        let fingerprint_payload = serde_json::json!({
            "operation": LIVE_PORTFOLIO_OPERATION,
            "owner_principal_id": request.owner_principal_id.as_str(),
            "room_id": self.room_id.as_str(),
            "source_format": request.source_format,
            "book_sha256": canonical_book_sha256,
            "vault_ref": request.vault_ref,
        });
        let fingerprint_bytes = serde_json::to_vec(&fingerprint_payload)
            .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
        let request_fingerprint = RequestFingerprint::from_bytes(&fingerprint_bytes);

        // Derive deterministic contract-valid resource and event identifiers from
        // principal + idempotency key + canonical content digest.
        let mut id_hasher = Sha256::new();
        id_hasher.update(request.owner_principal_id.as_str().as_bytes());
        id_hasher.update(b"|");
        id_hasher.update(request.idempotency_key.as_str().as_bytes());
        id_hasher.update(b"|");
        id_hasher.update(canonical_book_sha256.as_bytes());
        let id_hex = hex_lower(&id_hasher.finalize());
        let short_hex = &id_hex[..16];

        let import_id = format!("book_live_{short_hex}");
        let resource_id = ResourceId::parse(&import_id)
            .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))?;
        let event_id = EventId::parse(format!("evt_live_book_{short_hex}"))
            .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))?;

        let binding_id = format!("svc_live_portfolio_{short_hex}");
        let mut record = PersistedPortfolioImport {
            kind: LIVE_PORTFOLIO_RESOURCE_KIND.to_string(),
            import_id: import_id.clone(),
            // Replaced inside the serialized `BEGIN IMMEDIATE` transaction via
            // `final_room_revision_json_pointer: Some("/room_revision")`.
            room_revision: 0,
            owner_principal_id: request.owner_principal_id.as_str().to_string(),
            source_format: request.source_format,
            imported_at: occurred_at.clone(),
            service_binding: PortfolioServiceBinding {
                binding_id,
                owner_principal_id: request.owner_principal_id.as_str().to_string(),
                access_mode: BindingAccessMode::ReadOnly,
                automatic_bot_access: false,
                automatic_room_access: false,
                vault_ref: request.vault_ref,
            },
            book: request.book,
        };

        let state_json = serde_json::to_string(&record)
            .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;

        let event_payload = serde_json::json!({
            "artifact_id": resource_id.as_str(),
            "artifact_kind": "book",
            "revision": 1u64,
            "version": 1u64,
            "status": "current",
        })
        .to_string();
        let event = NewEvent::new(event_id, "artifact.published", event_payload, &occurred_at)?;

        let mutation = CreateResourceMutation {
            actor_principal_id: request.owner_principal_id.clone(),
            operation: LIVE_PORTFOLIO_OPERATION.to_string(),
            idempotency_key: request.idempotency_key.clone(),
            request_fingerprint,
            room_id: self.room_id.clone(),
            resource_id,
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: Some("/room_revision".to_string()),
            state_json,
            occurred_at,
            events: vec![event],
        };

        let outcome = match self.mutations.create_resource(mutation).await {
            Ok(outcome) => outcome,
            Err(MutationError::IdempotencyConflict) => {
                return Err(LivePortfolioStoreError::ImportConflict {
                    idempotency_key: request.idempotency_key.as_str().to_string(),
                });
            }
            Err(MutationError::ActorNotRoomMember) => {
                return Err(LivePortfolioStoreError::Unauthorized);
            }
            Err(other) => return Err(LivePortfolioStoreError::Mutation(other)),
        };

        let receipt = outcome.receipt();
        let committed_record = if outcome.replayed() {
            let state = self
                .mutations
                .resource_state(receipt.resource_id())
                .await?
                .ok_or_else(|| {
                    LivePortfolioStoreError::CorruptState(
                        "replayed import resource state is missing".to_string(),
                    )
                })?;
            serde_json::from_str::<PersistedPortfolioImport>(state.state_json())
                .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?
        } else {
            record.room_revision = receipt.room_revision().get();
            record
        };

        Ok(PortfolioImportReceipt {
            import_id: receipt.resource_id().as_str().to_string(),
            room_revision: receipt.room_revision().get(),
            entity_revision: receipt.entity_revision().get(),
            replayed: outcome.replayed(),
            record: committed_record,
        })
    }

    /// Queries the most recently committed live portfolio book for an authorized actor,
    /// ordered strictly by monotonic committed `room_revision`.
    ///
    /// Returns [`LiveBookQueryState::Unconfigured`] when no local book has been
    /// imported; never reads any synthetic database or substitutes demo holdings.
    pub async fn latest_import(
        &self,
        actor_principal_id: &PrincipalId,
    ) -> Result<LiveBookQueryState, LivePortfolioStoreError> {
        let snapshot = match self
            .mutations
            .authorized_room_snapshot(&self.room_id, actor_principal_id)
            .await
        {
            Ok(snapshot) => snapshot,
            Err(MutationError::ActorNotRoomMember) => {
                return Err(LivePortfolioStoreError::Unauthorized);
            }
            Err(other) => return Err(LivePortfolioStoreError::Mutation(other)),
        };

        let mut best: Option<PersistedPortfolioImport> = None;
        for resource in snapshot.resources() {
            let probe: KindProbe<'_> = serde_json::from_str(resource.state_json())
                .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
            if probe.kind != Some(LIVE_PORTFOLIO_RESOURCE_KIND) {
                continue;
            }
            let parsed: PersistedPortfolioImport = serde_json::from_str(resource.state_json())
                .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;

            let replace = match &best {
                None => true,
                Some(best_rec) => parsed.room_revision > best_rec.room_revision,
            };
            if replace {
                best = Some(parsed);
            }
        }

        match best {
            None => Ok(LiveBookQueryState::Unconfigured {
                message: "No local portfolio book has been imported into the live store."
                    .to_string(),
            }),
            Some(latest) => Ok(LiveBookQueryState::Configured {
                room_revision: snapshot.metadata().revision().get(),
                latest: Box::new(latest),
            }),
        }
    }

    /// Returns the latest imported live portfolio book or fails closed with
    /// [`LivePortfolioStoreError::Unconfigured`].
    pub async fn require_latest_import(
        &self,
        actor_principal_id: &PrincipalId,
    ) -> Result<PersistedPortfolioImport, LivePortfolioStoreError> {
        match self.latest_import(actor_principal_id).await? {
            LiveBookQueryState::Unconfigured { .. } => Err(LivePortfolioStoreError::Unconfigured),
            LiveBookQueryState::Configured { latest, .. } => Ok(*latest),
        }
    }

    /// Closes the underlying SQLite connection pool cleanly.
    pub async fn close(self) {
        self.pool.close().await;
    }
}
