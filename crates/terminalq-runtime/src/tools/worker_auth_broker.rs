//! Opaque worker-boundary authorization broker mediating scoped handles so
//! reusable secret values never appear in model prompts, context, tool
//! receipts, transcripts, container `argv`, container environment variables, or
//! error diagnostics (R010, D010).
//!
//! Architecture:
//! - Isolated container workers never receive raw credentials (`SecretValue`),
//!   keychain access, or plaintext secret files.
//! - When a brokered tool invocation requires service authorization, the host
//!   control plane mints a short-lived, call-bound, scope-restricted opaque
//!   [`WorkerAuthHandle`] (`whd_*`) backed by [`CredentialBroker`] and
//!   [`VaultRef`].
//! - Only the opaque handle identifier crosses into the worker or appears in
//!   receipts/transcripts.
//! - Actual authenticated service calls are mediated exclusively on the host
//!   via [`WorkerAuthBroker::mediate_service_call`], which resolves the
//!   [`SecretValue`] just-in-time from [`CredentialBroker`], passes it only to
//!   the injected [`AuthorizedServiceTransport`], verifies the response body
//!   does not echo the secret value back to the worker, and zeroizes the secret
//!   on `Drop`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::{ServiceScope, contains_sensitive_marker};

use crate::credential_broker::{BrokerError, CredentialBroker, SecretValue, VaultRef, VaultStatus};
use crate::tools::evidence::ToolCallId;
use crate::tools::manifest::{
    ToolManifestKey, contains_personal_path_or_userinfo, validate_runtime_slug,
};

/// Prefix for every opaque worker-boundary authorization handle.
pub const WORKER_AUTH_HANDLE_PREFIX: &str = "whd_";

/// Maximum ASCII byte length of a validated [`WorkerAuthHandle`].
pub const MAX_WORKER_AUTH_HANDLE_LEN: usize = 128;

/// Default handle lease TTL in milliseconds (60 seconds).
pub const DEFAULT_WORKER_AUTH_TTL_MS: u64 = 60_000;

/// Maximum permitted handle lease TTL in milliseconds (5 minutes).
pub const MAX_WORKER_AUTH_TTL_MS: u64 = 300_000;

/// Maximum permitted invocation uses per single scoped handle lease.
pub const MAX_WORKER_AUTH_USES: u32 = 16;

/// Opaque, short-lived worker authorization handle matching
/// `^whd_[a-z0-9][a-z0-9_.-]*$`.
///
/// Safe for logs, receipts, transcripts and worker environment handoff because
/// it contains zero credential material and cannot be resolved outside the
/// host [`WorkerAuthBroker`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct WorkerAuthHandle(String);

