//! Runtime credential broker isolating live OS keychain credentials and
//! synthetic offline credentials behind opaque `vault_ref` (`vlt_*`) handles.
//!
//! Enforces R003, R004, R005 and D011:
//! - Live mode delegates exclusively to [`OsKeyringClient`] (`security -i` on
//!   macOS, `secret-tool` on Linux) with secrets passed strictly on `stdin`.
//! - Synthetic mode delegates exclusively to [`SyntheticVault`] with zero OS
//!   keychain access and zero outbound network calls.
//! - Missing, locked or failing OS stores fail closed with
//!   [`BrokerError::StoreUnavailable`] and mark dependent bindings
//!   [`VaultStatus::Unavailable`] without falling back to plaintext files,
//!   `~/.env` or another principal's account.
//! - [`SecretValue`] redacts `Debug`/`Display`, omits `Serialize`, and zeroes
//!   its backing buffer on `Drop`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::RwLock;

use serde::{Deserialize, Deserializer, Serialize};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::contains_sensitive_marker;

use crate::os_keyring::{KeychainBackendKind, OsKeyringClient, StoreUnavailableReason};
use crate::synthetic_vault::SyntheticVault;

/// Maximum ASCII byte length of a validated [`VaultRef`].
pub const MAX_VAULT_REF_LEN: usize = 128;

/// Maximum ASCII byte length of a tracked `binding_id`.
pub const MAX_BINDING_ID_LEN: usize = 128;

/// Operating mode of [`CredentialBroker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerMode {
    Live,
    Synthetic,
}

impl BrokerMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Synthetic => "synthetic",
        }
    }
}

/// Availability status of a backing credential entry (`contracts/openapi.yaml` `VaultStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultStatus {
    Available,
    Unavailable,
    Revoked,
}

impl VaultStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
            Self::Revoked => "revoked",
        }
    }
}

/// Opaque credential-broker handle matching `^vlt_[a-z0-9][a-z0-9_.-]*$`.
///
/// Never carries a raw credential, token, password or path traversal segment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct VaultRef(String);

impl VaultRef {
    /// Parses and validates an opaque `vault_ref` (`vlt_*`) handle.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, BrokerError> {
        let value = raw.as_ref();
        if value.is_empty() || value.len() > MAX_VAULT_REF_LEN {
            return Err(BrokerError::InvalidVaultRef {
                reason: "vault_ref must be 1..=128 ASCII characters",
            });
        }
        let Some(rest) = value.strip_prefix("vlt_") else {
            return Err(BrokerError::InvalidVaultRef {
                reason: "vault_ref must start with 'vlt_'",
            });
        };
        let bytes = rest.as_bytes();
        let Some((&first, tail)) = bytes.split_first() else {
            return Err(BrokerError::InvalidVaultRef {
                reason: "vault_ref must include an opaque identifier after 'vlt_'",
            });
        };
        if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return Err(BrokerError::InvalidVaultRef {
                reason: "vault_ref must match ^vlt_[a-z0-9][a-z0-9_.-]*$",
            });
        }
        if !tail.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        }) {
            return Err(BrokerError::InvalidVaultRef {
                reason: "vault_ref must match ^vlt_[a-z0-9][a-z0-9_.-]*$",
            });
        }
        if value.contains("..") {
            return Err(BrokerError::InvalidVaultRef {
                reason: "vault_ref must not contain '..'",
            });
        }
        if contains_sensitive_marker(value) {
            return Err(BrokerError::InvalidVaultRef {
                reason: "vault_ref must be an opaque handle without credential-shaped keywords",
            });
        }
        Ok(Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VaultRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for VaultRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Redacted, non-serializable container for in-memory secret material.
///
/// - `Debug` and `Display` always emit `[REDACTED]`.
/// - `Serialize` is deliberately unimplemented so secrets cannot be serialized
///   into SQLite rows, JSON responses, tool receipts, logs, exports or backups.
/// - `Drop` overwrites the backing buffer with zeros in safe Rust.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue {
    bytes: Vec<u8>,
}

