//! Auth-partitioned, revocation-aware adapter cache (PRD R007 / D006).
//!
//! Cache keys strictly partition on the 5-tuple:
//! `(principal_id, service_binding_id, policy_version, provider_id, canonical_query)`.
//!
//! Distinct principals, service bindings, policy versions, providers, or
//! canonical queries never share cache entries. [`RevocationBus`] enforces
//! synchronous immediate invalidation across all attached caches whenever a
//! `ServiceBinding` is revoked, a principal is revoked, or a principal's
//! minimum active `policy_version` advances—and blocks stale in-flight writes
//! from re-populating revoked entries.

use std::collections::HashMap;
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use terminalq_domain::identity::PrincipalId;
use thiserror::Error;
use tokio::sync::broadcast;

use crate::http_client::{is_sensitive_param_name, looks_like_secret_value};
use crate::revocation::{PersistedRevocationSnapshot, RevocationStoreError, SqliteRevocationStore};

/// Default maximum number of cached entries retained per [`AuthPartitionedCache`].
pub const DEFAULT_MAX_CACHE_ENTRIES: usize = 1024;

/// Default broadcast channel capacity on [`RevocationBus`].
const REVOCATION_BROADCAST_CAPACITY: usize = 256;

/// Validated 5-tuple cache key partitioning every live adapter observation by
/// authorization context and canonical query.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AdapterCacheKey {
    pub principal_id: String,
    pub service_binding_id: Option<String>,
    pub policy_version: u64,
    pub provider_id: String,
    pub canonical_query: String,
}

impl AdapterCacheKey {
    /// Builds a cache key bound to a concrete `ServiceBinding`.
    pub fn for_binding(
        principal_id: &PrincipalId,
        service_binding_id: impl Into<String>,
        policy_version: u64,
        provider_id: impl Into<String>,
        canonical_query: impl Into<String>,
    ) -> Result<Self, CacheError> {
        let binding_id = validate_identifier(service_binding_id.into(), "service_binding_id")?;
        Self::build(
            principal_id,
            Some(binding_id),
            policy_version,
            provider_id.into(),
            canonical_query.into(),
        )
    }

    /// Builds a cache key with an optional `ServiceBinding` (for unauthenticated
    /// public read-only providers such as SEC EDGAR).
    pub fn new(
        principal_id: &PrincipalId,
        service_binding_id: Option<String>,
        policy_version: u64,
        provider_id: impl Into<String>,
        canonical_query: impl Into<String>,
    ) -> Result<Self, CacheError> {
        let validated_binding = match service_binding_id {
            Some(id) => Some(validate_identifier(id, "service_binding_id")?),
            None => None,
        };
        Self::build(
            principal_id,
            validated_binding,
            policy_version,
            provider_id.into(),
            canonical_query.into(),
        )
    }

    fn build(
        principal_id: &PrincipalId,
        service_binding_id: Option<String>,
        policy_version: u64,
        provider_id: String,
        canonical_query: String,
    ) -> Result<Self, CacheError> {
        if policy_version == 0 {
            return Err(CacheError::InvalidKey {
                field: "policy_version",
                reason: "policy_version must be >= 1",
            });
        }
        let provider_id = validate_provider_id(provider_id)?;
        let canonical_query = sanitize_canonical_query_key(&canonical_query)?;
        Ok(Self {
            principal_id: principal_id.as_str().to_string(),
            service_binding_id,
            policy_version,
            provider_id,
            canonical_query,
        })
    }
}

/// Reason why a cache lookup or write was blocked by [`RevocationBus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RevocationReason {
    ServiceBindingRevoked {
        service_binding_id: String,
        epoch: u64,
    },
    PrincipalRevoked {
        principal_id: String,
        epoch: u64,
    },
    PolicyVersionSuperseded {
        principal_id: String,
        policy_version: u64,
        min_active_policy_version: u64,
        epoch: u64,
    },
    RevocationStoreUnavailable {
        detail: String,
    },
}

/// Event emitted on [`RevocationBus`] whenever authorization state invalidates
/// cached observations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RevocationEvent {
    ServiceBindingRevoked {
        service_binding_id: String,
        epoch: u64,
        revoked_at: DateTime<Utc>,
    },
    PrincipalRevoked {
        principal_id: String,
        epoch: u64,
        revoked_at: DateTime<Utc>,
    },
    PolicyVersionAdvanced {
        principal_id: String,
        min_policy_version: u64,
        epoch: u64,
        updated_at: DateTime<Utc>,
    },
}

