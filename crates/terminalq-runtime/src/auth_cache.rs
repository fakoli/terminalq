//! Authorization-partitioned, revocation-aware cache (`AuthPartitionedCache`)
//! enforcing PRD R007.
//!
//! Every cache key binds `(account_ref, effective_auth_context_digest,
//! policy_version)` (plus a validated `resource_key` query selector), making
//! cross-principal, cross-scope, cross-room, cross-binding or stale-epoch cache
//! hits impossible by construction.
//!
//! Attaching an [`AuthPartitionedCache`] to a [`RevocationBus`] registers a
//! synchronous invalidation listener so binding revocation, account
//! disconnection, room member removal, grant expiry/revocation, principal
//! revocation and policy-version advances purge affected entries immediately
//! (`<= 1s`) and block stale in-flight writes from repopulating revoked keys.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::{ServiceScope, contains_sensitive_marker};
use terminalq_domain::room::RoomId;

use crate::revocation_bus::{
    AccountRef, DisclosureAudienceScope, RevocationBus, RevocationEvent, RevocationListener,
    RevocationReason, validate_prefixed_identifier, validate_sha256_hex,
};

/// Default maximum number of cached entries retained per [`AuthPartitionedCache`].
pub const DEFAULT_MAX_CACHE_ENTRIES: usize = 1024;

/// Maximum byte length of a validated `resource_key`.
pub const MAX_RESOURCE_KEY_LEN: usize = 512;

/// Domain-separation prefix for [`EffectiveAuthContextDigest`].
const AUTH_CONTEXT_DIGEST_DOMAIN: &[u8] = b"terminalq.auth_context.v1\0";

/// Lowercase 64-character SHA-256 hex digest of a canonical
/// [`EffectiveAuthContext`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct EffectiveAuthContextDigest(String);

impl EffectiveAuthContextDigest {
    /// Parses and validates a 64-character lowercase hexadecimal SHA-256 digest.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, CacheError> {
        let value = raw.as_ref();
        validate_sha256_hex(value).map_err(|_| CacheError::InvalidKey {
            field: "effective_auth_context_digest",
            reason: "effective_auth_context_digest must be a 64-character lowercase hex SHA-256 digest",
        })?;
        Ok(Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EffectiveAuthContextDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for EffectiveAuthContextDigest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Complete, validated authorization context hashed into
/// [`EffectiveAuthContextDigest`].
///
/// Any difference in initiating principal, acting bot, room, service binding,
/// grant, effective scopes or audience produces a distinct SHA-256 digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveAuthContext {
    principal_id: PrincipalId,
    acting_bot_id: Option<BotId>,
    room_id: Option<RoomId>,
    binding_id: Option<String>,
    grant_id: Option<String>,
    effective_scopes: BTreeSet<ServiceScope>,
    audience_scope: Option<DisclosureAudienceScope>,
    digest: EffectiveAuthContextDigest,
}

/// Input specification for constructing an [`EffectiveAuthContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveAuthContextSpec {
    pub principal_id: PrincipalId,
    pub acting_bot_id: Option<BotId>,
    pub room_id: Option<RoomId>,
    pub binding_id: Option<String>,
    pub grant_id: Option<String>,
    pub effective_scopes: BTreeSet<ServiceScope>,
    pub audience_scope: Option<DisclosureAudienceScope>,
}

