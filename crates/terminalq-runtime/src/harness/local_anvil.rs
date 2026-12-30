//! Live self-hosted local Anvil router adapter (`LocalAnvilAdapter`) speaking
//! OpenAI-compatible HTTP/1.1 (`GET /v1/models`, `POST /v1/chat/completions`)
//! strictly over loopback `127.0.0.1` via bounded `tokio::net::TcpStream`.
//!
//! Guarantees:
//! - Loopback-only (`127.0.0.1`) validated by [`DestinationGuard`]; zero DNS
//!   lookups, zero HTTP redirect following, zero ambient paid-API env vars.
//! - Native tool execution strictly disabled (`tools: []`, `tool_choice: "none"`,
//!   `parallel_tool_calls: false`, plus fail-closed response rejection of any
//!   `tool_calls` / `function_call`).
//! - Strict JSON-schema structured output (`response_format.type = "json_schema"`)
//!   validated on receipt.
//! - Exact actual model identity recorded and verified against selected model
//!   (zero silent substitution or fallback to synthetic output).
//! - Prompt cancellation propagation closing the underlying `TcpStream`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use terminalq_domain::bot::{BotOutputType, DEFAULT_LOCAL_ENDPOINT_ID, HarnessId, ModelSelection};
use terminalq_domain::bot_run::{BudgetUsage, MAX_RUN_TIME_BUDGET_MS};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant as TokioInstant, sleep_until};

use crate::harness::destination_guard::{
    DestinationGuard, DestinationGuardError, LoopbackEndpoint,
};
use crate::harness::events::{
    AuthorizationDenialReason, HarnessEventKind, HarnessPhase, HarnessTerminalOutcome,
    RunVersionRecord, TerminalOutcomeDetail, event_channel, outcome_channel,
};
use crate::harness::{
    AutonomousCapabilityDisclosure, AutonomousControlMode, BoxFuture, ExecutionRestrictions,
    HarnessAdapter, HarnessCancelToken, HarnessCapabilities, HarnessExecutionHandle,
    HarnessExecutionRequest, HarnessHealth, HarnessHealthStatus, HarnessStartError, HarnessVersion,
    ProcessingDestinationKind, RestrictionVerification, RestrictionViolation, all_output_types,
    cancel_pair, verify_capabilities_against_restrictions,
};

/// Default harness identifier for [`LocalAnvilAdapter`].
pub const DEFAULT_LOCAL_ANVIL_HARNESS_ID: &str = "local_anvil";

/// Default version string for [`LocalAnvilAdapter`].
pub const DEFAULT_LOCAL_ANVIL_HARNESS_VERSION: &str = "1.0.0";

/// Default bounded TCP connect timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Default bounded `/v1/models` health probe timeout.
pub const DEFAULT_HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

/// Default bounded `/v1/chat/completions` request timeout (capped by run budget and 120s max).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Default maximum HTTP response header section size (16 KiB).
pub const DEFAULT_MAX_RESPONSE_HEADER_BYTES: usize = 16 * 1024;

/// Default maximum HTTP response body size (2 MiB).
pub const DEFAULT_MAX_RESPONSE_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Default maximum prompt payload size accepted by `LocalAnvilAdapter` (512 KiB).
pub const DEFAULT_MAX_PROMPT_BYTES: usize = 512 * 1024;

/// Errors returned when constructing [`LocalAnvilAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalAnvilConfigError {
    DestinationGuard(DestinationGuardError),
    InvalidLocalEndpointId { reason: String },
    InvalidTimeout { field: &'static str },
    InvalidBound { field: &'static str },
    InvalidAuthorizationHeader,
}

impl fmt::Display for LocalAnvilConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DestinationGuard(err) => err.fmt(f),
            Self::InvalidLocalEndpointId { reason } => {
                write!(f, "invalid local endpoint id: {reason}")
            }
            Self::InvalidTimeout { field } => {
                write!(
                    f,
                    "local Anvil config timeout {field} must be positive and <= 120s"
                )
            }
            Self::InvalidBound { field } => {
                write!(f, "local Anvil config bound {field} must be positive")
            }
            Self::InvalidAuthorizationHeader => {
                f.write_str("local router authorization header must be non-blank single-line ASCII")
            }
        }
    }
}

impl std::error::Error for LocalAnvilConfigError {}

/// Explicit configuration for [`LocalAnvilAdapter`].
///
/// Never reads ambient environment variables (`OPENAI_API_KEY`, `HTTP_PROXY`, etc.).
#[derive(Clone)]
pub struct LocalAnvilConfig {
    pub endpoint_url: String,
    pub harness_id: HarnessId,
    pub harness_version: HarnessVersion,
    pub local_endpoint_id: String,
    pub allowed_models: Option<Vec<ModelSelection>>,
    pub supported_output_types: BTreeSet<BotOutputType>,
    pub connect_timeout: Duration,
    pub health_timeout: Duration,
    pub request_timeout: Duration,
    pub max_response_header_bytes: usize,
    pub max_response_body_bytes: usize,
    pub max_prompt_bytes: usize,
    pub max_context_tokens: Option<u64>,
    pub local_router_auth_header: Option<String>,
}