impl WorkerAuthHandle {
    /// Parses and validates an opaque `whd_*` handle identifier.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, WorkerAuthError> {
        let value = raw.as_ref();
        if value.is_empty() || value.len() > MAX_WORKER_AUTH_HANDLE_LEN {
            return Err(WorkerAuthError::InvalidHandle {
                reason: "worker auth handle must be 1..=128 ASCII characters",
            });
        }
        let Some(rest) = value.strip_prefix(WORKER_AUTH_HANDLE_PREFIX) else {
            return Err(WorkerAuthError::InvalidHandle {
                reason: "worker auth handle must start with 'whd_'",
            });
        };
        let bytes = rest.as_bytes();
        let Some((&first, tail)) = bytes.split_first() else {
            return Err(WorkerAuthError::InvalidHandle {
                reason: "worker auth handle must include an opaque identifier after 'whd_'",
            });
        };
        if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return Err(WorkerAuthError::InvalidHandle {
                reason: "worker auth handle must match ^whd_[a-z0-9][a-z0-9_.-]*$",
            });
        }
        if !tail.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        }) {
            return Err(WorkerAuthError::InvalidHandle {
                reason: "worker auth handle must match ^whd_[a-z0-9][a-z0-9_.-]*$",
            });
        }
        if value.contains("..")
            || has_forbidden_marker(value)
            || contains_personal_path_or_userinfo(value)
        {
            return Err(WorkerAuthError::InvalidHandle {
                reason: "worker auth handle must be opaque and free of credential or path markers",
            });
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkerAuthHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for WorkerAuthHandle {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Request to mint a call-bound, scope-restricted [`WorkerAuthHandle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerAuthLeaseRequest {
    pub call_id: ToolCallId,
    pub run_id: BotRunId,
    pub tool_key: ToolManifestKey,
    pub service_id: String,
    pub owner_principal_id: PrincipalId,
    pub vault_ref: VaultRef,
    pub required_scopes: BTreeSet<ServiceScope>,
    pub granted_scopes: BTreeSet<ServiceScope>,
    pub issued_at_epoch_ms: u64,
    pub ttl_ms: u64,
    pub max_uses: u32,
}

/// Non-secret metadata for an active or retired scoped worker handle.
///
/// Never stores raw secret material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerAuthLease {
    pub handle: WorkerAuthHandle,
    pub call_id: ToolCallId,
    #[serde(with = "serde_bot_run_id")]
    pub run_id: BotRunId,
    pub tool_id: String,
    pub tool_version: String,
    pub service_id: String,
    #[serde(with = "serde_principal_id")]
    pub owner_principal_id: PrincipalId,
    pub vault_ref: VaultRef,
    pub backing_vault_status: VaultStatus,
    #[serde(with = "serde_service_scopes")]
    pub effective_scopes: BTreeSet<ServiceScope>,
    pub issued_at_epoch_ms: u64,
    pub expires_at_epoch_ms: u64,
    pub max_uses: u32,
    pub uses_consumed: u32,
    pub revoked: bool,
}

impl WorkerAuthLease {
    /// Verifies that every serialized field on this lease metadata record is
    /// safe to inspect in receipts or transcripts without secret markers.
    pub fn is_safe_for_transcript(&self) -> bool {
        let Ok(json) = serde_json::to_string(self) else {
            return false;
        };
        !has_forbidden_marker(&json) && !contains_personal_path_or_userinfo(&json)
    }
}

/// Operation kind recorded in a redacted [`WorkerAuthReceipt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerAuthOperation {
    Issue,
    Mediate,
    Revoke,
}

/// Redacted, serializable receipt for every worker-auth broker operation.
///
/// Contains only validated identifiers, statuses and fixed machine-readable
/// outcome codes—never raw credentials or raw upstream error bodies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerAuthReceipt {
    pub operation: WorkerAuthOperation,
    pub handle: WorkerAuthHandle,
    pub call_id: ToolCallId,
    #[serde(with = "serde_bot_run_id")]
    pub run_id: BotRunId,
    pub service_id: String,
    #[serde(with = "serde_principal_id")]
    pub owner_principal_id: PrincipalId,
    pub vault_ref: VaultRef,
    pub vault_status: VaultStatus,
    #[serde(with = "serde_service_scopes")]
    pub effective_scopes: BTreeSet<ServiceScope>,
    pub outcome_code: String,
}

impl WorkerAuthReceipt {
    /// Verifies that no sensitive credential markers or personal paths exist
    /// anywhere in the serialized receipt.
    pub fn is_sanitized(&self) -> bool {
        if self.outcome_code.is_empty() || self.outcome_code.len() > 128 {
            return false;
        }
        let Ok(json) = serde_json::to_string(self) else {
            return false;
        };
        !has_forbidden_marker(&json) && !contains_personal_path_or_userinfo(&json)
    }
}

/// Mediated service call submitted on behalf of an isolated worker using only
/// an opaque [`WorkerAuthHandle`].
#[derive(Debug, Clone, PartialEq)]
pub struct AuthorizedServiceCall {
    pub handle: WorkerAuthHandle,
    pub call_id: ToolCallId,
    pub service_id: String,
    pub required_scope: ServiceScope,
    pub operation: String,
    pub payload: Value,
    pub now_epoch_ms: u64,
}

/// Sanitized service response returned by [`WorkerAuthBroker::mediate_service_call`].
#[derive(Debug, Clone, PartialEq)]
pub struct MediatedServiceResponse {
    pub service_id: String,
    pub operation: String,
    pub status_code: u16,
    pub body: Value,
    pub receipt: WorkerAuthReceipt,
}

/// Raw transport output produced by an [`AuthorizedServiceTransport`].
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceTransportOutput {
    pub status_code: u16,
    pub body: Value,
}

/// Secret-free failure returned by an [`AuthorizedServiceTransport`].
///
/// Carries only a static machine-readable `reason_code` so raw upstream error
/// bodies containing bearer tokens or cookies can never leak into diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceTransportFailure {
    pub reason_code: &'static str,
}

impl ServiceTransportFailure {
    pub const fn new(reason_code: &'static str) -> Self {
        Self { reason_code }
    }
}

/// Host-side service transport receiving an ephemeral [`SecretValue`] strictly
/// at the authorized outbound boundary inside the host process.
///
/// Isolated container workers never implement or hold a reference to this
/// trait.
pub trait AuthorizedServiceTransport: Send + Sync {
    fn execute_authorized(
        &self,
        service_id: &str,
        operation: &str,
        scope: &ServiceScope,
        payload: &Value,
        secret: &SecretValue,
    ) -> Result<ServiceTransportOutput, ServiceTransportFailure>;
}

/// Fail-closed default transport rejecting every outbound mediated call.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyAllServiceTransport;

impl AuthorizedServiceTransport for DenyAllServiceTransport {
    fn execute_authorized(
        &self,
        _service_id: &str,
        _operation: &str,
        _scope: &ServiceScope,
        _payload: &Value,
        _secret: &SecretValue,
    ) -> Result<ServiceTransportOutput, ServiceTransportFailure> {
        Err(ServiceTransportFailure::new("service_transport_disabled"))
    }
}

/// Fail-closed, secret-free errors returned by [`WorkerAuthBroker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerAuthError {
    InvalidHandle {
        reason: &'static str,
    },
    InvalidServiceId,
    InvalidOperation,
    InvalidLeaseConfig {
        reason: &'static str,
    },
    HandleNotFound {
        handle: WorkerAuthHandle,
    },
    HandleRevoked {
        handle: WorkerAuthHandle,
    },
    HandleExpired {
        handle: WorkerAuthHandle,
    },
    HandleExhausted {
        handle: WorkerAuthHandle,
    },
    CallBindingMismatch {
        handle: WorkerAuthHandle,
    },
    ServiceMismatch {
        handle: WorkerAuthHandle,
    },
    ScopeDenied {
        handle: Option<WorkerAuthHandle>,
        scope: ServiceScope,
    },
    CredentialUnavailable {
        vault_ref: VaultRef,
        reason_code: &'static str,
    },
    CredentialDenied {
        vault_ref: VaultRef,
        reason_code: &'static str,
    },
    ServiceTransportFailed {
        service_id: String,
        reason_code: &'static str,
    },
    SecretLeakPrevented {
        service_id: String,
    },
    EntropyUnavailable,
    BrokerLockUnavailable,
}