impl EffectiveAuthContext {
    /// Validates and canonicalizes an authorization context, computing its
    /// collision-resistant domain-separated SHA-256 digest.
    pub fn new(spec: EffectiveAuthContextSpec) -> Result<Self, CacheError> {
        let binding_id =
            match spec.binding_id {
                Some(raw) => Some(validate_prefixed_identifier(&raw, "binding_id").map_err(
                    |_| CacheError::InvalidKey {
                        field: "binding_id",
                        reason: "binding_id must be a valid non-sensitive prefixed identifier",
                    },
                )?),
                None => None,
            };
        let grant_id = match spec.grant_id {
            Some(raw) => Some(validate_prefixed_identifier(&raw, "grant_id").map_err(|_| {
                CacheError::InvalidKey {
                    field: "grant_id",
                    reason: "grant_id must be a valid non-sensitive prefixed identifier",
                }
            })?),
            None => None,
        };
        if spec.effective_scopes.is_empty() {
            return Err(CacheError::InvalidKey {
                field: "effective_scopes",
                reason: "effective_scopes must contain at least one supported read-only scope",
            });
        }
        if spec
            .effective_scopes
            .iter()
            .any(|s| !s.is_supported_read_only() || s.is_forbidden_write_scope())
        {
            return Err(CacheError::InvalidKey {
                field: "effective_scopes",
                reason: "effective_scopes must only contain supported v1 read-only scopes",
            });
        }

        let digest = compute_context_digest(
            &spec.principal_id,
            spec.acting_bot_id.as_ref(),
            spec.room_id.as_ref(),
            binding_id.as_deref(),
            grant_id.as_deref(),
            &spec.effective_scopes,
            spec.audience_scope,
        );

        Ok(Self {
            principal_id: spec.principal_id,
            acting_bot_id: spec.acting_bot_id,
            room_id: spec.room_id,
            binding_id,
            grant_id,
            effective_scopes: spec.effective_scopes,
            audience_scope: spec.audience_scope,
            digest,
        })
    }

    pub fn principal_id(&self) -> &PrincipalId {
        &self.principal_id
    }

    pub fn acting_bot_id(&self) -> Option<&BotId> {
        self.acting_bot_id.as_ref()
    }

    pub fn room_id(&self) -> Option<&RoomId> {
        self.room_id.as_ref()
    }

    pub fn binding_id(&self) -> Option<&str> {
        self.binding_id.as_deref()
    }

    pub fn grant_id(&self) -> Option<&str> {
        self.grant_id.as_deref()
    }

    pub fn effective_scopes(&self) -> &BTreeSet<ServiceScope> {
        &self.effective_scopes
    }

    pub const fn audience_scope(&self) -> Option<DisclosureAudienceScope> {
        self.audience_scope
    }

    pub fn digest(&self) -> &EffectiveAuthContextDigest {
        &self.digest
    }
}

/// Canonical cache key strictly binding
/// `(account_ref, effective_auth_context_digest, policy_version)` together with
/// a validated `resource_key` query selector.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct AuthCacheKey {
    account_ref: AccountRef,
    effective_auth_context_digest: EffectiveAuthContextDigest,
    policy_version: u64,
    resource_key: String,
}

impl<'de> Deserialize<'de> for AuthCacheKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawAuthCacheKey {
            account_ref: AccountRef,
            effective_auth_context_digest: EffectiveAuthContextDigest,
            policy_version: u64,
            resource_key: String,
        }

        let raw = RawAuthCacheKey::deserialize(deserializer)?;
        if raw.policy_version == 0 {
            return Err(serde::de::Error::custom("policy_version must be >= 1"));
        }
        let resource_key =
            validate_resource_key(&raw.resource_key).map_err(serde::de::Error::custom)?;
        Ok(Self {
            account_ref: raw.account_ref,
            effective_auth_context_digest: raw.effective_auth_context_digest,
            policy_version: raw.policy_version,
            resource_key,
        })
    }
}

impl AuthCacheKey {
    /// Builds a validated [`AuthCacheKey`] from an `account_ref`,
    /// [`EffectiveAuthContext`], positive `policy_version`, and safe
    /// `resource_key`.
    pub fn from_context(
        account_ref: AccountRef,
        context: &EffectiveAuthContext,
        policy_version: u64,
        resource_key: impl AsRef<str>,
    ) -> Result<Self, CacheError> {
        if policy_version == 0 {
            return Err(CacheError::InvalidKey {
                field: "policy_version",
                reason: "policy_version must be >= 1",
            });
        }
        let resource_key = validate_resource_key(resource_key.as_ref())?;
        Ok(Self {
            account_ref,
            effective_auth_context_digest: context.digest().clone(),
            policy_version,
            resource_key,
        })
    }