impl fmt::Debug for LocalAnvilConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalAnvilConfig")
            .field("endpoint_url", &self.endpoint_url)
            .field("harness_id", &self.harness_id)
            .field("harness_version", &self.harness_version)
            .field("local_endpoint_id", &self.local_endpoint_id)
            .field("allowed_models", &self.allowed_models)
            .field("connect_timeout", &self.connect_timeout)
            .field("health_timeout", &self.health_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("max_response_header_bytes", &self.max_response_header_bytes)
            .field("max_response_body_bytes", &self.max_response_body_bytes)
            .field("max_prompt_bytes", &self.max_prompt_bytes)
            .field("max_context_tokens", &self.max_context_tokens)
            .field(
                "local_router_auth_header",
                &self.local_router_auth_header.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl LocalAnvilConfig {
    /// Creates a default loopback configuration pointing to `http://127.0.0.1:<port>`.
    pub fn loopback(endpoint_url: impl Into<String>) -> Self {
        Self {
            endpoint_url: endpoint_url.into(),
            harness_id: HarnessId::parse(DEFAULT_LOCAL_ANVIL_HARNESS_ID)
                .expect("default local_anvil harness id is valid"),
            harness_version: HarnessVersion::parse(DEFAULT_LOCAL_ANVIL_HARNESS_VERSION)
                .expect("default local_anvil harness version is valid"),
            local_endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
            allowed_models: None,
            supported_output_types: all_output_types(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            health_timeout: DEFAULT_HEALTH_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_response_header_bytes: DEFAULT_MAX_RESPONSE_HEADER_BYTES,
            max_response_body_bytes: DEFAULT_MAX_RESPONSE_BODY_BYTES,
            max_prompt_bytes: DEFAULT_MAX_PROMPT_BYTES,
            max_context_tokens: Some(32_768),
            local_router_auth_header: None,
        }
    }

    pub fn with_harness_id(mut self, harness_id: HarnessId) -> Self {
        self.harness_id = harness_id;
        self
    }

    pub fn with_harness_version(mut self, harness_version: HarnessVersion) -> Self {
        self.harness_version = harness_version;
        self
    }

    pub fn with_local_endpoint_id(mut self, endpoint_id: impl Into<String>) -> Self {
        self.local_endpoint_id = endpoint_id.into();
        self
    }

    pub fn with_allowed_models(mut self, models: Vec<ModelSelection>) -> Self {
        self.allowed_models = Some(models);
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    pub fn with_health_timeout(mut self, timeout: Duration) -> Self {
        self.health_timeout = timeout;
        self
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn with_max_response_body_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_body_bytes = max_bytes;
        self
    }

    pub fn with_local_router_auth_header(mut self, header_value: impl Into<String>) -> Self {
        self.local_router_auth_header = Some(header_value.into());
        self
    }
}

/// Live OpenAI-compatible HTTP adapter for the self-hosted local Anvil router
/// strictly over IPv4 loopback (`127.0.0.1`).
pub struct LocalAnvilAdapter {
    endpoint: LoopbackEndpoint,
    guard: DestinationGuard,
    harness_id: HarnessId,
    harness_version: HarnessVersion,
    local_endpoint_id: String,
    allowed_models: Option<Vec<ModelSelection>>,
    supported_output_types: BTreeSet<BotOutputType>,
    connect_timeout: Duration,
    health_timeout: Duration,
    request_timeout: Duration,
    max_response_header_bytes: usize,
    max_response_body_bytes: usize,
    max_prompt_bytes: usize,
    max_context_tokens: Option<u64>,
    local_router_auth_header: Option<String>,
}

impl fmt::Debug for LocalAnvilAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalAnvilAdapter")
            .field("endpoint", &self.endpoint)
            .field("harness_id", &self.harness_id)
            .field("harness_version", &self.harness_version)
            .field("local_endpoint_id", &self.local_endpoint_id)
            .field("allowed_models", &self.allowed_models)
            .field(
                "local_router_auth_header",
                &self.local_router_auth_header.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl LocalAnvilAdapter {
    /// Constructs a validated `LocalAnvilAdapter`, failing closed if the endpoint
    /// URL is not canonical `http://127.0.0.1:<port>` or bounds are invalid.
    pub fn new(config: LocalAnvilConfig) -> Result<Self, LocalAnvilConfigError> {
        let endpoint = DestinationGuard::validate_loopback_url(&config.endpoint_url)
            .map_err(LocalAnvilConfigError::DestinationGuard)?;

        if config.local_endpoint_id.trim().is_empty()
            || terminalq_domain::bot::ProcessingDestination::local(&config.local_endpoint_id)
                .is_err()
        {
            return Err(LocalAnvilConfigError::InvalidLocalEndpointId {
                reason: format!(
                    "{:?} is not a valid local endpoint id",
                    config.local_endpoint_id
                ),
            });
        }

        let max_budget = Duration::from_millis(MAX_RUN_TIME_BUDGET_MS);
        if config.connect_timeout.is_zero() || config.connect_timeout > max_budget {
            return Err(LocalAnvilConfigError::InvalidTimeout {
                field: "connect_timeout",
            });
        }
        if config.health_timeout.is_zero() || config.health_timeout > max_budget {
            return Err(LocalAnvilConfigError::InvalidTimeout {
                field: "health_timeout",
            });
        }
        if config.request_timeout.is_zero() || config.request_timeout > max_budget {
            return Err(LocalAnvilConfigError::InvalidTimeout {
                field: "request_timeout",
            });
        }
        if config.max_response_header_bytes == 0 {
            return Err(LocalAnvilConfigError::InvalidBound {
                field: "max_response_header_bytes",
            });
        }
        if config.max_response_body_bytes == 0 {
            return Err(LocalAnvilConfigError::InvalidBound {
                field: "max_response_body_bytes",
            });
        }
        if config.max_prompt_bytes == 0 {
            return Err(LocalAnvilConfigError::InvalidBound {
                field: "max_prompt_bytes",
            });
        }
        if config.supported_output_types.is_empty() {
            return Err(LocalAnvilConfigError::InvalidBound {
                field: "supported_output_types",
            });
        }

        let local_router_auth_header = match config.local_router_auth_header {
            Some(auth) => {
                let trimmed = auth.trim();
                if trimmed.is_empty()
                    || !trimmed.is_ascii()
                    || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
                {
                    return Err(LocalAnvilConfigError::InvalidAuthorizationHeader);
                }
                Some(trimmed.to_owned())
            }
            None => None,
        };

        let guard = DestinationGuard::v1_local_only([config.local_endpoint_id.clone()]);

        Ok(Self {
            endpoint,
            guard,
            harness_id: config.harness_id,
            harness_version: config.harness_version,
            local_endpoint_id: config.local_endpoint_id,
            allowed_models: config.allowed_models,
            supported_output_types: config.supported_output_types,
            connect_timeout: config.connect_timeout,
            health_timeout: config.health_timeout,
            request_timeout: config.request_timeout,
            max_response_header_bytes: config.max_response_header_bytes,
            max_response_body_bytes: config.max_response_body_bytes,
            max_prompt_bytes: config.max_prompt_bytes,
            max_context_tokens: config.max_context_tokens,
            local_router_auth_header,
        })
    }

    /// Returns the validated canonical loopback endpoint.
    pub fn endpoint(&self) -> &LoopbackEndpoint {
        &self.endpoint
    }
}

/// Returns the strict closed JSON Schema sent in `response_format.json_schema.schema`
/// and enforced on the parsed model output for each [`BotOutputType`].
///
/// Every object schema follows OpenAI `strict: true` JSON Schema rules:
/// `additionalProperties: false`, every declared property listed in `required`,
/// and optional properties explicitly typed as nullable (`["<type>", "null"]`).
pub fn structured_output_schema(output_type: BotOutputType) -> Value {
    match output_type {
        BotOutputType::Contribution => json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["summary", "observations", "interpretations", "citations"],
            "properties": {
                "summary": { "type": "string" },
                "observations": { "type": ["array", "null"], "items": { "type": "string" } },
                "interpretations": { "type": ["array", "null"], "items": { "type": "string" } },
                "citations": { "type": ["array", "null"], "items": { "type": "string" } }
            }
        }),
        BotOutputType::EvidenceSummary => json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["summary", "citations", "gaps"],
            "properties": {
                "summary": { "type": "string" },
                "citations": { "type": "array", "items": { "type": "string" } },
                "gaps": { "type": ["array", "null"], "items": { "type": "string" } }
            }
        }),
        BotOutputType::Dissent => json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["summary", "counter_evidence", "target_ref"],
            "properties": {
                "summary": { "type": "string" },
                "counter_evidence": { "type": "array", "items": { "type": "string" } },
                "target_ref": { "type": ["string", "null"] }
            }
        }),
        BotOutputType::CalculationReport => json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["summary", "calculations", "citations"],
            "properties": {
                "summary": { "type": "string" },
                "calculations": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["label", "value", "unit"],
                        "properties": {
                            "label": { "type": "string" },
                            "value": { "type": "string" },
                            "unit": { "type": ["string", "null"] }
                        }
                    }
                },
                "citations": { "type": ["array", "null"], "items": { "type": "string" } }
            }
        }),
        BotOutputType::HandoffRequest => json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["summary", "target_role", "question", "citations"],
            "properties": {
                "summary": { "type": "string" },
                "target_role": { "type": "string" },
                "question": { "type": "string" },
                "citations": { "type": ["array", "null"], "items": { "type": "string" } }
            }
        }),
    }
}

impl HarnessAdapter for LocalAnvilAdapter {
    fn id(&self) -> &HarnessId {
        &self.harness_id
    }

