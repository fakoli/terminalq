//! Versioned operator-approved `ToolManifest` registry, uniform
//! `EvidenceEnvelope` provenance types and initial read-only tool suite
//! (`document_retrieve`, `portfolio_inspect`, `deterministic_calculate`).

pub mod evidence;
pub mod manifest;
pub mod readonly;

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