    pub fn account_ref(&self) -> &AccountRef {
        &self.account_ref
    }

    pub fn effective_auth_context_digest(&self) -> &EffectiveAuthContextDigest {
        &self.effective_auth_context_digest
    }

    pub const fn policy_version(&self) -> u64 {
        self.policy_version
    }

    pub fn resource_key(&self) -> &str {
        &self.resource_key
    }

    /// Returns the mandatory 3-tuple partition `(account_ref,
    /// effective_auth_context_digest, policy_version)`.
    pub fn auth_partition_tuple(&self) -> (&AccountRef, &EffectiveAuthContextDigest, u64) {
        (
            &self.account_ref,
            &self.effective_auth_context_digest,
            self.policy_version,
        )
    }
}

/// Validated lookup/store descriptor pairing an [`AuthCacheKey`] with the exact
/// [`EffectiveAuthContext`] that produced its digest so key/metadata mismatches
/// are impossible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheAccessDescriptor {
    key: AuthCacheKey,
    context: EffectiveAuthContext,
}

impl CacheAccessDescriptor {
    /// Constructs a validated access descriptor whose [`AuthCacheKey`] binds
    /// `(account_ref, effective_auth_context_digest, policy_version, resource_key)`.
    pub fn new(
        account_ref: AccountRef,
        context: EffectiveAuthContext,
        policy_version: u64,
        resource_key: impl AsRef<str>,
    ) -> Result<Self, CacheError> {
        let key = AuthCacheKey::from_context(account_ref, &context, policy_version, resource_key)?;
        Ok(Self { key, context })
    }

    pub fn key(&self) -> &AuthCacheKey {
        &self.key
    }

    pub fn context(&self) -> &EffectiveAuthContext {
        &self.context
    }

    pub fn account_ref(&self) -> &AccountRef {
        self.key.account_ref()
    }

    pub fn effective_auth_context_digest(&self) -> &EffectiveAuthContextDigest {
        self.key.effective_auth_context_digest()
    }

    pub const fn policy_version(&self) -> u64 {
        self.key.policy_version()
    }

    pub fn resource_key(&self) -> &str {
        self.key.resource_key()
    }
}

/// Result of looking up an entry in [`AuthPartitionedCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheLookup<T> {
    /// Authorized entry exists and is within its fresh TTL and grant lifetime.
    Hit(T),
    /// No valid entry exists for this `(account_ref, effective_auth_context_digest, policy_version, resource_key)`.
    Miss,
    /// Access was blocked because the principal, binding, account, room membership,
    /// grant or policy version was revoked, disconnected, removed or expired.
    Revoked(RevocationReason),
}

/// Errors returned by [`AuthPartitionedCache`] and key constructors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheError {
    InvalidKey {
        field: &'static str,
        reason: &'static str,
    },
    InvalidCapacity,
    InvalidTtl,
    Revoked {
        reason: RevocationReason,
    },
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey { field, reason } => {
                write!(f, "invalid cache key field {field}: {reason}")
            }
            Self::InvalidCapacity => f.write_str("cache capacity must be >= 1"),
            Self::InvalidTtl => {
                f.write_str("cache TTL must be positive and within valid timestamp range")
            }
            Self::Revoked { reason } => {
                write!(f, "cache operation blocked due to revocation: {reason:?}")
            }
        }
    }
}

impl std::error::Error for CacheError {}

/// Non-secret partition ownership metadata stored alongside each entry solely
/// for surgical synchronous invalidation on [`RevocationBus`] events.
#[derive(Debug, Clone)]
struct PartitionMeta {
    principal_id: String,
    room_id: Option<String>,
    binding_id: Option<String>,
    grant_id: Option<String>,
    audience_includes_room: bool,
}