    fn version(&self) -> &HarnessVersion {
        &self.harness_version
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_id: self.harness_id.clone(),
            harness_version: self.harness_version.clone(),
            supported_destinations: BTreeSet::from([ProcessingDestinationKind::Local]),
            local_endpoint_ids: self.guard.allowed_local_endpoints().clone(),
            supported_output_types: self.supported_output_types.clone(),
            supports_structured_output: true,
            supports_streaming_events: true,
            supports_cancellation: true,
            max_context_tokens: self.max_context_tokens,
            autonomous_disclosure: AutonomousCapabilityDisclosure {
                native_tool_execution: AutonomousControlMode::DisableableByApplication,
                shell_execution: AutonomousControlMode::Absent,
                direct_network_access: AutonomousControlMode::Absent,
                direct_filesystem_access: AutonomousControlMode::Absent,
            },
        }
    }

    fn verify_restrictions(
        &self,
        restrictions: &ExecutionRestrictions,
    ) -> Result<RestrictionVerification, RestrictionViolation> {
        verify_capabilities_against_restrictions(
            &self.capabilities(),
            restrictions,
            current_epoch_ms(),
            "loopback_only=127.0.0.1;native_tools=disabled(tools=[],tool_choice=none,parallel_tool_calls=false);redirects=blocked;shell=absent;network=absent;fs=absent",
        )
    }

    fn health(&self) -> BoxFuture<'_, HarnessHealth> {
        let endpoint = self.endpoint.clone();
        let harness_id = self.harness_id.clone();
        let harness_version = self.harness_version.clone();
        let local_endpoint_id = self.local_endpoint_id.clone();
        let allowed_models = self.allowed_models.clone();
        let connect_timeout = self.connect_timeout.min(self.health_timeout);
        let health_timeout = self.health_timeout;
        let max_header = self.max_response_header_bytes;
        let max_body = self.max_response_body_bytes;
        let auth_header = self.local_router_auth_header.clone();

        Box::pin(async move {
            let (_cancel_handle, mut cancel_token) = cancel_pair();
            let http_req = HttpRequestSpec {
                method: "GET",
                target: endpoint.request_target("/v1/models"),
                body: None,
                auth_header: auth_header.as_deref(),
            };
            let bounds = HttpBounds {
                connect_timeout,
                total_timeout: health_timeout,
                max_header_bytes: max_header,
                max_body_bytes: max_body,
            };

            let checked_at_epoch_ms = current_epoch_ms();
            match execute_loopback_http(&endpoint, &http_req, bounds, &mut cancel_token).await {
                Ok(resp) if resp.status_code == 200 => {
                    match parse_models_response(
                        &resp.body,
                        &local_endpoint_id,
                        allowed_models.as_deref(),
                    ) {
                        Ok(models) if !models.is_empty() => HarnessHealth {
                            status: HarnessHealthStatus::Healthy,
                            harness_id,
                            harness_version,
                            checked_at_epoch_ms,
                            available_models: models,
                            detail: Some(format!(
                                "loopback router {} ready",
                                endpoint.host_header()
                            )),
                        },
                        Ok(_) => HarnessHealth {
                            status: HarnessHealthStatus::Degraded,
                            harness_id,
                            harness_version,
                            checked_at_epoch_ms,
                            available_models: Vec::new(),
                            detail: Some(
                                "loopback router reported no matching available models".to_owned(),
                            ),
                        },
                        Err(reason) => HarnessHealth {
                            status: HarnessHealthStatus::Unavailable,
                            harness_id,
                            harness_version,
                            checked_at_epoch_ms,
                            available_models: Vec::new(),
                            detail: Some(reason),
                        },
                    }
                }
                Ok(resp) => HarnessHealth {
                    status: HarnessHealthStatus::Unavailable,
                    harness_id,
                    harness_version,
                    checked_at_epoch_ms,
                    available_models: Vec::new(),
                    detail: Some(format!(
                        "loopback router /v1/models returned HTTP {}",
                        resp.status_code
                    )),
                },
                Err(err) => HarnessHealth {
                    status: HarnessHealthStatus::Unavailable,
                    harness_id,
                    harness_version,
                    checked_at_epoch_ms,
                    available_models: Vec::new(),
                    detail: Some(err.summary()),
                },
            }
        })
    }

    fn start(
        &self,
        request: HarnessExecutionRequest,
    ) -> BoxFuture<'_, Result<HarnessExecutionHandle, HarnessStartError>> {
        let requested_harness = request.bot_definition.harness().clone();
        let selected_model = request.bot_definition.model_selection().clone();

        // 1. Refuse silent harness substitution before any network activity.
        if let Err(err) =
            DestinationGuard::verify_no_harness_substitution(&requested_harness, &self.harness_id)
        {
            return Box::pin(
                async move { Err(err.to_start_error(requested_harness, selected_model)) },
            );
        }

        // 2. Enforce destination guard (local-only v1, explicit consent, no paid APIs).
        let authorized_destination = match self.guard.authorize_request(&request) {
            Ok(dest) => dest,
            Err(err) => {
                return Box::pin(async move {
                    Err(err.to_start_error(requested_harness, selected_model))
                });
            }
        };

        // 3. Enforce application restrictions before accepting privileged context or network I/O.
        if let Err(err) = self.verify_restrictions(&request.restrictions) {
            return Box::pin(async move {
                Err(HarnessStartError::AuthorizationDenied {
                    reason: AuthorizationDenialReason::RestrictionVerificationFailed,
                    message: err.to_string(),
                })
            });
        }

        // 4. Reject foreign provider aliases even when `allowed_models` is None.
        if selected_model.provider_alias() != self.local_endpoint_id {
            let expected_alias = self.local_endpoint_id.clone();
            return Box::pin(async move {
                Err(HarnessStartError::UnavailableSelection {
                    requested_harness,
                    requested_model: selected_model.clone(),
                    reason: format!(
                        "selected model provider alias {:?} does not match local Anvil endpoint {:?}",
                        selected_model.provider_alias(),
                        expected_alias
                    ),
                })
            });
        }

        // 5. Enforce allowed model list if configured on this adapter.
        if let Some(allowed) = &self.allowed_models {
            if !allowed.contains(&selected_model) {
                return Box::pin(async move {
                    Err(HarnessStartError::UnavailableSelection {
                        requested_harness,
                        requested_model: selected_model.clone(),
                        reason: format!(
                            "selected model {}:{} is not in local Anvil adapter allowlist",
                            selected_model.provider_alias(),
                            selected_model.model_id()
                        ),
                    })
                });
            }
        }

        // 5. Enforce output type support and prompt bounds.
        if !self
            .supported_output_types
            .contains(&request.expected_output_type)
        {
            return Box::pin(async move {
                Err(HarnessStartError::UnavailableSelection {
                    requested_harness,
                    requested_model: selected_model,
                    reason: format!(
                        "local Anvil adapter does not support output type {}",
                        request.expected_output_type
                    ),
                })
            });
        }

        if request.prompt_payload.len() > self.max_prompt_bytes {
            let len = request.prompt_payload.len();
            let max = self.max_prompt_bytes;
            return Box::pin(async move {
                Err(HarnessStartError::InvalidRequest {
                    reason: format!("prompt payload size {len} exceeds maximum {max} bytes"),
                })
            });
        }

        if request.budget.remaining_tokens() == 0 {
            return Box::pin(async move {
                Err(HarnessStartError::InvalidRequest {
                    reason: "remaining token budget is zero".to_owned(),
                })
            });
        }

        let remaining_tokens = request.budget.remaining_tokens();
        let schema = structured_output_schema(request.expected_output_type);
        let request_json = match build_chat_completions_body(
            selected_model.model_id(),
            request.bot_definition.instructions(),
            &request.prompt_payload,
            request.expected_output_type,
            &schema,
            remaining_tokens,
        ) {
            Ok(body) => body,
            Err(prompt_tokens) => {
                return Box::pin(async move {
                    Err(HarnessStartError::InvalidRequest {
                        reason: format!(
                            "estimated prompt tokens ({prompt_tokens}) consume remaining token budget ({remaining_tokens})"
                        ),
                    })
                });
            }
        };

        let budget_ms = request
            .budget
            .remaining_time_ms()
            .min(self.request_timeout.as_millis() as u64)
            .min(MAX_RUN_TIME_BUDGET_MS);

        let initial_versions = RunVersionRecord::unexecuted(
            self.harness_id.clone(),
            self.harness_version.clone(),
            selected_model.clone(),
            authorized_destination.clone(),
        );

        let (mut event_tx, event_rx) =
            event_channel(request.run_id.clone(), request.execution_generation, 16);
        let (cancel_handle, mut cancel_token) = cancel_pair();
        let (outcome_tx, outcome_rx) = outcome_channel(
            request.run_id.clone(),
            request.execution_generation,
            initial_versions.clone(),
        );

        let endpoint = self.endpoint.clone();
        let harness_id = self.harness_id.clone();
        let harness_version = self.harness_version.clone();
        let connect_timeout = self.connect_timeout;
        let max_header_bytes = self.max_response_header_bytes;
        let max_body_bytes = self.max_response_body_bytes;
        let auth_header = self.local_router_auth_header.clone();

        let run_id = request.run_id.clone();
        let execution_generation = request.execution_generation;
        let expected_output_type = request.expected_output_type;
        let handle_versions = initial_versions.clone();

        tokio::spawn(async move {
            let started_instant = Instant::now();

            // Check immediate cancellation before touching any socket.
            if cancel_token.is_cancelled() {
                let reason = cancel_token
                    .reason()
                    .unwrap_or_else(|| "cancelled".to_owned());
                finish_cancelled(
                    &mut event_tx,
                    outcome_tx,
                    run_id,
                    execution_generation,
                    initial_versions,
                    BudgetUsage {
                        elapsed_ms: elapsed_ms(&started_instant),
                        tokens_used: 0,
                        tool_calls_used: 0,
                    },
                    reason,
                )
                .await;
                return;
            }

            if budget_ms == 0 {
                finish_terminal(
                    &mut event_tx,
                    outcome_tx,
                    run_id,
                    execution_generation,
                    initial_versions,
                    BudgetUsage::default(),
                    TerminalOutcomeDetail::TimedOut { budget_ms: 0 },
                )
                .await;
                return;
            }

            let body_bytes = match serde_json::to_vec(&request_json) {
                Ok(bytes) => bytes,
                Err(err) => {
                    finish_terminal(
                        &mut event_tx,
                        outcome_tx,
                        run_id,
                        execution_generation,
                        initial_versions,
                        BudgetUsage {
                            elapsed_ms: elapsed_ms(&started_instant),
                            tokens_used: 0,
                            tool_calls_used: 0,
                        },
                        TerminalOutcomeDetail::ProviderFailure {
                            code: "request_serialization_failed".to_owned(),
                            message: format!("failed to serialize chat completions request: {err}"),
                            retryable: false,
                        },
                    )
                    .await;
                    return;
                }
            };

            let http_req = HttpRequestSpec {
                method: "POST",
                target: endpoint.request_target("/v1/chat/completions"),
                body: Some(&body_bytes),
                auth_header: auth_header.as_deref(),
            };
            let bounds = HttpBounds {
                connect_timeout: connect_timeout.min(Duration::from_millis(budget_ms)),
                total_timeout: Duration::from_millis(budget_ms),
                max_header_bytes,
                max_body_bytes,
            };

            let response = match execute_loopback_http(
                &endpoint,
                &http_req,
                bounds,
                &mut cancel_token,
            )
            .await
            {
                Ok(resp) => resp,
                Err(HttpError::Cancelled(reason)) => {
                    finish_cancelled(
                        &mut event_tx,
                        outcome_tx,
                        run_id,
                        execution_generation,
                        initial_versions,
                        BudgetUsage {
                            elapsed_ms: elapsed_ms(&started_instant),
                            tokens_used: 0,
                            tool_calls_used: 0,
                        },
                        reason,
                    )
                    .await;
                    return;
                }
                Err(err) => {
                    let detail = match err {
                        HttpError::TimedOut => TerminalOutcomeDetail::TimedOut { budget_ms },
                        HttpError::Guard(guard_err) => {
                            guard_err.to_terminal_detail(harness_id.clone(), selected_model.clone())
                        }
                        HttpError::ConnectionRefused(msg) => {
                            TerminalOutcomeDetail::UnavailableSelection {
                                requested_harness: harness_id.clone(),
                                requested_model: selected_model.clone(),
                                reason: msg,
                            }
                        }
                        other => TerminalOutcomeDetail::ProviderFailure {
                            code: other.code().to_owned(),
                            message: other.summary(),
                            retryable: other.is_retryable(),
                        },
                    };
                    finish_terminal(
                        &mut event_tx,
                        outcome_tx,
                        run_id,
                        execution_generation,
                        initial_versions,
                        BudgetUsage {
                            elapsed_ms: elapsed_ms(&started_instant),
                            tokens_used: 0,
                            tool_calls_used: 0,
                        },
                        detail,
                    )
                    .await;
                    return;
                }
            };

            // Check cancellation once more before finalizing output.
            if cancel_token.is_cancelled() {
                let reason = cancel_token
                    .reason()
                    .unwrap_or_else(|| "cancelled".to_owned());
                let tokens_used = extract_tokens_used_from_body(&response.body);
                finish_cancelled(
                    &mut event_tx,
                    outcome_tx,
                    run_id,
                    execution_generation,
                    initial_versions,
                    BudgetUsage {
                        elapsed_ms: elapsed_ms(&started_instant),
                        tokens_used,
                        tool_calls_used: 0,
                    },
                    reason,
                )
                .await;
                return;
            }

            if response.status_code != 200 {
                let tokens_used = extract_tokens_used_from_body(&response.body);
                let detail = map_http_error_status(
                    response.status_code,
                    &response.body,
                    harness_id.clone(),
                    selected_model.clone(),
                );
                finish_terminal(
                    &mut event_tx,
                    outcome_tx,
                    run_id,
                    execution_generation,
                    initial_versions,
                    BudgetUsage {
                        elapsed_ms: elapsed_ms(&started_instant),
                        tokens_used,
                        tool_calls_used: 0,
                    },
                    detail,
                )
                .await;
                return;
            }

            match parse_and_validate_completion_response(&response.body, &selected_model, &schema) {
                Ok(parsed) => {
                    let completed_versions = RunVersionRecord {
                        selected_harness_id: harness_id.clone(),
                        selected_harness_version: harness_version.clone(),
                        actual_harness_id: Some(harness_id.clone()),
                        actual_harness_version: Some(harness_version.clone()),
                        selected_model: selected_model.clone(),
                        actual_model: Some(parsed.actual_model.clone()),
                        destination: authorized_destination.clone(),
                    };

                    // Emit Started once the upstream router confirms actual_model, followed by
                    // Progress and OutputChunk so lifecycle ordering is always Started -> Progress -> OutputChunk -> Terminal.
                    let _ = event_tx
                        .emit(
                            current_epoch_ms(),
                            HarnessEventKind::Started {
                                selected_harness_version: harness_version.clone(),
                                actual_harness_version: harness_version.clone(),
                                selected_model: selected_model.clone(),
                                actual_model: parsed.actual_model,
                            },
                        )
                        .await;
                    let _ = event_tx
                        .emit(
                            current_epoch_ms(),
                            HarnessEventKind::Progress {
                                phase: HarnessPhase::FormattingOutput,
                                message: format!(
                                    "Validated structured {} payload from local Anvil router.",
                                    expected_output_type
                                ),
                                elapsed_ms: elapsed_ms(&started_instant),
                            },
                        )
                        .await;
                    let _ = event_tx
                        .emit(
                            current_epoch_ms(),
                            HarnessEventKind::OutputChunk {
                                output_type: expected_output_type,
                                chunk_index: 0,
                                summary: format!(
                                    "Validated structured {} response from local Anvil router.",
                                    expected_output_type
                                ),
                            },
                        )
                        .await;

                    finish_terminal(
                        &mut event_tx,
                        outcome_tx,
                        run_id,
                        execution_generation,
                        completed_versions,
                        BudgetUsage {
                            elapsed_ms: elapsed_ms(&started_instant),
                            tokens_used: parsed.tokens_used,
                            tool_calls_used: 0,
                        },
                        TerminalOutcomeDetail::Completed {
                            output_type: expected_output_type,
                            payload: parsed.payload,
                        },
                    )
                    .await;
                }
                Err(err) => {
                    let (detail, tokens_used) = match err {
                        CompletionParseError::Guard { error, tokens_used } => (
                            error.to_terminal_detail(harness_id.clone(), selected_model.clone()),
                            tokens_used,
                        ),
                        CompletionParseError::InvalidOutput {
                            reason,
                            tokens_used,
                        } => (TerminalOutcomeDetail::InvalidOutput { reason }, tokens_used),
                    };
                    finish_terminal(
                        &mut event_tx,
                        outcome_tx,
                        run_id,
                        execution_generation,
                        initial_versions,
                        BudgetUsage {
                            elapsed_ms: elapsed_ms(&started_instant),
                            tokens_used,
                            tool_calls_used: 0,
                        },
                        detail,
                    )
                    .await;
                }
            }
        });

        let handle = HarnessExecutionHandle {
            run_id: request.run_id,
            execution_generation: request.execution_generation,
            versions: handle_versions,
            events: event_rx,
            cancel: cancel_handle,
            outcome: outcome_rx,
        };
        Box::pin(async move { Ok(handle) })
    }
}