impl SecretValue {
    /// Wraps raw secret material after rejecting empty values and NUL/newline
    /// control characters.
    pub fn new(raw: impl Into<String>) -> Result<Self, BrokerError> {
        let value = raw.into();
        if value.trim().is_empty() {
            return Err(BrokerError::EmptySecret);
        }
        if value.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
            return Err(BrokerError::SecretContainsInvalidControlChars);
        }
        Ok(Self {
            bytes: value.into_bytes(),
        })
    }

    /// Exposes the secret strictly at the transport boundary (for example,
    /// piping to a keychain CLI's `stdin` or attaching to an authorized
    /// in-process service adapter).
    pub fn expose_secret(&self) -> &str {
        std::str::from_utf8(&self.bytes).expect("SecretValue always stores valid UTF-8")
    }

    /// Exposes raw UTF-8 bytes strictly at the transport boundary.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretValue {
    fn drop(&mut self) {
        self.bytes.fill(0);
        std::hint::black_box(&self.bytes);
        self.bytes.clear();
    }
}

/// Broker operation kind recorded in redacted receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerOperation {
    Store,
    Resolve,
    Delete,
    Revoke,
    HealthCheck,
}

/// Outcome recorded in a redacted [`BrokerReceipt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerOutcome {
    Succeeded,
    NotFound,
    Denied,
    Unavailable,
}

/// Redacted, serializable receipt returned by [`CredentialBroker`] operations.
///
/// Contains only validated identifiers, statuses and structured codes—never
/// credential values or raw OS CLI stdout/stderr.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerReceipt {
    pub operation: BrokerOperation,
    pub mode: BrokerMode,
    pub backend: KeychainBackendKind,
    pub owner_principal_id: String,
    pub vault_ref: VaultRef,
    pub vault_status: VaultStatus,
    pub outcome: BrokerOutcome,
    pub diagnostic_code: Option<String>,
    pub affected_binding_ids: Vec<String>,
}

/// Non-secret metadata for a service binding tracked by [`CredentialBroker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedBinding {
    pub binding_id: String,
    pub owner_principal_id: String,
    pub vault_ref: VaultRef,
    pub vault_status: VaultStatus,
}

/// Fail-closed, secret-free errors returned by [`CredentialBroker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerError {
    InvalidVaultRef {
        reason: &'static str,
    },
    InvalidBindingId,
    EmptySecret,
    SecretContainsInvalidControlChars,
    NotFound {
        vault_ref: VaultRef,
    },
    CrossPrincipalAccessDenied {
        vault_ref: VaultRef,
    },
    BindingRevoked {
        vault_ref: VaultRef,
    },
    StoreUnavailable {
        backend: KeychainBackendKind,
        reason: StoreUnavailableReason,
        affected_bindings: Vec<String>,
    },
}

impl BrokerError {
    pub(crate) fn store_unavailable(
        backend: KeychainBackendKind,
        reason: StoreUnavailableReason,
        affected_bindings: Vec<String>,
    ) -> Self {
        Self::StoreUnavailable {
            backend,
            reason,
            affected_bindings,
        }
    }

    pub const fn is_store_unavailable(&self) -> bool {
        matches!(self, Self::StoreUnavailable { .. })
    }
}

impl fmt::Display for BrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidVaultRef { reason } => write!(f, "invalid vault_ref: {reason}"),
            Self::InvalidBindingId => {
                f.write_str("binding_id must be 1..=128 lowercase ASCII identifier characters")
            }
            Self::EmptySecret => f.write_str("credential value must not be empty"),
            Self::SecretContainsInvalidControlChars => {
                f.write_str("credential value must not contain NUL, CR or LF characters")
            }
            Self::NotFound { vault_ref } => {
                write!(f, "credential entry not found for vault_ref {vault_ref}")
            }
            Self::CrossPrincipalAccessDenied { vault_ref } => write!(
                f,
                "principal is not authorized to access vault_ref {vault_ref}"
            ),
            Self::BindingRevoked { vault_ref } => {
                write!(f, "credential binding for vault_ref {vault_ref} is revoked")
            }
            Self::StoreUnavailable {
                backend,
                reason,
                affected_bindings,
            } => write!(
                f,
                "credential store unavailable ({backend}: {reason}; affected bindings: {})",
                affected_bindings.len()
            ),
        }
    }
}

impl std::error::Error for BrokerError {}

enum BrokerBackend {
    Live(OsKeyringClient),
    Synthetic(SyntheticVault),
}