#[derive(Clone)]
struct CacheEntry<T> {
    value: T,
    meta: PartitionMeta,
    expires_at: DateTime<Utc>,
    last_access_seq: u64,
}

struct CacheInner<T> {
    entries: HashMap<AuthCacheKey, CacheEntry<T>>,
    access_seq: u64,
    max_entries: usize,
}

struct CacheStore<T> {
    inner: RwLock<CacheInner<T>>,
}

impl<T: Send + Sync + 'static> RevocationListener for CacheStore<T> {
    fn on_revocation(
        &self,
        event: &RevocationEvent,
        invalidated_grants: &BTreeSet<String>,
    ) -> usize {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = inner.entries.len();

        inner.entries.retain(|key, entry| {
            if let Some(ref g_id) = entry.meta.grant_id {
                if invalidated_grants.contains(g_id) {
                    return false;
                }
            }
            match event {
                RevocationEvent::ServiceBindingRevoked { binding_id, .. } => {
                    entry.meta.binding_id.as_deref() != Some(binding_id.as_str())
                }
                RevocationEvent::AccountDisconnected {
                    owner_principal_id,
                    account_ref,
                    affected_binding_ids,
                    ..
                } => {
                    let same_account = entry.meta.principal_id == *owner_principal_id
                        && key.account_ref == *account_ref;
                    let affected_binding = entry
                        .meta
                        .binding_id
                        .as_deref()
                        .is_some_and(|bid| affected_binding_ids.iter().any(|a| a == bid));
                    !(same_account || affected_binding)
                }
                RevocationEvent::RoomMemberRemoved {
                    room_id,
                    principal_id,
                    ..
                } => {
                    let same_room = entry.meta.room_id.as_deref() == Some(room_id.as_str());
                    if !same_room {
                        return true;
                    }
                    let is_removed_member = entry.meta.principal_id == *principal_id;
                    !(is_removed_member || entry.meta.audience_includes_room)
                }
                RevocationEvent::GrantExpired { .. } | RevocationEvent::GrantRevoked { .. } => {
                    // Matching grant entries were already evicted via `invalidated_grants` above.
                    true
                }
                RevocationEvent::PrincipalRevoked { principal_id, .. } => {
                    entry.meta.principal_id != *principal_id
                }
                RevocationEvent::PolicyVersionAdvanced {
                    principal_id,
                    min_policy_version,
                    ..
                } => {
                    entry.meta.principal_id != *principal_id
                        || key.policy_version >= *min_policy_version
                }
            }
        });

        before.saturating_sub(inner.entries.len())
    }
}

/// Bounded, thread-safe, authorization-partitioned cache attached to a
/// [`RevocationBus`].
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