async fn finish_terminal(
    event_tx: &mut crate::harness::events::HarnessEventSender,
    outcome_tx: crate::harness::events::HarnessOutcomeSender,
    run_id: terminalq_domain::bot_run::BotRunId,
    execution_generation: terminalq_domain::bot_run::ExecutionGeneration,
    versions: RunVersionRecord,
    usage: BudgetUsage,
    detail: TerminalOutcomeDetail,
) {
    let _ = event_tx
        .emit(
            current_epoch_ms(),
            HarnessEventKind::Terminal {
                outcome_kind: detail.kind(),
            },
        )
        .await;
    let _ = outcome_tx.send(HarnessTerminalOutcome {
        run_id,
        execution_generation,
        versions,
        usage,
        detail,
    });
}

async fn finish_cancelled(
    event_tx: &mut crate::harness::events::HarnessEventSender,
    outcome_tx: crate::harness::events::HarnessOutcomeSender,
    run_id: terminalq_domain::bot_run::BotRunId,
    execution_generation: terminalq_domain::bot_run::ExecutionGeneration,
    versions: RunVersionRecord,
    usage: BudgetUsage,
    reason: String,
) {
    let safe_reason = if crate::harness::events::validate_public_text("reason", &reason).is_ok() {
        reason.clone()
    } else {
        "cancelled".to_owned()
    };
    let _ = event_tx
        .emit(
            current_epoch_ms(),
            HarnessEventKind::CancellationAcknowledged {
                reason: safe_reason,
            },
        )
        .await;
    finish_terminal(
        event_tx,
        outcome_tx,
        run_id,
        execution_generation,
        versions,
        usage,
        TerminalOutcomeDetail::Cancelled { reason },
    )
    .await;
}