impl WorkerAuthError {
    /// Stable, secret-free machine-readable error code suitable for sanitized
    /// receipts and audit records.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidHandle { .. } => "worker_auth_invalid_handle",
            Self::InvalidServiceId => "worker_auth_invalid_service_id",
            Self::InvalidOperation => "worker_auth_invalid_operation",
            Self::InvalidLeaseConfig { .. } => "worker_auth_invalid_lease_config",
            Self::HandleNotFound { .. } => "worker_auth_handle_not_found",
            Self::HandleRevoked { .. } => "worker_auth_handle_revoked",
            Self::HandleExpired { .. } => "worker_auth_handle_expired",
            Self::HandleExhausted { .. } => "worker_auth_handle_exhausted",
            Self::CallBindingMismatch { .. } => "worker_auth_call_binding_mismatch",
            Self::ServiceMismatch { .. } => "worker_auth_service_mismatch",
            Self::ScopeDenied { .. } => "worker_auth_scope_denied",
            Self::CredentialUnavailable { .. } => "worker_auth_credential_unavailable",
            Self::CredentialDenied { .. } => "worker_auth_credential_denied",
            Self::ServiceTransportFailed { .. } => "worker_auth_service_transport_failed",
            Self::SecretLeakPrevented { .. } => "worker_auth_secret_leak_prevented",
            Self::EntropyUnavailable => "worker_auth_entropy_unavailable",
            Self::BrokerLockUnavailable => "worker_auth_broker_lock_unavailable",
        }
    }
}