impl RevocationEvent {
    pub const fn epoch(&self) -> u64 {
        match self {
            Self::ServiceBindingRevoked { epoch, .. }
            | Self::PrincipalRevoked { epoch, .. }
            | Self::PolicyVersionAdvanced { epoch, .. } => *epoch,
        }
    }
}

/// Synchronous revocation listener registered by [`AuthPartitionedCache`] on [`RevocationBus`].
trait RevocationListener: Send + Sync {
    fn on_revocation(&self, event: &RevocationEvent);
}

#[derive(Default)]
struct RevocationState {
    epoch: u64,
    revoked_bindings: HashMap<String, u64>,
    revoked_principals: HashMap<String, u64>,
    min_policy_versions: HashMap<String, u64>,
    listeners: Vec<Weak<dyn RevocationListener>>,
}

/// Monotonic revocation bus compatible with `04-memory-services`' immediate
/// invalidation guarantees.
///
/// Revoking a `ServiceBinding`, revoking a principal, or advancing a principal's
/// `policy_version` synchronously purges all affected entries from every
/// attached [`AuthPartitionedCache`] and broadcasts the [`RevocationEvent`] to
/// async subscribers.
pub struct RevocationBus {
    state: RwLock<RevocationState>,
    tx: broadcast::Sender<RevocationEvent>,
    durable_store: Option<Arc<SqliteRevocationStore>>,
}

impl std::fmt::Debug for RevocationBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevocationBus")
            .field("epoch", &self.epoch())
            .field("has_durable_store", &self.durable_store.is_some())
            .finish()
    }
}

impl RevocationBus {
    /// Creates a new revocation bus initialized at epoch `1`.
    pub fn new() -> Arc<Self> {
        let (tx, _) = broadcast::channel(REVOCATION_BROADCAST_CAPACITY);
        Arc::new(Self {
            state: RwLock::new(RevocationState {
                epoch: 1,
                ..RevocationState::default()
            }),
            tx,
            durable_store: None,
        })
    }

    /// Opens a revocation bus backed by `store` and pre-hydrated with all
    /// persisted revocations and monotonic revocation epochs across restarts.
    ///
    /// Fails closed if SQLite cannot be read.
    pub async fn open_with_store(
        store: Arc<SqliteRevocationStore>,
    ) -> Result<Arc<Self>, RevocationStoreError> {
        let snapshot = store.load_snapshot().await?;
        let (tx, _) = broadcast::channel(REVOCATION_BROADCAST_CAPACITY);
        let bus = Arc::new(Self {
            state: RwLock::new(RevocationState {
                epoch: snapshot.epoch.max(1),
                ..RevocationState::default()
            }),
            tx,
            durable_store: Some(store),
        });
        bus.hydrate_from_snapshot(&snapshot);
        Ok(bus)
    }

    /// Creates a revocation bus wired to `store` without running an initial load.
    ///
    /// Useful for fault-injection testing where the first durable check must
    /// observe a broken or unreadable SQLite database and fail closed.
    pub fn with_durable_store_unhydrated(store: Arc<SqliteRevocationStore>) -> Arc<Self> {
        let (tx, _) = broadcast::channel(REVOCATION_BROADCAST_CAPACITY);
        Arc::new(Self {
            state: RwLock::new(RevocationState {
                epoch: 1,
                ..RevocationState::default()
            }),
            tx,
            durable_store: Some(store),
        })
    }

    /// Returns the optionally attached durable SQLite revocation store.
    pub fn durable_store(&self) -> Option<&Arc<SqliteRevocationStore>> {
        self.durable_store.as_ref()
    }