fn format_system_prompt(bot_instructions: &str, output_type: BotOutputType) -> String {
    match output_type {
        BotOutputType::Contribution => format!(
            "{bot_instructions}\nAnswer the room message marked triggering. Use earlier turns only for context. \
             Respect the requested length. For a simple price comparison, quote the supplied dated prices, \
             changes, source and caveats directly in a few lines. Use the figures for the requested interval.\n\
             Return strictly valid JSON matching the required schema for {output_type}. \
             Put the complete answer in `summary`. Keep `interpretations` null unless the user asks for analysis. \
             Only populate `observations` and `citations` when citing explicit `ev_*` evidence IDs present in the prompt context. \
             Otherwise set both to null. Native tool calls are disabled."
        ),
        _ => format!(
            "{bot_instructions}\nReturn strictly valid JSON matching the required schema for {output_type}. Native tool calls are disabled."
        ),
    }
}

/// Estimates the conservative prompt token budget consumed by the system and
/// user messages sent to the local Anvil OpenAI-compatible router.
pub fn estimate_chat_prompt_tokens(
    bot_instructions: &str,
    prompt_payload: &str,
    output_type: BotOutputType,
) -> u64 {
    let system_prompt = format_system_prompt(bot_instructions, output_type);
    crate::context::estimate_tokens(&system_prompt)
        .saturating_add(crate::context::estimate_tokens(prompt_payload))
}

fn build_chat_completions_body(
    model_id: &str,
    bot_instructions: &str,
    prompt_payload: &str,
    output_type: BotOutputType,
    schema: &Value,
    remaining_tokens: u64,
) -> Result<Value, u64> {
    let schema_name = format!("terminalq_{}", output_type.as_str());
    let system_prompt = format_system_prompt(bot_instructions, output_type);
    let prompt_tokens = crate::context::estimate_tokens(&system_prompt)
        .saturating_add(crate::context::estimate_tokens(prompt_payload));
    if prompt_tokens >= remaining_tokens {
        return Err(prompt_tokens);
    }
    let max_tokens = remaining_tokens
        .saturating_sub(prompt_tokens)
        .clamp(1, 32_768);
    Ok(json!({
        "model": model_id,
        "stream": false,
        "temperature": 0,
        "max_tokens": max_tokens,
        "tools": [],
        "tool_choice": "none",
        "parallel_tool_calls": false,
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": schema_name,
                "strict": true,
                "schema": schema
            }
        },
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": prompt_payload }
        ]
    }))
}

fn map_http_error_status(
    status_code: u16,
    body: &[u8],
    requested_harness: HarnessId,
    requested_model: ModelSelection,
) -> TerminalOutcomeDetail {
    let upstream_detail = extract_openai_error_summary(body);
    match status_code {
        401 | 403 => TerminalOutcomeDetail::AuthorizationDenied {
            reason: AuthorizationDenialReason::ProcessingPolicyDenied,
            message: format!("local Anvil router denied authorization (HTTP {status_code})"),
        },
        404 | 503 => TerminalOutcomeDetail::UnavailableSelection {
            requested_harness,
            requested_model,
            reason: match upstream_detail {
                Some(detail) => format!("local Anvil router HTTP {status_code}: {detail}"),
                None => format!(
                    "local Anvil router reported selected model unavailable (HTTP {status_code})"
                ),
            },
        },
        400 if is_model_not_found_error(body) => TerminalOutcomeDetail::UnavailableSelection {
            requested_harness,
            requested_model,
            reason: match upstream_detail {
                Some(detail) => format!("local Anvil router HTTP 400 model unavailable: {detail}"),
                None => {
                    "local Anvil router reported unknown or unavailable model (HTTP 400)".to_owned()
                }
            },
        },
        429 | 500 | 502 | 504 => TerminalOutcomeDetail::ProviderFailure {
            code: format!("http_{status_code}"),
            message: match upstream_detail {
                Some(detail) => format!("local Anvil router HTTP {status_code}: {detail}"),
                None => format!("local Anvil router returned transient HTTP {status_code}"),
            },
            retryable: true,
        },
        _ => TerminalOutcomeDetail::ProviderFailure {
            code: format!("http_{status_code}"),
            message: match upstream_detail {
                Some(detail) => format!("local Anvil router HTTP {status_code}: {detail}"),
                None => format!("local Anvil router returned HTTP {status_code}"),
            },
            retryable: false,
        },
    }
}

fn is_model_not_found_error(body: &[u8]) -> bool {
    let Ok(val) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let code = val
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    code == "model_not_found" || code == "unknown_model"
}