impl fmt::Debug for BrokerBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Live(client) => f.debug_tuple("Live").field(client).finish(),
            Self::Synthetic(vault) => f.debug_tuple("Synthetic").field(vault).finish(),
        }
    }
}

#[derive(Default)]
struct BrokerRegistry {
    bindings: BTreeMap<String, TrackedBinding>,
    vault_owners: BTreeMap<VaultRef, PrincipalId>,
    revoked_vaults: BTreeMap<VaultRef, PrincipalId>,
}

/// Runtime credential broker isolating live OS keychain credentials and
/// synthetic offline credentials behind opaque `vault_ref` handles.
pub struct CredentialBroker {
    backend: BrokerBackend,
    registry: RwLock<BrokerRegistry>,
}

impl fmt::Debug for CredentialBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self
            .registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("CredentialBroker")
            .field("mode", &self.mode())
            .field("backend", &self.backend)
            .field("tracked_bindings", &guard.bindings.len())
            .finish()
    }
}

impl CredentialBroker {
    /// Creates a live-mode broker backed by the native OS credential store CLI
    /// (`/usr/bin/security -i` on macOS, `secret-tool` on Linux).
    pub fn live() -> Self {
        Self::live_with_client(OsKeyringClient::system_default())
    }

    /// Creates a live-mode broker with an explicit [`OsKeyringClient`]
    /// (allowing deterministic cross-platform command-runner verification).
    pub fn live_with_client(client: OsKeyringClient) -> Self {
        Self {
            backend: BrokerBackend::Live(client),
            registry: RwLock::new(BrokerRegistry::default()),
        }
    }

    /// Creates a synthetic-mode broker backed by the supplied isolated
    /// [`SyntheticVault`] (zero OS keychain access, zero outbound network).
    pub fn synthetic(vault: SyntheticVault) -> Self {
        Self {
            backend: BrokerBackend::Synthetic(vault),
            registry: RwLock::new(BrokerRegistry::default()),
        }
    }

    /// Creates a synthetic-mode broker pre-seeded with deterministic fictional
    /// accounts.
    pub fn synthetic_with_defaults() -> Self {
        Self::synthetic(SyntheticVault::with_fictional_defaults())
    }

    pub const fn mode(&self) -> BrokerMode {
        match &self.backend {
            BrokerBackend::Live(_) => BrokerMode::Live,
            BrokerBackend::Synthetic(_) => BrokerMode::Synthetic,
        }
    }

    pub const fn backend_kind(&self) -> KeychainBackendKind {
        match &self.backend {
            BrokerBackend::Live(client) => client.backend(),
            BrokerBackend::Synthetic(_) => KeychainBackendKind::SyntheticVault,
        }
    }

    /// Registers a service binding so the broker can track its [`VaultStatus`]
    /// and fail it closed to [`VaultStatus::Unavailable`] if the backing store
    /// becomes unavailable.
    pub fn register_binding(
        &self,
        binding_id: impl Into<String>,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<TrackedBinding, BrokerError> {
        let binding_id = binding_id.into();
        if !is_valid_binding_id(&binding_id) {
            return Err(BrokerError::InvalidBindingId);
        }
        let mut guard = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing_owner) = guard.vault_owners.get(vault_ref)
            && existing_owner != owner
        {
            return Err(BrokerError::CrossPrincipalAccessDenied {
                vault_ref: vault_ref.clone(),
            });
        }
        let status = if guard.revoked_vaults.contains_key(vault_ref) {
            VaultStatus::Revoked
        } else {
            VaultStatus::Available
        };
        guard.vault_owners.insert(vault_ref.clone(), owner.clone());
        let record = TrackedBinding {
            binding_id: binding_id.clone(),
            owner_principal_id: owner.as_str().to_string(),
            vault_ref: vault_ref.clone(),
            vault_status: status,
        };
        guard.bindings.insert(binding_id, record.clone());
        Ok(record)
    }

    /// Returns the current tracked [`VaultStatus`] for `binding_id`, if registered.
    pub fn binding_status(&self, binding_id: &str) -> Option<VaultStatus> {
        let guard = self
            .registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.bindings.get(binding_id).map(|b| b.vault_status)
    }