    /// Hydrates in-memory revocation maps and monotonic epoch from a persisted
    /// SQLite snapshot and synchronously purges all attached caches.
    pub(crate) fn hydrate_from_snapshot(&self, snapshot: &PersistedRevocationSnapshot) {
        let (events, live_listeners) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.epoch = state.epoch.max(snapshot.epoch.max(1));
            let mut events = Vec::with_capacity(
                snapshot.revoked_bindings.len()
                    + snapshot.revoked_principals.len()
                    + snapshot.policy_version_floors.len(),
            );
            for binding in &snapshot.revoked_bindings {
                let entry_epoch = binding.revocation_epoch.max(1);
                state.epoch = state.epoch.max(entry_epoch);
                state
                    .revoked_bindings
                    .entry(binding.binding_id.clone())
                    .and_modify(|e| *e = (*e).max(entry_epoch))
                    .or_insert(entry_epoch);
                events.push(RevocationEvent::ServiceBindingRevoked {
                    service_binding_id: binding.binding_id.clone(),
                    epoch: entry_epoch,
                    revoked_at: binding.revoked_at,
                });
            }
            for principal in &snapshot.revoked_principals {
                let entry_epoch = principal.revocation_epoch.max(1);
                state.epoch = state.epoch.max(entry_epoch);
                state
                    .revoked_principals
                    .entry(principal.principal_id.clone())
                    .and_modify(|e| *e = (*e).max(entry_epoch))
                    .or_insert(entry_epoch);
                events.push(RevocationEvent::PrincipalRevoked {
                    principal_id: principal.principal_id.clone(),
                    epoch: entry_epoch,
                    revoked_at: principal.revoked_at,
                });
            }
            for floor in &snapshot.policy_version_floors {
                let entry_epoch = floor.revocation_epoch.max(1);
                state.epoch = state.epoch.max(entry_epoch);
                let effective_min = state
                    .min_policy_versions
                    .get(&floor.principal_id)
                    .copied()
                    .unwrap_or(1)
                    .max(floor.min_policy_version.max(1));
                state
                    .min_policy_versions
                    .insert(floor.principal_id.clone(), effective_min);
                events.push(RevocationEvent::PolicyVersionAdvanced {
                    principal_id: floor.principal_id.clone(),
                    min_policy_version: effective_min,
                    epoch: entry_epoch,
                    updated_at: floor.updated_at,
                });
            }
            let listeners = collect_live_listeners(&mut state.listeners);
            (events, listeners)
        };
        for event in events {
            for listener in &live_listeners {
                listener.on_revocation(&event);
            }
        }
    }

    /// Durably revokes a `ServiceBinding` in SQLite (when a durable store is
    /// attached), synchronously purges all attached caches, and broadcasts the
    /// revocation event with the persisted monotonic epoch.
    pub async fn revoke_service_binding_durable(
        &self,
        owner_principal_id: &str,
        service_binding_id: impl Into<String>,
        revoked_at: DateTime<Utc>,
    ) -> Result<RevocationEvent, RevocationStoreError> {
        let binding_id = service_binding_id.into().trim().to_string();
        if let Some(store) = &self.durable_store {
            let persisted = store
                .revoke_service_binding(owner_principal_id, &binding_id, revoked_at)
                .await?;
            let persisted_epoch = persisted.epoch();
            let event = self.apply_revocation_at_min_epoch(persisted_epoch, |state, epoch| {
                state.revoked_bindings.insert(binding_id.clone(), epoch);
                RevocationEvent::ServiceBindingRevoked {
                    service_binding_id: binding_id,
                    epoch,
                    revoked_at,
                }
            });
            return Ok(event);
        }
        Ok(self.revoke_service_binding(binding_id, revoked_at))
    }

    /// Durably revokes a principal in SQLite (when attached) and purges caches.
    pub async fn revoke_principal_durable(
        &self,
        principal_id: &PrincipalId,
        revoked_at: DateTime<Utc>,
    ) -> Result<RevocationEvent, RevocationStoreError> {
        if let Some(store) = &self.durable_store {
            let persisted = store.revoke_principal(principal_id, revoked_at).await?;
            let persisted_epoch = persisted.epoch();
            let principal_str = principal_id.as_str().to_string();
            let event = self.apply_revocation_at_min_epoch(persisted_epoch, |state, epoch| {
                state
                    .revoked_principals
                    .insert(principal_str.clone(), epoch);
                RevocationEvent::PrincipalRevoked {
                    principal_id: principal_str,
                    epoch,
                    revoked_at,
                }
            });
            return Ok(event);
        }
        Ok(self.revoke_principal(principal_id, revoked_at))
    }

    /// Durably advances a principal's minimum active `policy_version` in SQLite
    /// (when attached) and purges superseded cache entries.
    pub async fn advance_policy_version_durable(
        &self,
        principal_id: &PrincipalId,
        min_policy_version: u64,
        updated_at: DateTime<Utc>,
    ) -> Result<RevocationEvent, RevocationStoreError> {
        if let Some(store) = &self.durable_store {
            let persisted = store
                .advance_policy_version(principal_id, min_policy_version, updated_at)
                .await?;
            let persisted_epoch = persisted.epoch();
            let principal_str = principal_id.as_str().to_string();
            let event = self.apply_revocation_at_min_epoch(persisted_epoch, |state, epoch| {
                let effective_min = state
                    .min_policy_versions
                    .get(&principal_str)
                    .copied()
                    .unwrap_or(1)
                    .max(min_policy_version.max(1));
                state
                    .min_policy_versions
                    .insert(principal_str.clone(), effective_min);
                RevocationEvent::PolicyVersionAdvanced {
                    principal_id: principal_str,
                    min_policy_version: effective_min,
                    epoch,
                    updated_at,
                }
            });
            return Ok(event);
        }
        Ok(self.advance_policy_version(principal_id, min_policy_version, updated_at))
    }

    /// Performs a fail-closed revocation check combining in-memory state with an
    /// authoritative live SQLite check when a durable store is attached.
    ///
    /// If SQLite returns ANY error, fails closed with
    /// [`RevocationReason::RevocationStoreUnavailable`]. If SQLite reports a
    /// revocation recorded out-of-band, synchronizes in-memory state and purges
    /// attached caches immediately.
    pub async fn verify_key_durable(
        &self,
        key: &AdapterCacheKey,
        now: DateTime<Utc>,
    ) -> Result<u64, RevocationReason> {
        let local_epoch = self.authorize_key(key)?;
        if let Some(store) = &self.durable_store {
            match store.verify_key_active(key).await {
                Ok(store_epoch) => {
                    let mut state = self
                        .state
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.epoch = state.epoch.max(store_epoch);
                    return Ok(state.epoch);
                }
                Err(reason) => {
                    self.record_observed_revocation(&reason, now);
                    return Err(reason);
                }
            }
        }
        Ok(local_epoch)
    }

    fn record_observed_revocation(&self, reason: &RevocationReason, observed_at: DateTime<Utc>) {
        match reason {
            RevocationReason::ServiceBindingRevoked {
                service_binding_id,
                epoch,
            } => {
                let binding_id = service_binding_id.clone();
                let _ = self.apply_revocation_at_min_epoch(*epoch, |state, eff_epoch| {
                    state.revoked_bindings.insert(binding_id.clone(), eff_epoch);
                    RevocationEvent::ServiceBindingRevoked {
                        service_binding_id: binding_id,
                        epoch: eff_epoch,
                        revoked_at: observed_at,
                    }
                });
            }
            RevocationReason::PrincipalRevoked {
                principal_id,
                epoch,
            } => {
                let p = principal_id.clone();
                let _ = self.apply_revocation_at_min_epoch(*epoch, |state, eff_epoch| {
                    state.revoked_principals.insert(p.clone(), eff_epoch);
                    RevocationEvent::PrincipalRevoked {
                        principal_id: p,
                        epoch: eff_epoch,
                        revoked_at: observed_at,
                    }
                });
            }
            RevocationReason::PolicyVersionSuperseded {
                principal_id,
                min_active_policy_version,
                epoch,
                ..
            } => {
                let p = principal_id.clone();
                let min_pv = *min_active_policy_version;
                let _ = self.apply_revocation_at_min_epoch(*epoch, |state, eff_epoch| {
                    let eff_min = state
                        .min_policy_versions
                        .get(&p)
                        .copied()
                        .unwrap_or(1)
                        .max(min_pv.max(1));
                    state.min_policy_versions.insert(p.clone(), eff_min);
                    RevocationEvent::PolicyVersionAdvanced {
                        principal_id: p,
                        min_policy_version: eff_min,
                        epoch: eff_epoch,
                        updated_at: observed_at,
                    }
                });
            }
            RevocationReason::RevocationStoreUnavailable { .. } => {}
        }
    }

    /// Returns the current monotonic revocation epoch.
    pub fn epoch(&self) -> u64 {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .epoch
    }

    /// Subscribes to async revocation event notifications.
    pub fn subscribe(&self) -> broadcast::Receiver<RevocationEvent> {
        self.tx.subscribe()
    }

    /// Immediately revokes a `ServiceBinding`, purging all attached caches and
    /// blocking future cache reads/writes for that binding.
    pub fn revoke_service_binding(
        &self,
        service_binding_id: impl Into<String>,
        revoked_at: DateTime<Utc>,
    ) -> RevocationEvent {
        let service_binding_id = service_binding_id.into().trim().to_string();
        self.apply_revocation(|state, epoch| {
            state
                .revoked_bindings
                .insert(service_binding_id.clone(), epoch);
            RevocationEvent::ServiceBindingRevoked {
                service_binding_id,
                epoch,
                revoked_at,
            }
        })
    }

    /// Immediately revokes a principal, purging all attached caches and blocking
    /// future cache reads/writes for that principal.
    pub fn revoke_principal(
        &self,
        principal_id: &PrincipalId,
        revoked_at: DateTime<Utc>,
    ) -> RevocationEvent {
        let principal_str = principal_id.as_str().to_string();
        self.apply_revocation(|state, epoch| {
            state
                .revoked_principals
                .insert(principal_str.clone(), epoch);
            RevocationEvent::PrincipalRevoked {
                principal_id: principal_str,
                epoch,
                revoked_at,
            }
        })
    }

    /// Advances the minimum active `policy_version` for a principal, immediately
    /// purging cached entries belonging to older policy versions.
    pub fn advance_policy_version(
        &self,
        principal_id: &PrincipalId,
        min_policy_version: u64,
        updated_at: DateTime<Utc>,
    ) -> RevocationEvent {
        let principal_str = principal_id.as_str().to_string();
        self.apply_revocation(|state, epoch| {
            let effective_min = state
                .min_policy_versions
                .get(&principal_str)
                .copied()
                .unwrap_or(1)
                .max(min_policy_version.max(1));
            state
                .min_policy_versions
                .insert(principal_str.clone(), effective_min);
            RevocationEvent::PolicyVersionAdvanced {
                principal_id: principal_str,
                min_policy_version: effective_min,
                epoch,
                updated_at,
            }
        })
    }

    fn apply_revocation(
        &self,
        mutate: impl FnOnce(&mut RevocationState, u64) -> RevocationEvent,
    ) -> RevocationEvent {
        let (event, live_listeners) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.epoch = state.epoch.saturating_add(1);
            let epoch = state.epoch;
            let event = mutate(&mut state, epoch);
            let listeners = collect_live_listeners(&mut state.listeners);
            (event, listeners)
        };
        for listener in live_listeners {
            listener.on_revocation(&event);
        }
        let _ = self.tx.send(event.clone());
        event
    }

    fn apply_revocation_at_min_epoch(
        &self,
        min_epoch: u64,
        mutate: impl FnOnce(&mut RevocationState, u64) -> RevocationEvent,
    ) -> RevocationEvent {
        let (event, live_listeners) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.epoch = state.epoch.max(min_epoch.max(1));
            let epoch = state.epoch;
            let event = mutate(&mut state, epoch);
            let listeners = collect_live_listeners(&mut state.listeners);
            (event, listeners)
        };
        for listener in live_listeners {
            listener.on_revocation(&event);
        }
        let _ = self.tx.send(event.clone());
        event
    }

    /// Checks whether a cache key is currently revoked or superseded.
    pub fn check_key(&self, key: &AdapterCacheKey) -> Result<(), RevocationReason> {
        let state = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        check_key_locked(&state, key)
    }

    /// Atomically verifies `key` is authorized and returns the observed revocation
    /// epoch under a single read lock.
    pub fn authorize_key(&self, key: &AdapterCacheKey) -> Result<u64, RevocationReason> {
        let state = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        check_key_locked(&state, key)?;
        Ok(state.epoch)
    }

    fn register_listener(&self, listener: Weak<dyn RevocationListener>) {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.listeners.retain(|w| w.strong_count() > 0);
        state.listeners.push(listener);
    }
}