fn extract_openai_error_summary(body: &[u8]) -> Option<String> {
    let val = serde_json::from_slice::<Value>(body).ok()?;
    let message = val
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .or_else(|| val.get("detail").and_then(Value::as_str))?;
    let cleaned: String = message
        .chars()
        .filter(|ch| !ch.is_control())
        .take(256)
        .collect();
    if cleaned.trim().is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn parse_models_response(
    body: &[u8],
    provider_alias: &str,
    allowed_models: Option<&[ModelSelection]>,
) -> Result<Vec<ModelSelection>, String> {
    let parsed: Value = serde_json::from_slice(body)
        .map_err(|err| format!("invalid JSON from /v1/models: {err}"))?;
    let data = parsed
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "loopback /v1/models response missing 'data' array".to_owned())?;

    let mut discovered = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in data {
        let Some(model_id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        let model_id = model_id.trim();
        if model_id.is_empty() || !seen.insert(model_id.to_owned()) {
            continue;
        }
        if let Ok(selection) = ModelSelection::new(provider_alias, model_id) {
            if let Some(allowlist) = allowed_models {
                if allowlist.contains(&selection) {
                    discovered.push(selection);
                }
            } else {
                discovered.push(selection);
            }
        }
    }
    Ok(discovered)
}

struct ParsedCompletion {
    actual_model: ModelSelection,
    payload: Value,
    tokens_used: u64,
}

enum CompletionParseError {
    Guard {
        error: DestinationGuardError,
        tokens_used: u64,
    },
    InvalidOutput {
        reason: String,
        tokens_used: u64,
    },
}

fn parse_and_validate_completion_response(
    body: &[u8],
    selected_model: &ModelSelection,
    schema: &Value,
) -> Result<ParsedCompletion, CompletionParseError> {
    let parsed: Value =
        serde_json::from_slice(body).map_err(|err| CompletionParseError::InvalidOutput {
            reason: format!("invalid JSON response: {err}"),
            tokens_used: 0,
        })?;
    let tokens_used = extract_tokens_used(&parsed);

    let returned_model =
        parsed
            .get("model")
            .and_then(Value::as_str)
            .ok_or(CompletionParseError::Guard {
                error: DestinationGuardError::MissingActualModelIdentity,
                tokens_used,
            })?;

    let actual_model =
        DestinationGuard::verify_no_model_substitution(selected_model, returned_model)
            .map_err(|error| CompletionParseError::Guard { error, tokens_used })?;

    let choices = parsed
        .get("choices")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| CompletionParseError::InvalidOutput {
            reason: "chat completion response missing non-empty 'choices' array".to_owned(),
            tokens_used,
        })?;

    let first_choice = &choices[0];
    if let Some(finish_reason) = first_choice.get("finish_reason").and_then(Value::as_str) {
        if matches!(finish_reason, "tool_calls" | "function_call") {
            return Err(CompletionParseError::InvalidOutput {
                reason:
                    "upstream model attempted native tool execution while native tools are disabled"
                        .to_owned(),
                tokens_used,
            });
        }
    }

    let message =
        first_choice
            .get("message")
            .ok_or_else(|| CompletionParseError::InvalidOutput {
                reason: "chat completion choice missing 'message' object".to_owned(),
                tokens_used,
            })?;

    if message
        .get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|calls| !calls.is_empty())
        || message.get("function_call").is_some_and(|fc| !fc.is_null())
    {
        return Err(CompletionParseError::InvalidOutput {
            reason: "upstream response contained native tool_calls/function_call while native tools are disabled"
                .to_owned(),
            tokens_used,
        });
    }

    let content = message
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| CompletionParseError::InvalidOutput {
            reason: "chat completion message missing string 'content'".to_owned(),
            tokens_used,
        })?;

    let payload: Value =
        serde_json::from_str(content).map_err(|err| CompletionParseError::InvalidOutput {
            reason: format!("structured output content is not valid JSON: {err}"),
            tokens_used,
        })?;

    validate_against_schema(&payload, schema).map_err(|reason| {
        CompletionParseError::InvalidOutput {
            reason,
            tokens_used,
        }
    })?;

    Ok(ParsedCompletion {
        actual_model,
        payload,
        tokens_used,
    })
}

fn validate_against_schema(payload: &Value, schema: &Value) -> Result<(), String> {
    let Value::Object(obj) = payload else {
        return Err("structured output must be a JSON object".to_owned());
    };

    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| "internal schema missing properties".to_owned())?;

    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for req in required {
            let Some(field) = req.as_str() else {
                continue;
            };
            let Some(val) = obj.get(field) else {
                return Err(format!(
                    "structured output missing required field {field:?}"
                ));
            };
            let is_nullable = properties.get(field).is_some_and(schema_allows_null);
            if !is_nullable {
                if let Some(s) = val.as_str() {
                    if s.trim().is_empty() {
                        return Err(format!(
                            "structured output required string field {field:?} must not be blank"
                        ));
                    }
                }
            }
        }
    }

    let forbid_additional =
        schema.get("additionalProperties").and_then(Value::as_bool) == Some(false);

    for (key, value) in obj {
        let Some(prop_schema) = properties.get(key) else {
            if forbid_additional {
                return Err(format!(
                    "structured output contains unexpected field {key:?}"
                ));
            }
            continue;
        };
        validate_property_type(key, value, prop_schema)?;
    }

    Ok(())
}

fn schema_allows_null(prop_schema: &Value) -> bool {
    match prop_schema.get("type") {
        Some(Value::String(s)) => s == "null",
        Some(Value::Array(types)) => types.iter().any(|t| t.as_str() == Some("null")),
        _ => false,
    }
}

fn schema_primary_type(prop_schema: &Value) -> &str {
    match prop_schema.get("type") {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Array(types)) => types
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .unwrap_or("null"),
        _ => "any",
    }
}

