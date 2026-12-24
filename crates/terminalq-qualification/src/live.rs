//! Fail-closed authorization and loopback execution for opt-in live verification.
//!
//! Every authorization dimension is validated before the production adapter can
//! open a socket. The adapter accepts only a concrete loopback destination,
//! sends a fixed no-credential/no-spend request, and exposes only redacted error
//! categories.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

/// Exact opt-in value required to enable the local smoke gate.
pub const LOCAL_SMOKE_OPT_IN: &str = "local-anvil-smoke";
/// Only capability exercised by the per-release local smoke.
pub const LOCAL_ANVIL_CAPABILITY: &str = "local-anvil-adapter";
/// Reviewable name of the authorized loopback destination.
pub const LOCAL_ANVIL_DESTINATION: &str = "local-anvil";
/// Only data scope permitted by the local smoke policy.
pub const LOCAL_TEST_BOOK_SCOPE: &str = "local-test-book";
/// Complete release configuration of capabilities that may require live verification.
///
/// Adding a product capability requires updating this source-controlled inventory;
/// per-run manifests may add entries, but cannot omit any configured entry.
pub const REQUIRED_RELEASE_LIVE_CAPABILITIES: &[&str] = &[
    LOCAL_ANVIL_CAPABILITY,
    "hosted-model",
    "personal-market-data",
];
/// Fixed credential-free endpoint exposed by the local Anvil test-book adapter.
pub const LOCAL_ANVIL_SMOKE_PATH: &str = "/v1/qualification/local-test-book-smoke";

const LOCAL_SMOKE_REQUEST_BODY: &str =
    r#"{"capability":"local-anvil-adapter","data_scope":"local-test-book","cost":"no-paid-spend"}"#;
const MAX_RESPONSE_BYTES: u64 = 16 * 1024;
const MAX_CAPABILITY_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_CAPABILITY_COUNT: usize = 128;
const ADAPTER_TIMEOUT: Duration = Duration::from_secs(2);

/// Stable identifier for a capability in release evidence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Capability(String);

impl Capability {
    /// Creates a capability identifier. The gate accepts only its exact policy value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier used in authorization and evidence.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityManifestDocument {
    schema_version: u32,
    release_id: String,
    inventory_complete: bool,
    live_capabilities: Vec<String>,
}

/// Credential-free reasons an authoritative capability manifest is unusable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityInventoryError {
    Unreadable,
    TooLarge,
    InvalidManifest,
    UnsupportedSchema,
    Incomplete,
    InvalidReleaseId,
    Empty,
    InvalidCapability,
    DuplicateCapability,
    MissingLocalAnvil,
    MissingConfiguredCapability,
}

impl fmt::Display for CapabilityInventoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Unreadable => "release capability manifest is unreadable",
            Self::TooLarge => "release capability manifest exceeds its size limit",
            Self::InvalidManifest => "release capability manifest is invalid",
            Self::UnsupportedSchema => "release capability manifest schema is unsupported",
            Self::Incomplete => "release capability inventory is not marked complete",
            Self::InvalidReleaseId => "release capability manifest has an invalid release id",
            Self::Empty => "release capability inventory is empty",
            Self::InvalidCapability => "release capability inventory has an invalid capability id",
            Self::DuplicateCapability => "release capability inventory has a duplicate capability",
            Self::MissingLocalAnvil => {
                "release capability inventory omits the authorized local Anvil capability"
            }
            Self::MissingConfiguredCapability => {
                "release capability inventory omits a source-controlled required capability"
            }
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for CapabilityInventoryError {}

/// Complete live-capability inventory bound to one release manifest and digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseCapabilityInventory {
    release_id: String,
    manifest_sha256: String,
    capabilities: Vec<Capability>,
}

impl ReleaseCapabilityInventory {
    /// Loads and validates a bounded authoritative release manifest.
    pub fn load(path: &Path) -> Result<Self, CapabilityInventoryError> {
        let file = File::open(path).map_err(|_| CapabilityInventoryError::Unreadable)?;
        let mut bytes = Vec::new();
        file.take(MAX_CAPABILITY_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| CapabilityInventoryError::Unreadable)?;
        if bytes.len() as u64 > MAX_CAPABILITY_MANIFEST_BYTES {
            return Err(CapabilityInventoryError::TooLarge);
        }
        Self::from_manifest_bytes(&bytes)
    }