fn check_key_locked(
    state: &RevocationState,
    key: &AdapterCacheKey,
) -> Result<(), RevocationReason> {
    if let Some(&epoch) = state.revoked_principals.get(&key.principal_id) {
        return Err(RevocationReason::PrincipalRevoked {
            principal_id: key.principal_id.clone(),
            epoch,
        });
    }
    if let Some(binding_id) = &key.service_binding_id {
        if let Some(&epoch) = state.revoked_bindings.get(binding_id) {
            return Err(RevocationReason::ServiceBindingRevoked {
                service_binding_id: binding_id.clone(),
                epoch,
            });
        }
    }
    if let Some(&min_active) = state.min_policy_versions.get(&key.principal_id) {
        if key.policy_version < min_active {
            return Err(RevocationReason::PolicyVersionSuperseded {
                principal_id: key.principal_id.clone(),
                policy_version: key.policy_version,
                min_active_policy_version: min_active,
                epoch: state.epoch,
            });
        }
    }
    Ok(())
}

fn collect_live_listeners(
    listeners: &mut Vec<Weak<dyn RevocationListener>>,
) -> Vec<Arc<dyn RevocationListener>> {
    let mut live = Vec::with_capacity(listeners.len());
    listeners.retain(|weak| match weak.upgrade() {
        Some(strong) => {
            live.push(strong);
            true
        }
        None => false,
    });
    live
}