fn validate_property_type(key: &str, value: &Value, prop_schema: &Value) -> Result<(), String> {
    if value.is_null() {
        if schema_allows_null(prop_schema) {
            return Ok(());
        }
        return Err(format!("structured output field {key:?} must not be null"));
    }
    let expected_type = schema_primary_type(prop_schema);
    match expected_type {
        "string" => {
            if !value.is_string() {
                return Err(format!("structured output field {key:?} must be a string"));
            }
        }
        "object" => {
            if !value.is_object() {
                return Err(format!("structured output field {key:?} must be an object"));
            }
            if prop_schema.get("properties").is_some() {
                validate_against_schema(value, prop_schema)?;
            }
        }
        "array" => {
            let Some(items) = value.as_array() else {
                return Err(format!("structured output field {key:?} must be an array"));
            };
            if let Some(item_schema) = prop_schema.get("items") {
                for (idx, item) in items.iter().enumerate() {
                    let item_key = format!("{key}[{idx}]");
                    validate_property_type(&item_key, item, item_schema)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn extract_tokens_used(parsed: &Value) -> u64 {
    let Some(usage) = parsed.get("usage") else {
        return 0;
    };
    if let Some(total) = usage.get("total_tokens").and_then(Value::as_u64) {
        return total.min(i64::MAX as u64);
    }
    let prompt = usage
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    prompt.saturating_add(completion).min(i64::MAX as u64)
}

fn extract_tokens_used_from_body(body: &[u8]) -> u64 {
    serde_json::from_slice::<Value>(body)
        .map(|parsed| extract_tokens_used(&parsed))
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Bounded HTTP/1.1 client over tokio::net::TcpStream (zero external HTTP crates)
// ---------------------------------------------------------------------------

struct HttpRequestSpec<'a> {
    method: &'static str,
    target: String,
    body: Option<&'a [u8]>,
    auth_header: Option<&'a str>,
}

#[derive(Clone, Copy)]
struct HttpBounds {
    connect_timeout: Duration,
    total_timeout: Duration,
    max_header_bytes: usize,
    max_body_bytes: usize,
}

struct HttpResponse {
    status_code: u16,
    body: Vec<u8>,
}

enum HttpError {
    Cancelled(String),
    TimedOut,
    Guard(DestinationGuardError),
    ConnectionRefused(String),
    Io(String),
    Protocol(String),
    BodyTooLarge { max_bytes: usize },
    HeadersTooLarge { max_bytes: usize },
}

impl HttpError {
    fn code(&self) -> &'static str {
        match self {
            Self::Cancelled(_) => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Guard(_) => "destination_guard_rejected",
            Self::ConnectionRefused(_) => "connection_refused",
            Self::Io(_) => "transport_io_error",
            Self::Protocol(_) => "http_protocol_error",
            Self::BodyTooLarge { .. } => "response_body_too_large",
            Self::HeadersTooLarge { .. } => "response_headers_too_large",
        }
    }

    fn summary(&self) -> String {
        match self {
            Self::Cancelled(reason) => format!("cancelled: {reason}"),
            Self::TimedOut => "loopback HTTP request timed out".to_owned(),
            Self::Guard(err) => err.to_string(),
            Self::ConnectionRefused(msg) => msg.clone(),
            Self::Io(msg) => msg.clone(),
            Self::Protocol(msg) => msg.clone(),
            Self::BodyTooLarge { max_bytes } => {
                format!("HTTP response body exceeded limit of {max_bytes} bytes")
            }
            Self::HeadersTooLarge { max_bytes } => {
                format!("HTTP response headers exceeded limit of {max_bytes} bytes")
            }
        }
    }

    fn is_retryable(&self) -> bool {
        matches!(self, Self::Io(_) | Self::ConnectionRefused(_))
    }
}

async fn execute_loopback_http(
    endpoint: &LoopbackEndpoint,
    req: &HttpRequestSpec<'_>,
    bounds: HttpBounds,
    cancel_token: &mut HarnessCancelToken,
) -> Result<HttpResponse, HttpError> {
    if cancel_token.is_cancelled() {
        return Err(HttpError::Cancelled(
            cancel_token
                .reason()
                .unwrap_or_else(|| "cancelled".to_owned()),
        ));
    }

    let now = TokioInstant::now();
    let total_deadline = now + bounds.total_timeout;
    let connect_deadline = (now + bounds.connect_timeout).min(total_deadline);
    let socket_addr = SocketAddr::V4(endpoint.socket_addr());

    let mut stream = tokio::select! {
        biased;
        reason = cancel_token.cancelled() => return Err(HttpError::Cancelled(reason)),
        () = sleep_until(connect_deadline) => return Err(HttpError::TimedOut),
        res = TcpStream::connect(socket_addr) => match res {
            Ok(stream) => stream,
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
                return Err(HttpError::ConnectionRefused(format!(
                    "local Anvil router at {} refused connection",
                    endpoint.host_header()
                )));
            }
            Err(err) => return Err(HttpError::Io(format!("loopback connect failed: {err}"))),
        },
    };

    // Defense-in-depth: confirm connected peer address is canonical 127.0.0.1.
    let peer_addr = stream
        .peer_addr()
        .map_err(|err| HttpError::Io(format!("failed to read peer address: {err}")))?;
    DestinationGuard::validate_socket_addr(peer_addr).map_err(HttpError::Guard)?;

    // Build bounded HTTP/1.1 request with Connection: close.
    let mut wire = Vec::with_capacity(256 + req.body.map_or(0, |b| b.len()));
    wire.extend_from_slice(req.method.as_bytes());
    wire.push(b' ');
    wire.extend_from_slice(req.target.as_bytes());
    wire.extend_from_slice(b" HTTP/1.1\r\n");
    wire.extend_from_slice(b"Host: ");
    wire.extend_from_slice(endpoint.host_header().as_bytes());
    wire.extend_from_slice(b"\r\nAccept: application/json\r\nConnection: close\r\n");
    if let Some(auth) = req.auth_header {
        wire.extend_from_slice(b"Authorization: ");
        wire.extend_from_slice(auth.as_bytes());
        wire.extend_from_slice(b"\r\n");
    }
    if let Some(body) = req.body {
        wire.extend_from_slice(b"Content-Type: application/json\r\nContent-Length: ");
        wire.extend_from_slice(body.len().to_string().as_bytes());
        wire.extend_from_slice(b"\r\n\r\n");
        wire.extend_from_slice(body);
    } else {
        wire.extend_from_slice(b"\r\n");
    }

    write_all_bounded(&mut stream, &wire, total_deadline, cancel_token).await?;
    flush_bounded(&mut stream, total_deadline, cancel_token).await?;

    // Read response headers up to \r\n\r\n within max_header_bytes.
    let (header_bytes, leftover) = read_headers_bounded(
        &mut stream,
        bounds.max_header_bytes,
        total_deadline,
        cancel_token,
    )
    .await?;

    let (status_code, headers) = parse_response_headers(&header_bytes)?;

    // Fail-closed redirect blocking (never follows 3xx).
    DestinationGuard::reject_redirect(status_code, headers.get("location").map(String::as_str))
        .map_err(HttpError::Guard)?;

    let body = read_body_bounded(
        &mut stream,
        leftover,
        &headers,
        bounds.max_body_bytes,
        bounds.max_header_bytes,
        total_deadline,
        cancel_token,
    )
    .await?;

    Ok(HttpResponse { status_code, body })
}

async fn write_all_bounded(
    stream: &mut TcpStream,
    buf: &[u8],
    deadline: TokioInstant,
    cancel_token: &mut HarnessCancelToken,
) -> Result<(), HttpError> {
    tokio::select! {
        biased;
        reason = cancel_token.cancelled() => Err(HttpError::Cancelled(reason)),
        () = sleep_until(deadline) => Err(HttpError::TimedOut),
        res = stream.write_all(buf) => res.map_err(|err| HttpError::Io(format!("loopback write failed: {err}"))),
    }
}

async fn flush_bounded(
    stream: &mut TcpStream,
    deadline: TokioInstant,
    cancel_token: &mut HarnessCancelToken,
) -> Result<(), HttpError> {
    tokio::select! {
        biased;
        reason = cancel_token.cancelled() => Err(HttpError::Cancelled(reason)),
        () = sleep_until(deadline) => Err(HttpError::TimedOut),
        res = stream.flush() => res.map_err(|err| HttpError::Io(format!("loopback flush failed: {err}"))),
    }
}

async fn read_chunk_bounded(
    stream: &mut TcpStream,
    buf: &mut [u8],
    deadline: TokioInstant,
    cancel_token: &mut HarnessCancelToken,
) -> Result<usize, HttpError> {
    tokio::select! {
        biased;
        reason = cancel_token.cancelled() => Err(HttpError::Cancelled(reason)),
        () = sleep_until(deadline) => Err(HttpError::TimedOut),
        res = stream.read(buf) => res.map_err(|err| HttpError::Io(format!("loopback read failed: {err}"))),
    }
}

async fn read_headers_bounded(
    stream: &mut TcpStream,
    max_header_bytes: usize,
    deadline: TokioInstant,
    cancel_token: &mut HarnessCancelToken,
) -> Result<(Vec<u8>, Vec<u8>), HttpError> {
    let mut raw = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    loop {
        if raw.len() >= max_header_bytes {
            return Err(HttpError::HeadersTooLarge {
                max_bytes: max_header_bytes,
            });
        }
        let n = read_chunk_bounded(stream, &mut tmp, deadline, cancel_token).await?;
        if n == 0 {
            return Err(HttpError::Protocol(
                "connection closed before HTTP response headers completed".to_owned(),
            ));
        }
        let new_len = raw.len().saturating_add(n);
        raw.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&raw) {
            if pos > max_header_bytes {
                return Err(HttpError::HeadersTooLarge {
                    max_bytes: max_header_bytes,
                });
            }
            let leftover = raw.split_off(pos + 4);
            raw.truncate(pos);
            return Ok((raw, leftover));
        }
        if new_len > max_header_bytes {
            return Err(HttpError::HeadersTooLarge {
                max_bytes: max_header_bytes,
            });
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_response_headers(raw: &[u8]) -> Result<(u16, BTreeMap<String, String>), HttpError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| HttpError::Protocol("HTTP response headers are not valid UTF-8".to_owned()))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| HttpError::Protocol("empty HTTP response status line".to_owned()))?;
    if status_line.bytes().any(|b| matches!(b, b'\r' | b'\n')) {
        return Err(HttpError::Protocol(
            "bare CR/LF forbidden in HTTP status line".to_owned(),
        ));
    }

    let mut parts = status_line.splitn(3, ' ');
    let version = parts
        .next()
        .ok_or_else(|| HttpError::Protocol("missing HTTP version".to_owned()))?;
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(HttpError::Protocol(format!(
            "unsupported HTTP response version {version:?}"
        )));
    }
    let code_str = parts
        .next()
        .ok_or_else(|| HttpError::Protocol("missing HTTP status code".to_owned()))?;
    if code_str.len() != 3 || !code_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HttpError::Protocol(format!(
            "malformed HTTP status code {code_str:?}"
        )));
    }
    let status_code: u16 = code_str
        .parse()
        .map_err(|_| HttpError::Protocol("invalid HTTP status code".to_owned()))?;
    if !(100..=599).contains(&status_code) {
        return Err(HttpError::Protocol(format!(
            "HTTP status code {status_code} out of valid 100..=599 range"
        )));
    }

    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    let mut seen_content_length = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if line.bytes().any(|b| matches!(b, b'\r' | b'\n')) {
            return Err(HttpError::Protocol(
                "bare CR/LF forbidden in HTTP response header".to_owned(),
            ));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpError::Protocol(
                "malformed HTTP response header line".to_owned(),
            ));
        };
        // Reject obs-whitespace before ':' per RFC 9112 section 5.1.
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(HttpError::Protocol(
                "malformed HTTP response header name".to_owned(),
            ));
        }
        let key = name.to_ascii_lowercase();
        let val = value.trim().to_owned();
        if key == "content-length" {
            if seen_content_length {
                return Err(HttpError::Protocol(
                    "duplicate Content-Length header rejected".to_owned(),
                ));
            }
            seen_content_length = true;
        }
        if key == "transfer-encoding" {
            if let Some(existing) = headers.get_mut(&key) {
                existing.push(',');
                existing.push_str(&val);
                continue;
            }
        }
        headers.insert(key, val);
    }

    if headers.contains_key("transfer-encoding") && headers.contains_key("content-length") {
        return Err(HttpError::Protocol(
            "conflicting Transfer-Encoding and Content-Length headers rejected".to_owned(),
        ));
    }

    Ok((status_code, headers))
}