impl fmt::Display for WorkerAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHandle { reason } => write!(f, "invalid worker auth handle: {reason}"),
            Self::InvalidServiceId => {
                f.write_str("service_id must be a valid non-secret lowercase runtime slug")
            }
            Self::InvalidOperation => {
                f.write_str("operation must be a valid non-secret lowercase runtime slug")
            }
            Self::InvalidLeaseConfig { reason } => {
                write!(f, "invalid worker auth lease configuration: {reason}")
            }
            Self::HandleNotFound { handle } => {
                write!(f, "worker auth handle {handle} was not found")
            }
            Self::HandleRevoked { handle } => {
                write!(f, "worker auth handle {handle} has been revoked")
            }
            Self::HandleExpired { handle } => {
                write!(f, "worker auth handle {handle} has expired")
            }
            Self::HandleExhausted { handle } => {
                write!(
                    f,
                    "worker auth handle {handle} has exhausted its permitted uses"
                )
            }
            Self::CallBindingMismatch { handle } => {
                write!(
                    f,
                    "worker auth handle {handle} is bound to a different tool call"
                )
            }
            Self::ServiceMismatch { handle } => {
                write!(
                    f,
                    "worker auth handle {handle} is bound to a different service"
                )
            }
            Self::ScopeDenied { scope, .. } => {
                write!(
                    f,
                    "worker auth handle does not grant required scope '{scope}'"
                )
            }
            Self::CredentialUnavailable {
                vault_ref,
                reason_code,
            } => write!(
                f,
                "brokered credential {vault_ref} is unavailable ({reason_code})"
            ),
            Self::CredentialDenied {
                vault_ref,
                reason_code,
            } => write!(
                f,
                "brokered credential {vault_ref} was denied ({reason_code})"
            ),
            Self::ServiceTransportFailed {
                service_id,
                reason_code,
            } => write!(
                f,
                "authorized service call to '{service_id}' failed ({reason_code})"
            ),
            Self::SecretLeakPrevented { service_id } => write!(
                f,
                "service '{service_id}' response contained secret material and was blocked fail-closed"
            ),
            Self::EntropyUnavailable => {
                f.write_str("OS cryptographic entropy source is unavailable for handle issuance")
            }
            Self::BrokerLockUnavailable => {
                f.write_str("worker auth broker internal lock is unavailable")
            }
        }
    }
}

impl std::error::Error for WorkerAuthError {}

/// Injectable cross-PRD worker-boundary authorization broker trait (D010).
pub trait WorkerAuthBroker: Send + Sync {
    /// Issues a call-bound, scope-restricted opaque [`WorkerAuthHandle`] backed
    /// by a verified [`VaultRef`] without exposing reusable secret values.
    fn issue_scoped_handle(
        &self,
        request: WorkerAuthLeaseRequest,
    ) -> Result<(WorkerAuthLease, WorkerAuthReceipt), WorkerAuthError>;

    /// Mediates an authorized service call strictly on the host using an
    /// active opaque [`WorkerAuthHandle`].
    fn mediate_service_call(
        &self,
        call: &AuthorizedServiceCall,
    ) -> Result<MediatedServiceResponse, WorkerAuthError>;

    /// Revokes a single handle so subsequent mediation attempts fail closed.
    fn revoke_handle(
        &self,
        handle: &WorkerAuthHandle,
    ) -> Result<WorkerAuthReceipt, WorkerAuthError>;

    /// Revokes every handle bound to `call_id` (for automatic teardown when a
    /// worker invocation completes, times out, cancels or fails).
    fn revoke_call_handles(&self, call_id: &ToolCallId) -> usize;

    /// Returns non-secret lease metadata for `handle`, if registered.
    fn inspect_lease(&self, handle: &WorkerAuthHandle) -> Option<WorkerAuthLease>;
}

/// RAII guard automatically revoking all scoped worker handles bound to a
/// `call_id` when the worker invocation exits (success, timeout, cancel, or
/// failure).
pub struct WorkerAuthHandleGuard {
    broker: Arc<dyn WorkerAuthBroker>,
    call_id: ToolCallId,
}

impl WorkerAuthHandleGuard {
    pub fn new(broker: Arc<dyn WorkerAuthBroker>, call_id: ToolCallId) -> Self {
        Self { broker, call_id }
    }

    pub fn call_id(&self) -> &ToolCallId {
        &self.call_id
    }
}

impl Drop for WorkerAuthHandleGuard {
    fn drop(&mut self) {
        let _ = self.broker.revoke_call_handles(&self.call_id);
    }
}