/// Result of looking up an observation in [`AuthPartitionedCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheLookup<T> {
    /// Entry exists and is within its fresh TTL window.
    Fresh(T),
    /// Entry exists, is past its fresh TTL, and is within its explicit stale grace window.
    Stale(T),
    /// No valid entry exists for this 5-tuple key.
    Miss,
    /// Key's binding, principal, or policy version has been revoked/superseded.
    Revoked(RevocationReason),
}

/// Errors returned by [`AdapterCacheKey`] construction or [`AuthPartitionedCache`] operations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CacheError {
    #[error("invalid cache key field {field}: {reason}")]
    InvalidKey {
        field: &'static str,
        reason: &'static str,
    },

    #[error("cache capacity must be >= 1")]
    InvalidCapacity,

    #[error("cache TTL must be positive and within valid timestamp range")]
    InvalidTtl,

    #[error("cache operation blocked due to revocation: {reason:?}")]
    Revoked { reason: RevocationReason },
}

#[derive(Clone)]
struct CacheEntry<T> {
    value: T,
    fresh_until: DateTime<Utc>,
    stale_until: Option<DateTime<Utc>>,
    last_access_seq: u64,
}

struct CacheInner<T> {
    entries: HashMap<AdapterCacheKey, CacheEntry<T>>,
    access_seq: u64,
    max_entries: usize,
}