    /// Validates manifest bytes and binds the resulting inventory to their SHA-256 digest.
    pub fn from_manifest_bytes(bytes: &[u8]) -> Result<Self, CapabilityInventoryError> {
        if bytes.len() as u64 > MAX_CAPABILITY_MANIFEST_BYTES {
            return Err(CapabilityInventoryError::TooLarge);
        }
        let document: CapabilityManifestDocument =
            serde_json::from_slice(bytes).map_err(|_| CapabilityInventoryError::InvalidManifest)?;
        if document.schema_version != 1 {
            return Err(CapabilityInventoryError::UnsupportedSchema);
        }
        if !document.inventory_complete {
            return Err(CapabilityInventoryError::Incomplete);
        }
        if !is_safe_release_identifier(&document.release_id) {
            return Err(CapabilityInventoryError::InvalidReleaseId);
        }
        if document.live_capabilities.is_empty() {
            return Err(CapabilityInventoryError::Empty);
        }
        if document.live_capabilities.len() > MAX_CAPABILITY_COUNT {
            return Err(CapabilityInventoryError::TooLarge);
        }

        let mut capabilities = Vec::with_capacity(document.live_capabilities.len());
        for value in document.live_capabilities {
            if !is_safe_identifier(&value) {
                return Err(CapabilityInventoryError::InvalidCapability);
            }
            let capability = Capability::new(value);
            if capabilities.contains(&capability) {
                return Err(CapabilityInventoryError::DuplicateCapability);
            }
            capabilities.push(capability);
        }
        if !capabilities
            .iter()
            .any(|capability| capability.as_str() == LOCAL_ANVIL_CAPABILITY)
        {
            return Err(CapabilityInventoryError::MissingLocalAnvil);
        }
        if REQUIRED_RELEASE_LIVE_CAPABILITIES.iter().any(|required| {
            !capabilities
                .iter()
                .any(|capability| capability.as_str() == *required)
        }) {
            return Err(CapabilityInventoryError::MissingConfiguredCapability);
        }

        let digest = Sha256::digest(bytes);
        Ok(Self {
            release_id: document.release_id,
            manifest_sha256: format!("{digest:x}"),
            capabilities,
        })
    }

    /// Returns the release identifier bound by the manifest.
    pub fn release_id(&self) -> &str {
        &self.release_id
    }

    /// Returns the digest of the exact authoritative manifest bytes.
    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }
}

fn is_safe_release_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(*byte, b'-' | b'.')
        })
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && !bytes.windows(2).any(|pair| pair == b"..")
}

fn is_safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

/// Stable identifier for the authorized data boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataScope(String);

impl DataScope {
    /// Creates a data-scope identifier. The gate accepts only its exact policy value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier used in authorization and evidence.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Named network destination authorized for a smoke request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDestination {
    name: String,
    address: SocketAddr,
}

impl LiveDestination {
    /// Creates a destination declaration; policy validation happens before adapter access.
    pub fn new(name: impl Into<String>, address: SocketAddr) -> Self {
        Self {
            name: name.into(),
            address,
        }
    }

    /// Returns the reviewable destination name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the concrete address handed to the local adapter.
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

/// Explicit cost boundary attached to a live-verification request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostAuthorization {
    /// Authorizes only an execution path that cannot incur paid spend.
    NoPaidSpend,
    /// Declares a paid budget. The local smoke policy always rejects this variant.
    PaidSpend { maximum_microunits: u64 },
}

/// One of the dimensions that must be explicitly authorized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationField {
    Capability,
    Destination,
    DataScope,
    Cost,
}

impl fmt::Display for AuthorizationField {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = match self {
            Self::Capability => "capability",
            Self::Destination => "destination",
            Self::DataScope => "data scope",
            Self::Cost => "cost",
        };
        formatter.write_str(value)
    }
}

/// Explicit authorization record. Every field starts absent and must be supplied.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveAuthorization {
    capability: Option<Capability>,
    destination: Option<LiveDestination>,
    data_scope: Option<DataScope>,
    cost: Option<CostAuthorization>,
}

impl LiveAuthorization {
    /// Sets the only capability this record authorizes.
    pub fn authorize_capability(mut self, capability: Capability) -> Self {
        self.capability = Some(capability);
        self
    }

    /// Sets the only destination this record authorizes.
    pub fn authorize_destination(mut self, destination: LiveDestination) -> Self {
        self.destination = Some(destination);
        self
    }

    /// Sets the only data scope this record authorizes.
    pub fn authorize_data_scope(mut self, data_scope: DataScope) -> Self {
        self.data_scope = Some(data_scope);
        self
    }