impl<T: Clone + Send + Sync + 'static> fmt::Debug for AuthPartitionedCache<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

    /// Atomically verifies `descriptor` is authorized at `now` and returns the
    /// observed monotonic revocation epoch to pass into [`Self::put_from_fetch`].
    pub fn authorize_fetch(
        &self,
        descriptor: &CacheAccessDescriptor,
        now: DateTime<Utc>,
    ) -> Result<u64, RevocationReason> {
        let ctx = descriptor.context();
        let (epoch, _) = self.bus.check_cache_access(
            ctx.principal_id(),
            ctx.acting_bot_id(),
            ctx.room_id(),
            ctx.binding_id(),
            descriptor.account_ref(),
            ctx.grant_id(),
            ctx.effective_scopes(),
            ctx.audience_scope(),
            descriptor.policy_version(),
            None,
            now,
        )?;
        Ok(epoch)
    }

    /// Looks up a cached value strictly under
    /// `(account_ref, effective_auth_context_digest, policy_version, resource_key)`.
    pub fn get(&self, descriptor: &CacheAccessDescriptor, now: DateTime<Utc>) -> CacheLookup<T> {
        let mut inner = self
            .store
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let ctx = descriptor.context();
        if let Err(reason) = self.bus.check_cache_access(
            ctx.principal_id(),
            ctx.acting_bot_id(),
            ctx.room_id(),
            ctx.binding_id(),
            descriptor.account_ref(),
            ctx.grant_id(),
            ctx.effective_scopes(),
            ctx.audience_scope(),
            descriptor.policy_version(),
            None,
            now,
        ) {
            inner.entries.remove(descriptor.key());
            return CacheLookup::Revoked(reason);
        }

        let next_seq = inner.access_seq.saturating_add(1);
        let outcome = match inner.entries.get_mut(descriptor.key()) {
            None => return CacheLookup::Miss,
            Some(entry) => {
                if now < entry.expires_at {
                    entry.last_access_seq = next_seq;
                    Some(entry.value.clone())
                } else {
                    None
                }
            }
        };

        match outcome {
            Some(value) => {
                inner.access_seq = next_seq;
                CacheLookup::Hit(value)
            }
            None => {
                inner.entries.remove(descriptor.key());
                CacheLookup::Miss
            }
        }
    }

    /// Stores a value strictly under `(account_ref, effective_auth_context_digest,
    /// policy_version, resource_key)` after verifying authorization under the
    /// cache write lock so concurrent revocations can never be raced.
    pub fn put(
        &self,
        descriptor: &CacheAccessDescriptor,
        value: T,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> Result<AuthCacheKey, CacheError> {
        self.put_internal(descriptor, None, value, now, ttl)
    }

    /// Stores an upstream/in-flight fetch result only if `descriptor` is still
    /// authorized at `now` AND `fetch_epoch` is valid against [`RevocationBus`].
    pub fn put_from_fetch(
        &self,
        descriptor: &CacheAccessDescriptor,
        fetch_epoch: u64,
        value: T,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> Result<AuthCacheKey, CacheError> {
        self.put_internal(descriptor, Some(fetch_epoch), value, now, ttl)
    }

    fn put_internal(
        &self,
        descriptor: &CacheAccessDescriptor,
        fetch_epoch: Option<u64>,
        value: T,
        now: DateTime<Utc>,
        ttl: Duration,
    ) -> Result<AuthCacheKey, CacheError> {
        if ttl.is_zero() {
            return Err(CacheError::InvalidTtl);
        }
        let delta = chrono::Duration::from_std(ttl).map_err(|_| CacheError::InvalidTtl)?;
        let ttl_expires_at = now
            .checked_add_signed(delta)
            .ok_or(CacheError::InvalidTtl)?;

        // Acquire cache write lock before checking RevocationBus read lock.
        // Because RevocationBus releases its write lock before invoking cache
        // listeners, this lock order is deadlock-free and closes any TOCTOU
        // window between an in-flight put and a synchronous revocation purge.
        let mut inner = self
            .store
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let ctx = descriptor.context();
        let (_, grant_expires_at) = self
            .bus
            .check_cache_access(
                ctx.principal_id(),
                ctx.acting_bot_id(),
                ctx.room_id(),
                ctx.binding_id(),
                descriptor.account_ref(),
                ctx.grant_id(),
                ctx.effective_scopes(),
                ctx.audience_scope(),
                descriptor.policy_version(),
                fetch_epoch,
                now,
            )
            .map_err(|reason| CacheError::Revoked { reason })?;

        // Never allow a cached entry's TTL to outlive its underlying grant expiry.
        let effective_expires_at = match grant_expires_at {
            Some(grant_exp) => ttl_expires_at.min(grant_exp),
            None => ttl_expires_at,
        };

        let key = descriptor.key().clone();
        if !inner.entries.contains_key(&key) && inner.entries.len() >= inner.max_entries {
            evict_for_capacity(&mut inner, now);
        }

        inner.access_seq = inner.access_seq.saturating_add(1);
        let seq = inner.access_seq;
        inner.entries.insert(
            key.clone(),
            CacheEntry {
                value,
                meta: PartitionMeta {
                    principal_id: ctx.principal_id().as_str().to_string(),
                    room_id: ctx.room_id().map(|id| id.as_str().to_string()),
                    binding_id: ctx.binding_id().map(str::to_string),
                    grant_id: ctx.grant_id().map(str::to_string),
                    audience_includes_room: ctx
                        .audience_scope()
                        .is_some_and(DisclosureAudienceScope::includes_room_audience),
                },
                expires_at: effective_expires_at,
                last_access_seq: seq,
            },
        );
        Ok(key)
    }

    /// Returns true when the exact [`AuthCacheKey`] is currently stored.
    pub fn contains_key(&self, key: &AuthCacheKey) -> bool {
        self.store
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .contains_key(key)
    }

    /// Number of currently stored entries.
    pub fn len(&self) -> usize {
        self.store
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .clear();
    }
}

fn evict_for_capacity<T>(inner: &mut CacheInner<T>, now: DateTime<Utc>) {
    inner.entries.retain(|_, entry| now < entry.expires_at);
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

fn compute_context_digest(
    principal_id: &PrincipalId,
    acting_bot_id: Option<&BotId>,
    room_id: Option<&RoomId>,
    binding_id: Option<&str>,
    grant_id: Option<&str>,
    effective_scopes: &BTreeSet<ServiceScope>,
    audience_scope: Option<DisclosureAudienceScope>,
) -> EffectiveAuthContextDigest {
    let mut hasher = Sha256::new();
    hasher.update(AUTH_CONTEXT_DIGEST_DOMAIN);
    hash_required_str(&mut hasher, b"principal", principal_id.as_str());
    hash_optional_str(&mut hasher, b"bot", acting_bot_id.map(BotId::as_str));
    hash_optional_str(&mut hasher, b"room", room_id.map(RoomId::as_str));
    hash_optional_str(&mut hasher, b"binding", binding_id);
    hash_optional_str(&mut hasher, b"grant", grant_id);
    hash_optional_str(
        &mut hasher,
        b"audience",
        audience_scope.map(DisclosureAudienceScope::as_str),
    );
    hasher.update(b"scopes:");
    hasher.update((effective_scopes.len() as u64).to_be_bytes());
    for scope in effective_scopes {
        let bytes = scope.as_str().as_bytes();
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    }
    let digest = hasher.finalize();
    EffectiveAuthContextDigest(encode_lower_hex(&digest))
}

fn hash_required_str(hasher: &mut Sha256, tag: &[u8], value: &str) {
    hasher.update(tag);
    hasher.update([1u8]);
    let bytes = value.as_bytes();
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hash_optional_str(hasher: &mut Sha256, tag: &[u8], value: Option<&str>) {
    hasher.update(tag);
    match value {
        Some(v) => {
            hasher.update([1u8]);
            let bytes = v.as_bytes();
            hasher.update((bytes.len() as u64).to_be_bytes());
            hasher.update(bytes);
        }
        None => {
            hasher.update([0u8]);
        }
    }
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn validate_resource_key(raw: &str) -> Result<String, CacheError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_RESOURCE_KEY_LEN {
        return Err(CacheError::InvalidKey {
            field: "resource_key",
            reason: "resource_key must be 1..=512 UTF-8 bytes",
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CacheError::InvalidKey {
            field: "resource_key",
            reason: "resource_key must not contain control characters",
        });
    }
    if contains_sensitive_marker(trimmed) {
        return Err(CacheError::InvalidKey {
            field: "resource_key",
            reason: "resource_key must not contain credential-shaped markers",
        });
    }
    Ok(trimmed.to_string())
}