struct CacheStore<T> {
    inner: RwLock<CacheInner<T>>,
}

impl<T: Send + Sync + 'static> RevocationListener for CacheStore<T> {
    fn on_revocation(&self, event: &RevocationEvent) {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match event {
            RevocationEvent::ServiceBindingRevoked {
                service_binding_id, ..
            } => {
                inner.entries.retain(|k, _| {
                    k.service_binding_id.as_deref() != Some(service_binding_id.as_str())
                });
            }
            RevocationEvent::PrincipalRevoked { principal_id, .. } => {
                inner.entries.retain(|k, _| k.principal_id != *principal_id);
            }
            RevocationEvent::PolicyVersionAdvanced {
                principal_id,
                min_policy_version,
                ..
            } => {
                inner.entries.retain(|k, _| {
                    k.principal_id != *principal_id || k.policy_version >= *min_policy_version
                });
            }
        }
    }
}

/// Bounded, thread-safe, auth-partitioned cache attached to a [`RevocationBus`].
pub struct AuthPartitionedCache<T: Clone + Send + Sync + 'static> {
    bus: Arc<RevocationBus>,
    store: Arc<CacheStore<T>>,
}

impl<T: Clone + Send + Sync + 'static> Clone for AuthPartitionedCache<T> {
    fn clone(&self) -> Self {
        Self {
            bus: Arc::clone(&self.bus),
            store: Arc::clone(&self.store),
        }
    }
}

impl<T: Clone + Send + Sync + 'static> std::fmt::Debug for AuthPartitionedCache<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthPartitionedCache")
            .field("len", &self.len())
            .field("epoch", &self.bus.epoch())
            .finish()
    }
}