    /// Sets the cost boundary this record authorizes.
    pub fn authorize_cost(mut self, cost: CostAuthorization) -> Self {
        self.cost = Some(cost);
        self
    }
}

/// Bounded request visible to the injected local adapter.
#[derive(Debug)]
pub struct LocalAnvilSmokeRequest<'a> {
    pub capability: &'a Capability,
    pub destination: &'a LiveDestination,
    pub data_scope: &'a DataScope,
    pub cost: CostAuthorization,
}

/// Adapter-reported outcome used to enforce the no-paid-spend invariant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmokeObservation {
    paid_spend_microunits: u64,
}

impl SmokeObservation {
    /// Records paid spend observed by the adapter; zero is required for valid evidence.
    pub const fn new(paid_spend_microunits: u64) -> Self {
        Self {
            paid_spend_microunits,
        }
    }
}

/// Credential-free adapter failure categories safe for release evidence and CLI output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterErrorCategory {
    Connection,
    Transport,
    Protocol,
    Rejected,
    Execution,
}

impl AdapterErrorCategory {
    const fn message(self) -> &'static str {
        match self {
            Self::Connection => "loopback connection failed",
            Self::Transport => "loopback transport failed",
            Self::Protocol => "local smoke protocol failed",
            Self::Rejected => "local Anvil rejected the smoke request",
            Self::Execution => "local Anvil smoke execution failed",
        }
    }
}

/// Local adapter seam. Implementations receive a request only after authorization succeeds.
pub trait LocalAnvilSmokeAdapter {
    type Error;

    /// Maps implementation diagnostics to a credential-free public category.
    fn error_category(error: &Self::Error) -> AdapterErrorCategory;

    fn verify_local_test_book(
        &mut self,
        request: &LocalAnvilSmokeRequest<'_>,
    ) -> Result<SmokeObservation, Self::Error>;
}

/// Evidence emitted by one successful, zero-spend local smoke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSmokeEvidence {
    pub release_id: String,
    pub capability_manifest_sha256: String,
    pub capability: Capability,
    pub destination: LiveDestination,
    pub data_scope: DataScope,
    pub cost: CostAuthorization,
    pub verified_capabilities: Vec<Capability>,
    pub unverified_capabilities: Vec<Capability>,
    pub paid_spend_microunits: u64,
}

/// Fail-closed reasons returned before or after an adapter invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveGateError {
    NotOptedIn,
    MissingAuthorization(AuthorizationField),
    PolicyViolation(&'static str),
    Adapter(AdapterErrorCategory),
    PaidSpendObserved { microunits: u64 },
}

impl fmt::Display for LiveGateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOptedIn => formatter.write_str("live verification is not explicitly opted in"),
            Self::MissingAuthorization(field) => {
                write!(formatter, "missing explicit {field} authorization")
            }
            Self::PolicyViolation(message) => {
                write!(formatter, "live smoke policy refused: {message}")
            }
            Self::Adapter(category) => {
                write!(
                    formatter,
                    "local Anvil smoke failed: {}",
                    category.message()
                )
            }
            Self::PaidSpendObserved { microunits } => write!(
                formatter,
                "local Anvil smoke reported forbidden paid spend: {microunits} microunits"
            ),
        }
    }
}

impl std::error::Error for LiveGateError {}

/// Opt-in gate. Its default state cannot invoke an adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveVerificationGate {
    local_smoke_opted_in: bool,
}

impl LiveVerificationGate {
    /// Enables the gate only for the exact, reviewable local-smoke opt-in value.
    pub fn from_opt_in_value(value: Option<&str>) -> Self {
        Self {
            local_smoke_opted_in: value == Some(LOCAL_SMOKE_OPT_IN),
        }
    }

