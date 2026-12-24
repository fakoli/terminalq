//! Fail-closed authorization for opt-in live verification.
//!
//! This module deliberately contains no network client. The gate validates every
//! authorization dimension before it hands a bounded, no-spend request to an
//! injected local Anvil adapter.

use std::fmt;
use std::net::SocketAddr;

/// Exact opt-in value required to enable the local smoke gate.
pub const LOCAL_SMOKE_OPT_IN: &str = "local-anvil-smoke";
/// Only capability exercised by the per-release local smoke.
pub const LOCAL_ANVIL_CAPABILITY: &str = "local-anvil-adapter";
/// Reviewable name of the authorized loopback destination.
pub const LOCAL_ANVIL_DESTINATION: &str = "local-anvil";
/// Only data scope permitted by the local smoke policy.
pub const LOCAL_TEST_BOOK_SCOPE: &str = "local-test-book";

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

/// Local adapter seam. Implementations receive a request only after authorization succeeds.
pub trait LocalAnvilSmokeAdapter {
    type Error: fmt::Display;

    fn verify_local_test_book(
        &mut self,
        request: &LocalAnvilSmokeRequest<'_>,
    ) -> Result<SmokeObservation, Self::Error>;
}

/// Evidence emitted by one successful, zero-spend local smoke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSmokeEvidence {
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
    Adapter(String),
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
            Self::Adapter(message) => write!(formatter, "local Anvil smoke failed: {message}"),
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
        release_capabilities: &[Capability],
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
        if !release_capabilities.contains(capability) {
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
            .map_err(|error| LiveGateError::Adapter(error.to_string()))?;
        if observation.paid_spend_microunits != 0 {
            return Err(LiveGateError::PaidSpendObserved {
                microunits: observation.paid_spend_microunits,
            });
        }

        let mut unverified_capabilities = Vec::new();
        for declared in release_capabilities {
            if declared != capability && !unverified_capabilities.contains(declared) {
                unverified_capabilities.push(declared.clone());
            }
        }

        Ok(LiveSmokeEvidence {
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
