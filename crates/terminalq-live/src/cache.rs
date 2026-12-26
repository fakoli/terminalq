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
    EpochAdvancedDuringFlight {
        captured_epoch: u64,
        current_epoch: u64,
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
}

impl std::fmt::Debug for RevocationBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevocationBus")
            .field("epoch", &self.epoch())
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
        })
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
        let (event, live_listeners) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.epoch = state.epoch.saturating_add(1);
            let epoch = state.epoch;
            state
                .revoked_bindings
                .insert(service_binding_id.clone(), epoch);
            let event = RevocationEvent::ServiceBindingRevoked {
                service_binding_id,
                epoch,
                revoked_at,
            };
            let listeners = collect_live_listeners(&mut state.listeners);
            (event, listeners)
        };
        for listener in live_listeners {
            listener.on_revocation(&event);
        }
        let _ = self.tx.send(event.clone());
        event
    }

    /// Immediately revokes a principal, purging all attached caches and blocking
    /// future cache reads/writes for that principal.
    pub fn revoke_principal(
        &self,
        principal_id: &PrincipalId,
        revoked_at: DateTime<Utc>,
    ) -> RevocationEvent {
        let principal_str = principal_id.as_str().to_string();
        let (event, live_listeners) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.epoch = state.epoch.saturating_add(1);
            let epoch = state.epoch;
            state
                .revoked_principals
                .insert(principal_str.clone(), epoch);
            let event = RevocationEvent::PrincipalRevoked {
                principal_id: principal_str,
                epoch,
                revoked_at,
            };
            let listeners = collect_live_listeners(&mut state.listeners);
            (event, listeners)
        };
        for listener in live_listeners {
            listener.on_revocation(&event);
        }
        let _ = self.tx.send(event.clone());
        event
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
        let (event, live_listeners) = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.epoch = state.epoch.saturating_add(1);
            let epoch = state.epoch;
            let effective_min = state
                .min_policy_versions
                .get(&principal_str)
                .copied()
                .unwrap_or(1)
                .max(min_policy_version.max(1));
            state
                .min_policy_versions
                .insert(principal_str.clone(), effective_min);
            let event = RevocationEvent::PolicyVersionAdvanced {
                principal_id: principal_str,
                min_policy_version: effective_min,
                epoch,
                updated_at,
            };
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
        if let Some(&epoch) = state.revoked_principals.get(&key.principal_id) {
            return Err(RevocationReason::PrincipalRevoked {
                principal_id: key.principal_id.clone(),
                epoch,
            });
        }
        if let Some(binding_id) = &key.service_binding_id
            && let Some(&epoch) = state.revoked_bindings.get(binding_id)
        {
            return Err(RevocationReason::ServiceBindingRevoked {
                service_binding_id: binding_id.clone(),
                epoch,
            });
        }
        if let Some(&min_active) = state.min_policy_versions.get(&key.principal_id)
            && key.policy_version < min_active
        {
            return Err(RevocationReason::PolicyVersionSuperseded {
                principal_id: key.principal_id.clone(),
                policy_version: key.policy_version,
                min_active_policy_version: min_active,
                epoch: state.epoch,
            });
        }
        Ok(())
    }

    /// Checks that `key` is still authorized and that no revocation invalidated
    /// it since `captured_epoch`.
    pub fn check_in_flight(
        &self,
        key: &AdapterCacheKey,
        captured_epoch: u64,
    ) -> Result<(), RevocationReason> {
        self.check_key(key)?;
        let current_epoch = self.epoch();
        if captured_epoch > current_epoch {
            return Err(RevocationReason::EpochAdvancedDuringFlight {
                captured_epoch,
                current_epoch,
            });
        }
        Ok(())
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

    #[error("cache TTL must be positive")]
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

    /// Captures the current revocation epoch after verifying `key` is authorized.
    pub fn authorize_fetch(&self, key: &AdapterCacheKey) -> Result<u64, RevocationReason> {
        let epoch = self.bus.epoch();
        self.bus.check_key(key)?;
        Ok(epoch)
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
    ///
    /// When `captured_epoch` is provided (from [`Self::authorize_fetch`]),
    /// concurrent revocation during an in-flight upstream call blocks insertion.
    pub fn put(
        &self,
        key: AdapterCacheKey,
        value: T,
        now: DateTime<Utc>,
        fresh_ttl: Duration,
        stale_ttl: Option<Duration>,
        captured_epoch: Option<u64>,
    ) -> Result<(), CacheError> {
        if fresh_ttl.is_zero() {
            return Err(CacheError::InvalidTtl);
        }
        let fresh_delta =
            chrono::Duration::from_std(fresh_ttl).map_err(|_| CacheError::InvalidTtl)?;
        let stale_until = match stale_ttl {
            Some(st) if !st.is_zero() => {
                let stale_delta =
                    chrono::Duration::from_std(st).map_err(|_| CacheError::InvalidTtl)?;
                Some(now + fresh_delta + stale_delta)
            }
            Some(_) => return Err(CacheError::InvalidTtl),
            None => None,
        };
        let fresh_until = now + fresh_delta;

        // First revocation check before acquiring store lock.
        if let Some(ep) = captured_epoch {
            self.bus
                .check_in_flight(&key, ep)
                .map_err(|reason| CacheError::Revoked { reason })?;
        } else {
            self.bus
                .check_key(&key)
                .map_err(|reason| CacheError::Revoked { reason })?;
        }

        let mut inner = self
            .store
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Re-check revocation while holding the cache write lock to close any
        // race between an in-flight put and a synchronous revocation purge.
        if let Some(ep) = captured_epoch {
            self.bus
                .check_in_flight(&key, ep)
                .map_err(|reason| CacheError::Revoked { reason })?;
        } else {
            self.bus
                .check_key(&key)
                .map_err(|reason| CacheError::Revoked { reason })?;
        }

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
    // First purge completely expired entries.
    inner.entries.retain(|_, entry| {
        let effective_expiry = entry.stale_until.unwrap_or(entry.fresh_until);
        now <= effective_expiry
    });
    // If still at capacity, evict the least-recently-accessed entry.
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
    // Reject credential-shaped segments inside cache keys so secrets can never
    // accidentally enter cache keys or diagnostics.
    for segment in trimmed.split('&') {
        if let Some((k, v)) = segment.split_once('=')
            && (is_sensitive_param_name(k) || looks_like_secret_value(v))
        {
            return Err(CacheError::InvalidKey {
                field: "canonical_query",
                reason: "canonical_query must not contain credential-shaped parameters",
            });
        }
    }
    Ok(trimmed.to_string())
}