    /// Lists all tracked bindings owned by `owner`.
    pub fn bindings_for_principal(&self, owner: &PrincipalId) -> Vec<TrackedBinding> {
        let guard = self
            .registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .bindings
            .values()
            .filter(|b| b.owner_principal_id == owner.as_str())
            .cloned()
            .collect()
    }

    /// Stores a credential behind `(owner, vault_ref)`.
    ///
    /// Live mode writes exclusively via native OS keychain CLI stdin; synthetic
    /// mode writes exclusively into the isolated in-process synthetic vault.
    pub fn store(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
        secret: &SecretValue,
    ) -> Result<BrokerReceipt, BrokerError> {
        self.check_owner_and_not_revoked(owner, vault_ref)?;

        let result = match &self.backend {
            BrokerBackend::Live(client) => client.store(owner, vault_ref, secret),
            BrokerBackend::Synthetic(vault) => vault.store(owner, vault_ref, secret),
        };

        match result {
            Ok(()) => {
                self.record_available(owner, vault_ref);
                Ok(BrokerReceipt {
                    operation: BrokerOperation::Store,
                    mode: self.mode(),
                    backend: self.backend_kind(),
                    owner_principal_id: owner.as_str().to_string(),
                    vault_ref: vault_ref.clone(),
                    vault_status: VaultStatus::Available,
                    outcome: BrokerOutcome::Succeeded,
                    diagnostic_code: None,
                    affected_binding_ids: Vec::new(),
                })
            }
            Err(err) => Err(self.handle_backend_error(err)),
        }
    }