    /// Validates authorization, invokes the local adapter once, and classifies evidence.
    pub fn run_local_anvil_smoke<A: LocalAnvilSmokeAdapter>(
        &self,
        authorization: &LiveAuthorization,
        release_inventory: &ReleaseCapabilityInventory,
        adapter: &mut A,
    ) -> Result<LiveSmokeEvidence, LiveGateError> {
        if !self.local_smoke_opted_in {
            return Err(LiveGateError::NotOptedIn);
        }

        let capability =
            authorization
                .capability
                .as_ref()
                .ok_or(LiveGateError::MissingAuthorization(
                    AuthorizationField::Capability,
                ))?;
        let destination =
            authorization
                .destination
                .as_ref()
                .ok_or(LiveGateError::MissingAuthorization(
                    AuthorizationField::Destination,
                ))?;
        let data_scope =
            authorization
                .data_scope
                .as_ref()
                .ok_or(LiveGateError::MissingAuthorization(
                    AuthorizationField::DataScope,
                ))?;
        let cost = authorization
            .cost
            .ok_or(LiveGateError::MissingAuthorization(
                AuthorizationField::Cost,
            ))?;

        validate_local_policy(capability, destination, data_scope, cost)?;
        if !release_inventory.capabilities.contains(capability) {
            return Err(LiveGateError::PolicyViolation(
                "the authorized capability is absent from the declared release scope",
            ));
        }

        let request = LocalAnvilSmokeRequest {
            capability,
            destination,
            data_scope,
            cost,
        };
        let observation = adapter
            .verify_local_test_book(&request)
            .map_err(|error| LiveGateError::Adapter(A::error_category(&error)))?;
        if observation.paid_spend_microunits != 0 {
            return Err(LiveGateError::PaidSpendObserved {
                microunits: observation.paid_spend_microunits,
            });
        }

        let unverified_capabilities = release_inventory
            .capabilities
            .iter()
            .filter(|declared| *declared != capability)
            .cloned()
            .collect();

        Ok(LiveSmokeEvidence {
            release_id: release_inventory.release_id.clone(),
            capability_manifest_sha256: release_inventory.manifest_sha256.clone(),
            capability: capability.clone(),
            destination: destination.clone(),
            data_scope: data_scope.clone(),
            cost,
            verified_capabilities: vec![capability.clone()],
            unverified_capabilities,
            paid_spend_microunits: 0,
        })
    }
}

/// Production credential-free HTTP adapter for the loopback Anvil test-book endpoint.
#[derive(Debug, Default)]
pub struct LocalAnvilHttpAdapter;

/// Internal adapter failure carrying only a redacted category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalAnvilHttpAdapterError {
    category: AdapterErrorCategory,
}

impl LocalAnvilHttpAdapterError {
    const fn new(category: AdapterErrorCategory) -> Self {
        Self { category }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalAnvilSmokeResponse {
    capability: String,
    data_scope: String,
    paid_spend_microunits: u64,
}

fn remaining_until(deadline: Instant) -> Result<Duration, LocalAnvilHttpAdapterError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Transport))
}

fn set_remaining_timeouts(
    stream: &TcpStream,
    deadline: Instant,
) -> Result<(), LocalAnvilHttpAdapterError> {
    stream
        .set_read_timeout(Some(remaining_until(deadline)?))
        .map_err(|_| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Transport))?;
    stream
        .set_write_timeout(Some(remaining_until(deadline)?))
        .map_err(|_| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Transport))
}

impl LocalAnvilSmokeAdapter for LocalAnvilHttpAdapter {
    type Error = LocalAnvilHttpAdapterError;

    fn error_category(error: &Self::Error) -> AdapterErrorCategory {
        error.category
    }

    fn verify_local_test_book(
        &mut self,
        request: &LocalAnvilSmokeRequest<'_>,
    ) -> Result<SmokeObservation, Self::Error> {
        if request.capability.as_str() != LOCAL_ANVIL_CAPABILITY
            || request.destination.name() != LOCAL_ANVIL_DESTINATION
            || !request.destination.address().ip().is_loopback()
            || request.destination.address().port() == 0
            || request.data_scope.as_str() != LOCAL_TEST_BOOK_SCOPE
            || request.cost != CostAuthorization::NoPaidSpend
        {
            return Err(LocalAnvilHttpAdapterError::new(
                AdapterErrorCategory::Protocol,
            ));
        }

        let deadline = Instant::now() + ADAPTER_TIMEOUT;
        let address = request.destination.address();
        let mut stream = TcpStream::connect_timeout(&address, remaining_until(deadline)?)
            .map_err(|_| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Connection))?;
        set_remaining_timeouts(&stream, deadline)?;