/// Production [`WorkerAuthBroker`] backed by [`CredentialBroker`] and an
/// injectable host-side [`AuthorizedServiceTransport`].
pub struct CredentialBackedWorkerAuthBroker {
    credential_broker: Arc<CredentialBroker>,
    transport: Arc<dyn AuthorizedServiceTransport>,
    leases: Mutex<BTreeMap<WorkerAuthHandle, WorkerAuthLease>>,
    sequence: AtomicU64,
}

impl fmt::Debug for CredentialBackedWorkerAuthBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.leases.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("CredentialBackedWorkerAuthBroker")
            .field("credential_broker", &self.credential_broker)
            .field("tracked_leases", &count)
            .finish()
    }
}

impl CredentialBackedWorkerAuthBroker {
    /// Creates a new worker auth broker backed by `credential_broker` and
    /// `transport`.
    pub fn new(
        credential_broker: Arc<CredentialBroker>,
        transport: Arc<dyn AuthorizedServiceTransport>,
    ) -> Self {
        Self {
            credential_broker,
            transport,
            leases: Mutex::new(BTreeMap::new()),
            sequence: AtomicU64::new(1),
        }
    }

    /// Creates a fail-closed worker auth broker with [`DenyAllServiceTransport`].
    pub fn with_deny_all_transport(credential_broker: Arc<CredentialBroker>) -> Self {
        Self::new(credential_broker, Arc::new(DenyAllServiceTransport))
    }