impl<T: Clone + Send + Sync + 'static> AuthPartitionedCache<T> {
    /// Creates a new bounded cache attached to `bus` for immediate synchronous
    /// revocation invalidation.
    pub fn new(bus: Arc<RevocationBus>, max_entries: usize) -> Result<Self, CacheError> {
        if max_entries == 0 {
            return Err(CacheError::InvalidCapacity);
        }
        let store = Arc::new(CacheStore {
            inner: RwLock::new(CacheInner {
                entries: HashMap::new(),
                access_seq: 0,
                max_entries,
            }),
        });
        let listener: Weak<dyn RevocationListener> =
            Arc::downgrade(&(Arc::clone(&store) as Arc<dyn RevocationListener>));
        bus.register_listener(listener);
        Ok(Self { bus, store })
    }

    /// Returns a handle to the shared [`RevocationBus`].
    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        &self.bus
    }

    /// Atomically verifies `key` is authorized and returns the current revocation epoch.
    pub fn authorize_fetch(&self, key: &AdapterCacheKey) -> Result<u64, RevocationReason> {
        self.bus.authorize_key(key)
    }

    /// Looks up an observation strictly under the 5-tuple `key`.
    pub fn get(&self, key: &AdapterCacheKey, now: DateTime<Utc>) -> CacheLookup<T> {
        if let Err(reason) = self.bus.check_key(key) {
            let mut inner = self
                .store
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.entries.remove(key);
            return CacheLookup::Revoked(reason);
        }

        let mut inner = self
            .store
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let next_seq = inner.access_seq.saturating_add(1);
        let outcome = match inner.entries.get_mut(key) {
            None => return CacheLookup::Miss,
            Some(entry) => {
                if now <= entry.fresh_until {
                    entry.last_access_seq = next_seq;
                    Some(CacheLookup::Fresh(entry.value.clone()))
                } else if entry.stale_until.is_some_and(|until| now <= until) {
                    entry.last_access_seq = next_seq;
                    Some(CacheLookup::Stale(entry.value.clone()))
                } else {
                    None
                }
            }
        };

        match outcome {
            Some(found) => {
                inner.access_seq = next_seq;
                found
            }
            None => {
                inner.entries.remove(key);
                CacheLookup::Miss
            }
        }
    }

    /// Stores an observation under `key` if and only if the key is not revoked.
    pub fn put(
        &self,
        key: AdapterCacheKey,
        value: T,
        now: DateTime<Utc>,
        fresh_ttl: Duration,
        stale_ttl: Option<Duration>,
    ) -> Result<(), CacheError> {
        if fresh_ttl.is_zero() {
            return Err(CacheError::InvalidTtl);
        }
        let fresh_delta =
            chrono::Duration::from_std(fresh_ttl).map_err(|_| CacheError::InvalidTtl)?;
        let fresh_until = now
            .checked_add_signed(fresh_delta)
            .ok_or(CacheError::InvalidTtl)?;
        let stale_until = match stale_ttl {
            Some(st) if !st.is_zero() => {
                let stale_delta =
                    chrono::Duration::from_std(st).map_err(|_| CacheError::InvalidTtl)?;
                Some(
                    fresh_until
                        .checked_add_signed(stale_delta)
                        .ok_or(CacheError::InvalidTtl)?,
                )
            }
            Some(_) => return Err(CacheError::InvalidTtl),
            None => None,
        };

        let mut inner = self
            .store
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Check revocation while holding the cache write lock to close any race
        // between an in-flight put and a synchronous revocation purge.
        self.bus
            .check_key(&key)
            .map_err(|reason| CacheError::Revoked { reason })?;

        if !inner.entries.contains_key(&key) && inner.entries.len() >= inner.max_entries {
            evict_for_capacity(&mut inner, now);
        }

        inner.access_seq = inner.access_seq.saturating_add(1);
        let seq = inner.access_seq;
        inner.entries.insert(
            key,
            CacheEntry {
                value,
                fresh_until,
                stale_until,
                last_access_seq: seq,
            },
        );
        Ok(())
    }

    /// Number of currently stored entries.
    pub fn len(&self) -> usize {
        self.store
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .len()
    }

    /// True when the cache holds zero entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Removes all entries from this cache.
    pub fn clear(&self) {
        self.store
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .clear();
    }
}

fn evict_for_capacity<T>(inner: &mut CacheInner<T>, now: DateTime<Utc>) {
    inner.entries.retain(|_, entry| {
        let effective_expiry = entry.stale_until.unwrap_or(entry.fresh_until);
        now <= effective_expiry
    });
    while inner.entries.len() >= inner.max_entries {
        let victim = inner
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_access_seq)
            .map(|(k, _)| k.clone());
        match victim {
            Some(k) => {
                inner.entries.remove(&k);
            }
            None => break,
        }
    }
}