        let http_request = format!(
            "POST {LOCAL_ANVIL_SMOKE_PATH} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{LOCAL_SMOKE_REQUEST_BODY}",
            LOCAL_SMOKE_REQUEST_BODY.len()
        );
        stream
            .write_all(http_request.as_bytes())
            .and_then(|()| stream.flush())
            .and_then(|()| stream.shutdown(Shutdown::Write))
            .map_err(|_| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Transport))?;

        let mut response = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            stream
                .set_read_timeout(Some(remaining_until(deadline)?))
                .map_err(|_| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Transport))?;
            let read = stream
                .read(&mut chunk)
                .map_err(|_| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Transport))?;
            if read == 0 {
                break;
            }
            response.extend_from_slice(&chunk[..read]);
            if response.len() as u64 > MAX_RESPONSE_BYTES {
                return Err(LocalAnvilHttpAdapterError::new(
                    AdapterErrorCategory::Protocol,
                ));
            }
        }
        let body = parse_http_response(&response)?;
        let parsed: LocalAnvilSmokeResponse = serde_json::from_slice(body)
            .map_err(|_| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Protocol))?;
        if parsed.capability != LOCAL_ANVIL_CAPABILITY || parsed.data_scope != LOCAL_TEST_BOOK_SCOPE
        {
            return Err(LocalAnvilHttpAdapterError::new(
                AdapterErrorCategory::Protocol,
            ));
        }
        Ok(SmokeObservation::new(parsed.paid_spend_microunits))
    }
}

fn parse_http_response(response: &[u8]) -> Result<&[u8], LocalAnvilHttpAdapterError> {
    let header_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Protocol))?;
    let headers = std::str::from_utf8(&response[..header_end])
        .map_err(|_| LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Protocol))?;
    let mut lines = headers.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1));
    if status != Some("200") {
        return Err(LocalAnvilHttpAdapterError::new(
            AdapterErrorCategory::Rejected,
        ));
    }

    let mut content_type_is_json = None;
    let mut content_length = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Err(LocalAnvilHttpAdapterError::new(
                AdapterErrorCategory::Protocol,
            ));
        };
        if name.eq_ignore_ascii_case("content-type") {
            if content_type_is_json.is_some() {
                return Err(LocalAnvilHttpAdapterError::new(
                    AdapterErrorCategory::Protocol,
                ));
            }
            content_type_is_json = Some(
                value
                    .trim()
                    .split(';')
                    .next()
                    .is_some_and(|media_type| media_type == "application/json"),
            );
        } else if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(LocalAnvilHttpAdapterError::new(
                    AdapterErrorCategory::Protocol,
                ));
            }
            content_length =
                Some(value.trim().parse::<usize>().map_err(|_| {
                    LocalAnvilHttpAdapterError::new(AdapterErrorCategory::Protocol)
                })?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(LocalAnvilHttpAdapterError::new(
                AdapterErrorCategory::Protocol,
            ));
        }
    }

    let body = &response[header_end + 4..];
    if content_type_is_json != Some(true) || content_length != Some(body.len()) {
        return Err(LocalAnvilHttpAdapterError::new(
            AdapterErrorCategory::Protocol,
        ));
    }
    Ok(body)
}

/// Runnable release-smoke orchestration using the production loopback adapter.
#[derive(Debug, Default)]
pub struct ReleaseSmokeRunner {
    gate: LiveVerificationGate,
    adapter: LocalAnvilHttpAdapter,
}

impl ReleaseSmokeRunner {
    /// Creates a runner that remains disabled unless the exact opt-in value is supplied.
    pub fn from_opt_in_value(value: Option<&str>) -> Self {
        Self {
            gate: LiveVerificationGate::from_opt_in_value(value),
            adapter: LocalAnvilHttpAdapter,
        }
    }

    /// Runs the authorized local smoke and returns reviewable capability evidence.
    pub fn run(
        &mut self,
        authorization: &LiveAuthorization,
        release_inventory: &ReleaseCapabilityInventory,
    ) -> Result<LiveSmokeEvidence, LiveGateError> {
        self.gate
            .run_local_anvil_smoke(authorization, release_inventory, &mut self.adapter)
    }
}

fn validate_local_policy(
    capability: &Capability,
    destination: &LiveDestination,
    data_scope: &DataScope,
    cost: CostAuthorization,
) -> Result<(), LiveGateError> {
    if capability.as_str() != LOCAL_ANVIL_CAPABILITY {
        return Err(LiveGateError::PolicyViolation(
            "only the local Anvil adapter capability is eligible",
        ));
    }
    if destination.name() != LOCAL_ANVIL_DESTINATION
        || !destination.address().ip().is_loopback()
        || destination.address().port() == 0
    {
        return Err(LiveGateError::PolicyViolation(
            "destination must be the named local Anvil adapter on a concrete loopback port",
        ));
    }
    if data_scope.as_str() != LOCAL_TEST_BOOK_SCOPE {
        return Err(LiveGateError::PolicyViolation(
            "data scope must be the isolated local test book",
        ));
    }
    if cost != CostAuthorization::NoPaidSpend {
        return Err(LiveGateError::PolicyViolation(
            "the local smoke permits no paid spending",
        ));
    }
    Ok(())
}