    fn mint_opaque_handle(
        &self,
        request: &WorkerAuthLeaseRequest,
    ) -> Result<WorkerAuthHandle, WorkerAuthError> {
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed);
        let entropy = read_os_csprng_entropy()?;
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq-worker-auth-handle-v1\0");
        // Mix OS CSPRNG entropy so opaque bearer handles are unpredictable and
        // never repeat across process restarts for identical call metadata.
        hasher.update(entropy);
        hasher.update(b"\0");
        hasher.update(std::process::id().to_be_bytes());
        hasher.update(seq.to_be_bytes());
        hasher.update(b"\0");
        hasher.update(request.call_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(request.run_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(request.service_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(request.owner_principal_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(request.issued_at_epoch_ms.to_be_bytes());
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(WORKER_AUTH_HANDLE_PREFIX.len() + 32);
        hex.push_str(WORKER_AUTH_HANDLE_PREFIX);
        for byte in &digest[..16] {
            use fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        Ok(WorkerAuthHandle::parse(hex).expect("hex-encoded whd_ handle is always valid"))
    }

    fn current_backing_vault_status(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
        fallback: VaultStatus,
    ) -> VaultStatus {
        let mut observed: Option<VaultStatus> = None;
        for binding in self.credential_broker.bindings_for_principal(owner) {
            if &binding.vault_ref != vault_ref {
                continue;
            }
            observed = Some(match (observed, binding.vault_status) {
                (Some(VaultStatus::Revoked), _) | (_, VaultStatus::Revoked) => VaultStatus::Revoked,
                (Some(VaultStatus::Unavailable), _) | (_, VaultStatus::Unavailable) => {
                    VaultStatus::Unavailable
                }
                _ => VaultStatus::Available,
            });
        }
        observed.unwrap_or(fallback)
    }
}

impl WorkerAuthBroker for CredentialBackedWorkerAuthBroker {
    fn issue_scoped_handle(
        &self,
        request: WorkerAuthLeaseRequest,
    ) -> Result<(WorkerAuthLease, WorkerAuthReceipt), WorkerAuthError> {
        if !validate_safe_slug(&request.service_id) {
            return Err(WorkerAuthError::InvalidServiceId);
        }
        if request.issued_at_epoch_ms == 0 {
            return Err(WorkerAuthError::InvalidLeaseConfig {
                reason: "issued_at_epoch_ms must be greater than zero",
            });
        }
        if request.ttl_ms == 0 || request.ttl_ms > MAX_WORKER_AUTH_TTL_MS {
            return Err(WorkerAuthError::InvalidLeaseConfig {
                reason: "ttl_ms must be in 1..=300000",
            });
        }
        if request.max_uses == 0 || request.max_uses > MAX_WORKER_AUTH_USES {
            return Err(WorkerAuthError::InvalidLeaseConfig {
                reason: "max_uses must be in 1..=16",
            });
        }
        let expires_at_epoch_ms = request
            .issued_at_epoch_ms
            .checked_add(request.ttl_ms)
            .ok_or(WorkerAuthError::InvalidLeaseConfig {
                reason: "lease expiry timestamp overflowed",
            })?;
        if request.required_scopes.is_empty() {
            return Err(WorkerAuthError::InvalidLeaseConfig {
                reason: "required_scopes must not be empty",
            });
        }
        for scope in &request.required_scopes {
            if !request.granted_scopes.contains(scope) {
                return Err(WorkerAuthError::ScopeDenied {
                    handle: None,
                    scope: scope.clone(),
                });
            }
        }
        let effective_scopes: BTreeSet<ServiceScope> = request
            .required_scopes
            .intersection(&request.granted_scopes)
            .cloned()
            .collect();

        // Fail closed immediately if the credential store is unavailable,
        // revoked, missing, or owned by another principal. The resolved
        // SecretValue is dropped and zeroized immediately without ever leaving
        // this scope.
        let (ephemeral_secret, broker_receipt) = self
            .credential_broker
            .resolve(&request.owner_principal_id, &request.vault_ref)
            .map_err(|err| map_credential_error(&request.vault_ref, err))?;
        drop(ephemeral_secret);

        let handle = self.mint_opaque_handle(&request)?;
        let lease = WorkerAuthLease {
            handle: handle.clone(),
            call_id: request.call_id.clone(),
            run_id: request.run_id.clone(),
            tool_id: request.tool_key.tool_id.as_str().to_owned(),
            tool_version: request.tool_key.version.as_str().to_owned(),
            service_id: request.service_id.clone(),
            owner_principal_id: request.owner_principal_id.clone(),
            vault_ref: request.vault_ref.clone(),
            backing_vault_status: broker_receipt.vault_status,
            effective_scopes: effective_scopes.clone(),
            issued_at_epoch_ms: request.issued_at_epoch_ms,
            expires_at_epoch_ms,
            max_uses: request.max_uses,
            uses_consumed: 0,
            revoked: false,
        };

        let mut guard = self
            .leases
            .lock()
            .map_err(|_| WorkerAuthError::BrokerLockUnavailable)?;
        guard.insert(handle.clone(), lease.clone());
        drop(guard);

        let receipt = WorkerAuthReceipt {
            operation: WorkerAuthOperation::Issue,
            handle,
            call_id: request.call_id,
            run_id: request.run_id,
            service_id: request.service_id,
            owner_principal_id: request.owner_principal_id,
            vault_ref: request.vault_ref,
            vault_status: broker_receipt.vault_status,
            effective_scopes,
            outcome_code: "handle_issued".to_owned(),
        };

        Ok((lease, receipt))
    }

    fn mediate_service_call(
        &self,
        call: &AuthorizedServiceCall,
    ) -> Result<MediatedServiceResponse, WorkerAuthError> {
        if !validate_safe_slug(&call.service_id) {
            return Err(WorkerAuthError::InvalidServiceId);
        }
        if !validate_safe_slug(&call.operation) {
            return Err(WorkerAuthError::InvalidOperation);
        }

        // Atomically validate lease state and consume one use under the lock so
        // concurrent callers cannot exceed `max_uses`.
        let snapshot = {
            let mut guard = self
                .leases
                .lock()
                .map_err(|_| WorkerAuthError::BrokerLockUnavailable)?;
            let Some(lease) = guard.get_mut(&call.handle) else {
                return Err(WorkerAuthError::HandleNotFound {
                    handle: call.handle.clone(),
                });
            };
            if lease.revoked {
                return Err(WorkerAuthError::HandleRevoked {
                    handle: call.handle.clone(),
                });
            }
            if lease.call_id != call.call_id {
                return Err(WorkerAuthError::CallBindingMismatch {
                    handle: call.handle.clone(),
                });
            }
            if lease.service_id != call.service_id {
                return Err(WorkerAuthError::ServiceMismatch {
                    handle: call.handle.clone(),
                });
            }
            if call.now_epoch_ms < lease.issued_at_epoch_ms
                || call.now_epoch_ms >= lease.expires_at_epoch_ms
            {
                return Err(WorkerAuthError::HandleExpired {
                    handle: call.handle.clone(),
                });
            }
            if !lease.effective_scopes.contains(&call.required_scope) {
                return Err(WorkerAuthError::ScopeDenied {
                    handle: Some(call.handle.clone()),
                    scope: call.required_scope.clone(),
                });
            }
            if lease.uses_consumed >= lease.max_uses {
                return Err(WorkerAuthError::HandleExhausted {
                    handle: call.handle.clone(),
                });
            }
            lease.uses_consumed += 1;
            lease.clone()
        };

        // Resolve the secret just-in-time from CredentialBroker so revocation
        // or store unavailability occurring after handle issuance still fails
        // closed immediately.
        let (secret, broker_receipt) = self
            .credential_broker
            .resolve(&snapshot.owner_principal_id, &snapshot.vault_ref)
            .map_err(|err| map_credential_error(&snapshot.vault_ref, err))?;

        let transport_result = self.transport.execute_authorized(
            &call.service_id,
            &call.operation,
            &call.required_scope,
            &call.payload,
            &secret,
        );

        let output = match transport_result {
            Ok(output) => output,
            Err(failure) => {
                drop(secret);
                return Err(WorkerAuthError::ServiceTransportFailed {
                    service_id: call.service_id.clone(),
                    reason_code: failure.reason_code,
                });
            }
        };

        // Defense-in-depth: fail closed if a misbehaving upstream service
        // echoes the raw secret value anywhere in its JSON response body.
        let leaked = json_contains_secret(&output.body, secret.expose_secret());
        drop(secret);
        if leaked {
            return Err(WorkerAuthError::SecretLeakPrevented {
                service_id: call.service_id.clone(),
            });
        }

        let receipt = WorkerAuthReceipt {
            operation: WorkerAuthOperation::Mediate,
            handle: snapshot.handle,
            call_id: snapshot.call_id,
            run_id: snapshot.run_id,
            service_id: snapshot.service_id.clone(),
            owner_principal_id: snapshot.owner_principal_id,
            vault_ref: snapshot.vault_ref,
            vault_status: broker_receipt.vault_status,
            effective_scopes: snapshot.effective_scopes,
            outcome_code: "mediated_call_succeeded".to_owned(),
        };

        Ok(MediatedServiceResponse {
            service_id: snapshot.service_id,
            operation: call.operation.clone(),
            status_code: output.status_code,
            body: output.body,
            receipt,
        })
    }

    fn revoke_handle(
        &self,
        handle: &WorkerAuthHandle,
    ) -> Result<WorkerAuthReceipt, WorkerAuthError> {
        let lease_snapshot = {
            let mut guard = self
                .leases
                .lock()
                .map_err(|_| WorkerAuthError::BrokerLockUnavailable)?;
            let Some(lease) = guard.get_mut(handle) else {
                return Err(WorkerAuthError::HandleNotFound {
                    handle: handle.clone(),
                });
            };
            lease.revoked = true;
            lease.clone()
        };
        // Query live metadata-only status from CredentialBroker so the receipt
        // reflects any backing binding revocation/unavailability occurring
        // after issuance without falsely conflating handle revocation with
        // backing vault revocation.
        let live_vault_status = self.current_backing_vault_status(
            &lease_snapshot.owner_principal_id,
            &lease_snapshot.vault_ref,
            lease_snapshot.backing_vault_status,
        );
        let receipt = WorkerAuthReceipt {
            operation: WorkerAuthOperation::Revoke,
            handle: lease_snapshot.handle,
            call_id: lease_snapshot.call_id,
            run_id: lease_snapshot.run_id,
            service_id: lease_snapshot.service_id,
            owner_principal_id: lease_snapshot.owner_principal_id,
            vault_ref: lease_snapshot.vault_ref,
            vault_status: live_vault_status,
            effective_scopes: lease_snapshot.effective_scopes,
            outcome_code: "handle_revoked".to_owned(),
        };
        Ok(receipt)
    }

    fn revoke_call_handles(&self, call_id: &ToolCallId) -> usize {
        let Ok(mut guard) = self.leases.lock() else {
            return 0;
        };
        let mut revoked_count = 0usize;
        for lease in guard.values_mut() {
            if &lease.call_id == call_id && !lease.revoked {
                lease.revoked = true;
                revoked_count += 1;
            }
        }
        revoked_count
    }

    fn inspect_lease(&self, handle: &WorkerAuthHandle) -> Option<WorkerAuthLease> {
        let guard = self.leases.lock().ok()?;
        guard.get(handle).cloned()
    }
}

/// Returns true if any string key or value within `value` contains the exact
/// case-sensitive UTF-8 secret material `needle` (defense-in-depth against
/// accidental raw secret echo by upstream transports).
pub fn json_contains_secret(value: &Value, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|item| json_contains_secret(item, needle)),
        Value::Object(map) => map
            .iter()
            .any(|(key, val)| key.contains(needle) || json_contains_secret(val, needle)),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

fn map_credential_error(vault_ref: &VaultRef, err: BrokerError) -> WorkerAuthError {
    match err {
        BrokerError::StoreUnavailable { reason, .. } => WorkerAuthError::CredentialUnavailable {
            vault_ref: vault_ref.clone(),
            reason_code: reason.code(),
        },
        BrokerError::BindingRevoked { .. } => WorkerAuthError::CredentialDenied {
            vault_ref: vault_ref.clone(),
            reason_code: "binding_revoked",
        },
        BrokerError::CrossPrincipalAccessDenied { .. }
        | BrokerError::CrossPrincipalBindingAccessDenied { .. } => {
            WorkerAuthError::CredentialDenied {
                vault_ref: vault_ref.clone(),
                reason_code: "cross_principal_denied",
            }
        }
        BrokerError::NotFound { .. } | BrokerError::BindingNotFound { .. } => {
            WorkerAuthError::CredentialDenied {
                vault_ref: vault_ref.clone(),
                reason_code: "credential_not_found",
            }
        }
        _ => WorkerAuthError::CredentialDenied {
            vault_ref: vault_ref.clone(),
            reason_code: "credential_rejected",
        },
    }
}

fn validate_safe_slug(value: &str) -> bool {
    validate_runtime_slug(value)
        && !value.contains("..")
        && !has_forbidden_marker(value)
        && !contains_personal_path_or_userinfo(value)
}

/// Reads 32 bytes directly from the OS CSPRNG (`/dev/urandom` on macOS/Linux)
/// and fails closed with [`WorkerAuthError::EntropyUnavailable`] if OS entropy
/// cannot be read (never silently falling back to non-CSPRNG hashes).
fn read_os_csprng_entropy() -> Result<[u8; 32], WorkerAuthError> {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        let mut out = [0u8; 32];
        let mut file =
            std::fs::File::open("/dev/urandom").map_err(|_| WorkerAuthError::EntropyUnavailable)?;
        file.read_exact(&mut out)
            .map_err(|_| WorkerAuthError::EntropyUnavailable)?;
        Ok(out)
    }
    #[cfg(not(unix))]
    {
        Err(WorkerAuthError::EntropyUnavailable)
    }
}

fn has_forbidden_marker(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    contains_sensitive_marker(value)
        || lower.contains("credential")
        || lower.contains("authorization")
}

pub(crate) mod serde_bot_run_id {
    use super::*;

    pub fn serialize<S: Serializer>(val: &BotRunId, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(val.as_str())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BotRunId, D::Error> {
        let raw = String::deserialize(d)?;
        BotRunId::parse(&raw).map_err(serde::de::Error::custom)
    }
}

mod serde_principal_id {
    use super::*;

    pub fn serialize<S: Serializer>(val: &PrincipalId, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(val.as_str())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PrincipalId, D::Error> {
        let raw = String::deserialize(d)?;
        PrincipalId::parse(&raw).map_err(serde::de::Error::custom)
    }
}

mod serde_service_scopes {
    use super::*;

    pub fn serialize<S: Serializer>(val: &BTreeSet<ServiceScope>, s: S) -> Result<S::Ok, S::Error> {
        let list: Vec<&str> = val.iter().map(ServiceScope::as_str).collect();
        list.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeSet<ServiceScope>, D::Error> {
        let raw = Vec::<String>::deserialize(d)?;
        let mut out = BTreeSet::new();
        for item in raw {
            let scope = ServiceScope::parse(&item).map_err(serde::de::Error::custom)?;
            out.insert(scope);
        }
        Ok(out)
    }
}