/// Validates a `LiveProviderId` matching OpenAPI `^[a-z][a-z0-9_.-]{0,63}$`.
pub(crate) fn validate_provider_id(raw: String) -> Result<String, CacheError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(CacheError::InvalidKey {
            field: "provider_id",
            reason: "provider_id must be 1..=64 characters",
        });
    }
    let mut chars = trimmed.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    let rest_ok =
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'));
    if !first_ok || !rest_ok {
        return Err(CacheError::InvalidKey {
            field: "provider_id",
            reason: "provider_id must match ^[a-z][a-z0-9_.-]{0,63}$",
        });
    }
    Ok(trimmed.to_string())
}

fn validate_identifier(raw: String, field: &'static str) -> Result<String, CacheError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(CacheError::InvalidKey {
            field,
            reason: "identifier must be 1..=128 characters",
        });
    }
    let Some((prefix, rest)) = trimmed.split_once('_') else {
        return Err(CacheError::InvalidKey {
            field,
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
        return Err(CacheError::InvalidKey {
            field,
            reason: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        });
    }
    Ok(trimmed.to_string())
}

fn sanitize_canonical_query_key(raw: &str) -> Result<String, CacheError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err(CacheError::InvalidKey {
            field: "canonical_query",
            reason: "canonical_query must be 1..=512 characters",
        });
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(CacheError::InvalidKey {
            field: "canonical_query",
            reason: "canonical_query must not contain control characters",
        });
    }
    for segment in trimmed.split('&') {
        if let Some((k, v)) = segment.split_once('=') {
            if is_sensitive_param_name(k) || looks_like_secret_value(v) {
                return Err(CacheError::InvalidKey {
                    field: "canonical_query",
                    reason: "canonical_query must not contain credential-shaped parameters",
                });
            }
        } else if is_sensitive_param_name(segment) || looks_like_secret_value(segment) {
            return Err(CacheError::InvalidKey {
                field: "canonical_query",
                reason: "canonical_query must not contain credential-shaped segments",
            });
        }
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_key_enforces_binding_revocation_and_policy_version_floor() {
        let bus = RevocationBus::new();
        let principal = PrincipalId::parse("usr_cache_unit_check").expect("valid principal");
        let now = DateTime::parse_from_rfc3339("2026-05-01T12:00:00Z")
            .expect("valid timestamp")
            .with_timezone(&Utc);

        let bound_v1 = AdapterCacheKey::for_binding(
            &principal,
            "sb_unit_binding_a",
            1,
            "market_quotes",
            "symbol=AAPL",
        )
        .expect("valid cache key");
        let other_binding_v2 = AdapterCacheKey::for_binding(
            &principal,
            "sb_unit_binding_b",
            2,
            "market_quotes",
            "symbol=AAPL",
        )
        .expect("valid cache key");
        let unbound_v1 = AdapterCacheKey::new(&principal, None, 1, "sec_edgar", "cik=0000320193")
            .expect("valid cache key");

        assert_eq!(bus.check_key(&bound_v1), Ok(()));
        assert_eq!(bus.check_key(&other_binding_v2), Ok(()));
        assert_eq!(bus.check_key(&unbound_v1), Ok(()));

        let rev_event = bus.revoke_service_binding("sb_unit_binding_a", now);
        assert_eq!(
            bus.check_key(&bound_v1),
            Err(RevocationReason::ServiceBindingRevoked {
                service_binding_id: "sb_unit_binding_a".to_string(),
                epoch: rev_event.epoch(),
            })
        );
        assert_eq!(bus.check_key(&other_binding_v2), Ok(()));
        assert_eq!(bus.check_key(&unbound_v1), Ok(()));

        let pol_event = bus.advance_policy_version(&principal, 2, now);
        assert_eq!(
            bus.check_key(&unbound_v1),
            Err(RevocationReason::PolicyVersionSuperseded {
                principal_id: principal.as_str().to_string(),
                policy_version: 1,
                min_active_policy_version: 2,
                epoch: pol_event.epoch(),
            })
        );
        assert_eq!(bus.check_key(&other_binding_v2), Ok(()));
    }
}