    /// Resolves a credential for `(owner, vault_ref)` after enforcing principal
    /// isolation and revocation state.
    pub fn resolve(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<(SecretValue, BrokerReceipt), BrokerError> {
        self.check_owner_and_not_revoked(owner, vault_ref)?;

        let result = match &self.backend {
            BrokerBackend::Live(client) => client.resolve(owner, vault_ref),
            BrokerBackend::Synthetic(vault) => vault.resolve(owner, vault_ref),
        };

        match result {
            Ok(secret) => {
                self.record_available(owner, vault_ref);
                let receipt = BrokerReceipt {
                    operation: BrokerOperation::Resolve,
                    mode: self.mode(),
                    backend: self.backend_kind(),
                    owner_principal_id: owner.as_str().to_string(),
                    vault_ref: vault_ref.clone(),
                    vault_status: VaultStatus::Available,
                    outcome: BrokerOutcome::Succeeded,
                    diagnostic_code: None,
                    affected_binding_ids: Vec::new(),
                };
                Ok((secret, receipt))
            }
            Err(err) => Err(self.handle_backend_error(err)),
        }
    }

    /// Deletes a credential for `(owner, vault_ref)` from the active store and
    /// marks dependent bindings [`VaultStatus::Revoked`].
    pub fn delete(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<BrokerReceipt, BrokerError> {
        self.check_owner_only(owner, vault_ref)?;

        let result = match &self.backend {
            BrokerBackend::Live(client) => client.delete(owner, vault_ref),
            BrokerBackend::Synthetic(vault) => vault.delete(owner, vault_ref),
        };

        match result {
            Ok(()) => {
                let affected = self.mark_vault_revoked(owner, vault_ref);
                Ok(BrokerReceipt {
                    operation: BrokerOperation::Delete,
                    mode: self.mode(),
                    backend: self.backend_kind(),
                    owner_principal_id: owner.as_str().to_string(),
                    vault_ref: vault_ref.clone(),
                    vault_status: VaultStatus::Revoked,
                    outcome: BrokerOutcome::Succeeded,
                    diagnostic_code: None,
                    affected_binding_ids: affected,
                })
            }
            Err(err) => Err(self.handle_backend_error(err)),
        }
    }

    /// Revokes a registered binding by ID, deleting its backing credential if
    /// present and marking the vault reference permanently revoked.
    pub fn revoke_binding(
        &self,
        owner: &PrincipalId,
        binding_id: &str,
    ) -> Result<BrokerReceipt, BrokerError> {
        let vault_ref = {
            let guard = self
                .registry
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(binding) = guard.bindings.get(binding_id) else {
                return Err(BrokerError::InvalidBindingId);
            };
            if binding.owner_principal_id != owner.as_str() {
                return Err(BrokerError::CrossPrincipalAccessDenied {
                    vault_ref: binding.vault_ref.clone(),
                });
            }
            binding.vault_ref.clone()
        };

        let delete_result = match &self.backend {
            BrokerBackend::Live(client) => client.delete(owner, &vault_ref),
            BrokerBackend::Synthetic(vault) => vault.delete(owner, &vault_ref),
        };

        match delete_result {
            Ok(()) | Err(BrokerError::NotFound { .. }) => {
                let affected = self.mark_vault_revoked(owner, &vault_ref);
                Ok(BrokerReceipt {
                    operation: BrokerOperation::Revoke,
                    mode: self.mode(),
                    backend: self.backend_kind(),
                    owner_principal_id: owner.as_str().to_string(),
                    vault_ref,
                    vault_status: VaultStatus::Revoked,
                    outcome: BrokerOutcome::Succeeded,
                    diagnostic_code: None,
                    affected_binding_ids: affected,
                })
            }
            Err(err) => Err(self.handle_backend_error(err)),
        }
    }

    /// Probes the backing credential store; on unavailability, marks all
    /// non-revoked dependent bindings [`VaultStatus::Unavailable`] and fails
    /// closed with [`BrokerError::StoreUnavailable`].
    pub fn health_check(&self) -> Result<VaultStatus, BrokerError> {
        let result = match &self.backend {
            BrokerBackend::Live(client) => client.health_check(),
            BrokerBackend::Synthetic(vault) => vault.health_check(),
        };
        match result {
            Ok(()) => Ok(VaultStatus::Available),
            Err(err) => Err(self.handle_backend_error(err)),
        }
    }

    fn check_owner_only(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<(), BrokerError> {
        let guard = self
            .registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing_owner) = guard.vault_owners.get(vault_ref)
            && existing_owner != owner
        {
            return Err(BrokerError::CrossPrincipalAccessDenied {
                vault_ref: vault_ref.clone(),
            });
        }
        Ok(())
    }

    fn check_owner_and_not_revoked(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<(), BrokerError> {
        let guard = self
            .registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing_owner) = guard.vault_owners.get(vault_ref)
            && existing_owner != owner
        {
            return Err(BrokerError::CrossPrincipalAccessDenied {
                vault_ref: vault_ref.clone(),
            });
        }
        if guard.revoked_vaults.contains_key(vault_ref) {
            return Err(BrokerError::BindingRevoked {
                vault_ref: vault_ref.clone(),
            });
        }
        Ok(())
    }

    fn record_available(&self, owner: &PrincipalId, vault_ref: &VaultRef) {
        let mut guard = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.vault_owners.insert(vault_ref.clone(), owner.clone());
        for binding in guard.bindings.values_mut() {
            if &binding.vault_ref == vault_ref && binding.vault_status != VaultStatus::Revoked {
                binding.vault_status = VaultStatus::Available;
            }
        }
    }

    fn mark_vault_revoked(&self, owner: &PrincipalId, vault_ref: &VaultRef) -> Vec<String> {
        let mut guard = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.vault_owners.insert(vault_ref.clone(), owner.clone());
        guard
            .revoked_vaults
            .insert(vault_ref.clone(), owner.clone());
        let mut affected = Vec::new();
        for binding in guard.bindings.values_mut() {
            if &binding.vault_ref == vault_ref {
                binding.vault_status = VaultStatus::Revoked;
                affected.push(binding.binding_id.clone());
            }
        }
        affected
    }

    fn mark_all_non_revoked_bindings_unavailable(&self) -> Vec<String> {
        let mut guard = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut affected = Vec::new();
        for binding in guard.bindings.values_mut() {
            if binding.vault_status != VaultStatus::Revoked {
                binding.vault_status = VaultStatus::Unavailable;
                affected.push(binding.binding_id.clone());
            }
        }
        affected
    }

    fn handle_backend_error(&self, err: BrokerError) -> BrokerError {
        match err {
            BrokerError::StoreUnavailable {
                backend, reason, ..
            } => {
                let affected_bindings = self.mark_all_non_revoked_bindings_unavailable();
                BrokerError::StoreUnavailable {
                    backend,
                    reason,
                    affected_bindings,
                }
            }
            other => other,
        }
    }
}

fn is_valid_binding_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    if bytes.len() > MAX_BINDING_ID_LEN || !first.is_ascii_lowercase() {
        return false;
    }
    rest.iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-'))
}
