//! Versioned operator-approved `ToolManifest` registry, uniform
//! `EvidenceEnvelope` provenance types, initial read-only tool suite
//! (`document_retrieve`, `portfolio_inspect`, `deterministic_calculate`),
//! centralized `ToolBroker` with canonical argument validation, 6-layer
//! intersection authority, pre-execution rechecks and pre-disclosure checks,
//! and fail-closed container-based worker isolation with opaque auth brokering.

pub mod authority;
pub mod broker;
pub mod canonical_args;
pub mod container_backend;
pub mod evidence;
pub mod manifest;
pub mod readonly;
pub mod worker_auth_broker;
pub mod worker_isolation;

pub use authority::{
    ApprovalVerificationError, ApprovalVerifier, AuthorityDenial, AuthorityDenialReason,
    AuthoritySnapshot, BotAuthority, DenyAllApprovalVerifier, DisclosureAuthorityCheck,
    DisclosureDenial, DisclosureDenialReason, EffectiveAuthority, EvidenceRecordStatus,
    EvidenceStatusResolver, ExecutionAuthorityCheck, FailClosedEvidenceStatusResolver,
    InMemoryApprovalVerifier, InMemoryEvidenceStatusResolver, InitiatingDelegation,
    InitiatingDelegationSpec, RoomAuthority, ServiceAuthority, ServiceBindingGrant, ToolGrant,
    ToolGrantSet, VerifiedApproval, VerifiedDisclosure, evaluate_disclosure_authority,
    evaluate_execution_authority, required_capabilities_for_manifest,
};
pub use broker::{
    AuthoritySnapshotProvider, BrokerCheckPhase, BrokerDenial, BrokerDenialKind,
    BrokerExecutionOutcome, DisclosedToolResult, DisclosureOutcome, DispatchOutcome,
    ExecutedToolInvocation, MAX_OUTCOME_SUMMARY_LEN, ProposedToolInvocation, QueueOutcome,
    QueuedToolInvocation, ReadOnlySuiteWorker, SanitizedToolCallReceipt, ToolBroker,
    ToolCallStatus, ToolWorkerDispatcher,
};
pub use canonical_args::{
    CanonicalArgsError, CanonicalizedArgs, MAX_CANONICAL_ARGS_BYTES, MAX_SAFE_INPUT_SUMMARY_LEN,
    build_rejected_input_summary, build_safe_input_summary, canonical_json_bytes,
    canonicalize_and_validate_args, canonicalize_value, compute_canonical_args_digest,
    rejected_args_digest,
};
pub use container_backend::{
    ALLOWED_CONTAINER_CLI_ENV_VARS, ContainerCommandRunner, ContainerCommandSpec,
    ContainerProcessOutcome, ContainerSpawnError, ContainerToolWorker, ContainerWorkerBackend,
    ContainerWorkerBackendConfig, DEFAULT_CLEANUP_TIMEOUT_MS, DEFAULT_PROBE_TIMEOUT_MS,
    ProcessContainerCommandRunner, WorkerCalculationLineagePayload, WorkerEnvelopePayload,
    build_container_cleanup_args, build_container_run_args, build_container_worker_env,
    filter_container_cli_env, sanitized_container_cli_env,
};
pub use evidence::{
    CacheStatus, CalculationId, CalculationLineage, ConfidenceInfo, EvidenceEnvelope,
    EvidenceEnvelopeMetadata, EvidenceId, EvidenceSourceKind, EvidenceValidationError,
    EvidenceVisibility, ExecutionMode, MAX_CALCULATION_NAME_LEN, MAX_CONFIDENCE_LABEL_LEN,
    MAX_FORMULA_SUMMARY_LEN, MAX_REDACTED_REASON_LEN, MAX_SOURCE_LOCATOR_LEN, MAX_SOURCE_NAME_LEN,
    MAX_WARNING_LEN, SourceReference, ToolCallId,
};
pub use manifest::{
    MAX_CPU_MILLIS, MAX_DESCRIPTION_LEN, MAX_DISABLE_REASON_LEN, MAX_DISPLAY_NAME_LEN,
    MAX_MEMORY_MIB, MAX_OUTPUT_BYTES, MAX_PIDS, MAX_RUNTIME_SLUG_LEN, MAX_SCHEMA_DEPTH,
    MAX_SCHEMA_SUMMARY_LEN, MAX_TIMEOUT_MS, MIN_CPU_MILLIS, MIN_MEMORY_MIB, MIN_OUTPUT_BYTES,
    MIN_PIDS, MIN_TIMEOUT_MS, ManifestDispatchError, ManifestRegistryError, NetworkEgressPolicy,
    SchemaValidationError, SemanticVersion, ToolEffectClass, ToolManifest, ToolManifestKey,
    ToolManifestRegistry, ToolManifestSpec, ToolManifestStatus, ToolResourceLimits,
    validate_json_against_schema, validate_root_tool_schema,
};
pub use readonly::{
    DEFAULT_DOCUMENT_MAX_RESULTS, DEFAULT_LOCAL_TOOL_DESTINATIONS, DeterministicCalculateTool,
    DeterministicCalculationOperation, DocumentRecord, DocumentRetrieveProvider,
    DocumentRetrieveProviderOutput, DocumentRetrieveQuery, DocumentRetrieveTool,
    INITIAL_READONLY_TOOL_VERSION, InMemoryDocumentProvider, PortfolioInspectProvider,
    PortfolioInspectQuery, PortfolioInspectTool, PortfolioSnapshot, ReadOnlyToolSuite,
    StaticPortfolioProvider, TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE,
    TOOL_ID_PORTFOLIO_INSPECT, ToolExecutionError, ToolHandler, ToolInvocationRequest,
    ToolProviderError, deterministic_calculate_manifest_spec, document_retrieve_manifest_spec,
    portfolio_inspect_manifest_spec, register_initial_readonly_manifests,
};
pub use worker_auth_broker::{
    AuthorizedServiceCall, AuthorizedServiceTransport, CredentialBackedWorkerAuthBroker,
    DEFAULT_WORKER_AUTH_TTL_MS, DenyAllServiceTransport, MAX_WORKER_AUTH_HANDLE_LEN,
    MAX_WORKER_AUTH_TTL_MS, MAX_WORKER_AUTH_USES, MediatedServiceResponse, ServiceTransportFailure,
    ServiceTransportOutput, WORKER_AUTH_HANDLE_PREFIX, WorkerAuthBroker, WorkerAuthError,
    WorkerAuthHandle, WorkerAuthHandleGuard, WorkerAuthLease, WorkerAuthLeaseRequest,
    WorkerAuthOperation, WorkerAuthReceipt, json_contains_secret,
};
pub use worker_isolation::{
    CONTAINER_WORKDIR_PATH, ContainerMountSpec, ContainerRuntimeKind, HostPlatform,
    IsolationCapabilityReport, IsolationError, IsolationUnavailableReason,
    MAX_CONTAINER_IMAGE_REF_LEN, MAX_EXTRA_READ_ONLY_MOUNTS, MAX_WORKER_ARG_BYTES,
    MAX_WORKER_AUTH_HANDLES, MAX_WORKER_ENTRYPOINT_ARGS, MAX_WORKER_ENV_VARS,
    MAX_WORKER_INPUT_BYTES, MountAccess, ResourceLimitKind, ToolAvailabilityTracker,
    ToolIsolationAvailability, WORKER_AUTH_HANDLES_ENV_VAR, WorkerBoxFuture,
    WorkerCancellationToken, WorkerExecutionOutput, WorkerExecutionReceipt, WorkerExecutionSpec,
    WorkerExecutor, WorkerTerminationReason, validate_container_image_ref,
    validate_worker_env_entry,
};