async fn read_body_bounded(
    stream: &mut TcpStream,
    leftover: Vec<u8>,
    headers: &BTreeMap<String, String>,
    max_body_bytes: usize,
    max_trailer_bytes: usize,
    deadline: TokioInstant,
    cancel_token: &mut HarnessCancelToken,
) -> Result<Vec<u8>, HttpError> {
    if let Some(te) = headers.get("transfer-encoding") {
        let lower = te.to_ascii_lowercase();
        if lower.split(',').map(str::trim).eq(["chunked"]) {
            return read_chunked_body_bounded(
                stream,
                leftover,
                max_body_bytes,
                max_trailer_bytes,
                deadline,
                cancel_token,
            )
            .await;
        }
        return Err(HttpError::Protocol(format!(
            "unsupported Transfer-Encoding {te:?}"
        )));
    }

    if let Some(cl_raw) = headers.get("content-length") {
        if cl_raw.is_empty() || !cl_raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(HttpError::Protocol(
                "invalid Content-Length header".to_owned(),
            ));
        }
        let content_length: usize = cl_raw
            .parse()
            .map_err(|_| HttpError::Protocol("Content-Length overflow".to_owned()))?;
        if content_length > max_body_bytes {
            return Err(HttpError::BodyTooLarge {
                max_bytes: max_body_bytes,
            });
        }
        if leftover.len() > content_length {
            // Trim any unexpected trailing bytes only if exact length already met? Fail closed instead.
            return Err(HttpError::Protocol(
                "HTTP response body exceeded declared Content-Length".to_owned(),
            ));
        }
        let mut body = Vec::with_capacity(content_length.min(64 * 1024));
        body.extend_from_slice(&leftover);
        let mut tmp = [0u8; 4096];
        while body.len() < content_length {
            let remaining = content_length - body.len();
            let to_read = remaining.min(tmp.len());
            let n = read_chunk_bounded(stream, &mut tmp[..to_read], deadline, cancel_token).await?;
            if n == 0 {
                return Err(HttpError::Protocol(
                    "incomplete HTTP response body before Content-Length reached".to_owned(),
                ));
            }
            body.extend_from_slice(&tmp[..n]);
        }
        return Ok(body);
    }

    // Connection: close without Content-Length: read until EOF with strict cap.
    if leftover.len() > max_body_bytes {
        return Err(HttpError::BodyTooLarge {
            max_bytes: max_body_bytes,
        });
    }
    let mut body = leftover;
    let mut tmp = [0u8; 4096];
    loop {
        let n = read_chunk_bounded(stream, &mut tmp, deadline, cancel_token).await?;
        if n == 0 {
            return Ok(body);
        }
        if body.len().saturating_add(n) > max_body_bytes {
            return Err(HttpError::BodyTooLarge {
                max_bytes: max_body_bytes,
            });
        }
        body.extend_from_slice(&tmp[..n]);
    }
}

async fn read_chunked_body_bounded(
    stream: &mut TcpStream,
    mut buf: Vec<u8>,
    max_body_bytes: usize,
    max_trailer_bytes: usize,
    deadline: TokioInstant,
    cancel_token: &mut HarnessCancelToken,
) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    let mut cursor = 0usize;

    loop {
        let line_end =
            read_crlf_line_bounded(stream, &mut buf, cursor, 1024, deadline, cancel_token).await?;
        let size_line = std::str::from_utf8(&buf[cursor..line_end])
            .map_err(|_| HttpError::Protocol("invalid UTF-8 in chunked size line".to_owned()))?;
        if size_line.chars().any(char::is_control) {
            return Err(HttpError::Protocol(
                "control characters forbidden in chunked size line".to_owned(),
            ));
        }
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty() || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(HttpError::Protocol(format!(
                "malformed chunked size {hex_part:?}"
            )));
        }
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| HttpError::Protocol("chunked size overflow".to_owned()))?;
        cursor = line_end + 2;

        if chunk_size == 0 {
            // Consume trailer section up to empty CRLF line within max_trailer_bytes.
            let mut trailer_consumed = 0usize;
            loop {
                let trailer_end = read_crlf_line_bounded(
                    stream,
                    &mut buf,
                    cursor,
                    max_trailer_bytes.saturating_sub(trailer_consumed).max(2),
                    deadline,
                    cancel_token,
                )
                .await?;
                let line_len = trailer_end - cursor;
                cursor = trailer_end + 2;
                if line_len == 0 {
                    break;
                }
                trailer_consumed = trailer_consumed.saturating_add(line_len + 2);
                if trailer_consumed > max_trailer_bytes {
                    return Err(HttpError::HeadersTooLarge {
                        max_bytes: max_trailer_bytes,
                    });
                }
            }
            return Ok(out);
        }

        if out.len().saturating_add(chunk_size) > max_body_bytes {
            return Err(HttpError::BodyTooLarge {
                max_bytes: max_body_bytes,
            });
        }

        let needed = chunk_size
            .checked_add(2)
            .ok_or_else(|| HttpError::Protocol("chunked framing overflow".to_owned()))?;
        ensure_available(stream, &mut buf, cursor, needed, deadline, cancel_token).await?;

        out.extend_from_slice(&buf[cursor..cursor + chunk_size]);
        if &buf[cursor + chunk_size..cursor + chunk_size + 2] != b"\r\n" {
            return Err(HttpError::Protocol(
                "missing CRLF terminator after HTTP chunk".to_owned(),
            ));
        }
        cursor += needed;

        // Compact buffer periodically to keep memory bounded.
        if cursor >= 4096 {
            buf.drain(..cursor);
            cursor = 0;
        }
    }
}

async fn read_crlf_line_bounded(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    start: usize,
    max_line_bytes: usize,
    deadline: TokioInstant,
    cancel_token: &mut HarnessCancelToken,
) -> Result<usize, HttpError> {
    let mut tmp = [0u8; 1024];
    loop {
        if let Some(rel) = buf[start..].windows(2).position(|w| w == b"\r\n") {
            if rel > max_line_bytes {
                return Err(HttpError::Protocol("HTTP chunk line too long".to_owned()));
            }
            return Ok(start + rel);
        }
        if buf.len().saturating_sub(start) > max_line_bytes {
            return Err(HttpError::Protocol("HTTP chunk line too long".to_owned()));
        }
        let n = read_chunk_bounded(stream, &mut tmp, deadline, cancel_token).await?;
        if n == 0 {
            return Err(HttpError::Protocol(
                "unexpected EOF while reading chunked HTTP body".to_owned(),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

async fn ensure_available(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    start: usize,
    needed: usize,
    deadline: TokioInstant,
    cancel_token: &mut HarnessCancelToken,
) -> Result<(), HttpError> {
    let mut tmp = [0u8; 4096];
    while buf.len().saturating_sub(start) < needed {
        let missing = needed - buf.len().saturating_sub(start);
        let to_read = missing.min(tmp.len());
        let n = read_chunk_bounded(stream, &mut tmp[..to_read], deadline, cancel_token).await?;
        if n == 0 {
            return Err(HttpError::Protocol(
                "unexpected EOF while reading chunked HTTP payload".to_owned(),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(())
}

fn current_epoch_ms() -> u64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1);
    ms.clamp(1, i64::MAX as u64)
}

fn elapsed_ms(started: &Instant) -> u64 {
    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}
