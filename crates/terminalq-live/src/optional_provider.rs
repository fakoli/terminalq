//! Disabled-by-default BYO-key optional provider boundary and explicit
//! source-licensing metadata (PRD-12 R009 / R010 / D006).
//!
//! Proprietary feeds (exchange-licensed real-time quotes, sell-side consensus,
//! analyst ratings) are strictly opt-in, disabled by default, and configured
//! exclusively via OS-keyring / vault references (`vault_ref`). This module
//! **never** reads ambient `*_API_KEY` environment variables.

#![forbid(unsafe_code)]

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapters::LiveProviderStatus;

/// Maximum length for a `vault_ref` pointer string.
pub const MAX_VAULT_REF_LEN: usize = 256;
/// Maximum length for `attribution_text`.
pub const MAX_ATTRIBUTION_TEXT_LEN: usize = 320;
/// Allowed URI schemes for explicit operator-configured vault references.
pub const ALLOWED_VAULT_SCHEMES: &[&str] = &["keyring://", "keychain://", "vault://"];

/// Source-licensing classification matching PRD-12 R010 and OpenAPI additions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LicenseClass {
    OpenGovernment,
    OpenReference,
    PersonalFreeTier,
    ByoCommercial,
    UserSupplied,
}

impl LicenseClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenGovernment => "open_government",
            Self::OpenReference => "open_reference",
            Self::PersonalFreeTier => "personal_free_tier",
            Self::ByoCommercial => "byo_commercial",
            Self::UserSupplied => "user_supplied",
        }
    }

    pub const fn requires_vault_ref(self) -> bool {
        matches!(self, Self::PersonalFreeTier | Self::ByoCommercial)
    }
}

/// Verbatim licensing and attribution metadata attached to evidence and
/// provider status payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLicensingMetadata {
    pub license_class: LicenseClass,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

impl SourceLicensingMetadata {
    pub fn new(
        license_class: LicenseClass,
        redistribution_allowed: bool,
        attribution_text: impl Into<String>,
    ) -> Self {
        let trimmed: String = attribution_text
            .into()
            .trim()
            .chars()
            .take(MAX_ATTRIBUTION_TEXT_LEN)
            .collect();
        Self {
            license_class,
            redistribution_allowed,
            attribution_text: trimmed,
        }
    }

    pub fn open_government(attribution_text: impl Into<String>) -> Self {
        Self::new(LicenseClass::OpenGovernment, true, attribution_text)
    }

    pub fn open_reference(attribution_text: impl Into<String>) -> Self {
        Self::new(LicenseClass::OpenReference, true, attribution_text)
    }

    pub fn personal_free_tier(attribution_text: impl Into<String>) -> Self {
        Self::new(LicenseClass::PersonalFreeTier, false, attribution_text)
    }

    pub fn byo_commercial(attribution_text: impl Into<String>) -> Self {
        Self::new(LicenseClass::ByoCommercial, false, attribution_text)
    }

    pub fn user_supplied(
        redistribution_allowed: bool,
        attribution_text: impl Into<String>,
    ) -> Self {
        Self::new(
            LicenseClass::UserSupplied,
            redistribution_allowed,
            attribution_text,
        )
    }
}

/// Proprietary dataset categories covered by the optional BYO-key boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionalProviderCategory {
    ExchangeRealtimeQuotes,
    SellSideConsensus,
    AnalystRatings,
    Custom,
}

/// Explicit opt-in configuration for a single optional BYO-key provider.
///
/// Defaults strictly to `enabled: false` and `vault_ref: None`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionalProviderConfig {
    pub provider_id: String,
    pub display_name: String,
    pub category: OptionalProviderCategory,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub vault_ref: Option<String>,
    #[serde(default)]
    pub license_class: LicenseClassOption,
    #[serde(default)]
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

/// Explicit license class wrapper defaulting to `ByoCommercial` (fail-closed
/// `redistribution_allowed: false`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LicenseClassOption(pub LicenseClass);

impl Default for LicenseClassOption {
    fn default() -> Self {
        Self(LicenseClass::ByoCommercial)
    }
}

impl fmt::Debug for OptionalProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OptionalProviderConfig")
            .field("provider_id", &self.provider_id)
            .field("display_name", &self.display_name)
            .field("category", &self.category)
            .field("enabled", &self.enabled)
            .field(
                "vault_ref_configured",
                &self
                    .vault_ref
                    .as_ref()
                    .is_some_and(|v| !v.trim().is_empty()),
            )
            .field("license_class", &self.license_class.0)
            .field("redistribution_allowed", &self.redistribution_allowed)
            .finish()
    }
}

impl OptionalProviderConfig {
    /// Constructs a disabled-by-default BYO-key provider configuration.
    pub fn disabled(
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        category: OptionalProviderCategory,
        attribution_text: impl Into<String>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            display_name: display_name.into(),
            category,
            enabled: false,
            vault_ref: None,
            license_class: LicenseClassOption(LicenseClass::ByoCommercial),
            redistribution_allowed: false,
            attribution_text: attribution_text.into(),
        }
    }

    pub fn licensing(&self) -> SourceLicensingMetadata {
        SourceLicensingMetadata::new(
            self.license_class.0,
            self.redistribution_allowed,
            self.attribution_text.clone(),
        )
    }

    /// Validates that enabling this provider uses a safe, non-secret `vault_ref`
    /// pointer and rejects raw API keys or env-var references.
    pub fn validate(&self) -> Result<(), OptionalProviderError> {
        let id = self.provider_id.as_str();
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            return Err(OptionalProviderError::InvalidProviderId);
        }

        if !self.enabled {
            return Ok(());
        }

        if self.license_class.0.requires_vault_ref() {
            let Some(ref raw_ref) = self.vault_ref else {
                return Err(OptionalProviderError::MissingVaultRef {
                    provider_id: id.to_owned(),
                });
            };
            validate_optional_vault_ref(raw_ref)?;
        } else if let Some(ref raw_ref) = self.vault_ref {
            validate_optional_vault_ref(raw_ref)?;
        }
        Ok(())
    }
}

/// Validates that a `vault_ref` uses an explicit keyring/vault URI scheme and
/// rejects inline secrets, environment-variable shorthands, whitespace, or control chars.
pub fn validate_optional_vault_ref(raw: &str) -> Result<(), OptionalProviderError> {
    if raw.is_empty() {
        return Err(OptionalProviderError::InvalidVaultRef {
            reason: "vault_ref cannot be empty",
        });
    }
    if raw.len() > MAX_VAULT_REF_LEN {
        return Err(OptionalProviderError::InvalidVaultRef {
            reason: "vault_ref exceeds 256 characters",
        });
    }
    if !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(OptionalProviderError::InvalidVaultRef {
            reason: "vault_ref must be printable ASCII without whitespace or control characters",
        });
    }
    if raw.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("env:")) || raw.starts_with('$') {
        return Err(OptionalProviderError::AmbientEnvForbidden);
    }
    let Some(rest) = ALLOWED_VAULT_SCHEMES
        .iter()
        .find_map(|scheme| raw.strip_prefix(scheme))
    else {
        return Err(OptionalProviderError::InvalidVaultRef {
            reason: "vault_ref must start with keyring://, keychain://, or vault://",
        });
    };
    if rest.is_empty() || rest.contains("..") {
        return Err(OptionalProviderError::InvalidVaultRef {
            reason: "vault_ref path must be non-empty and must not contain '..'",
        });
    }
    Ok(())
}

/// Fail-closed errors returned by the optional BYO-key provider boundary.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum OptionalProviderError {
    #[error("optional provider '{provider_id}' is disabled by default")]
    DisabledByDefault { provider_id: String },
    #[error("optional provider id must be 1..=64 lowercase ASCII [a-z0-9_-] characters")]
    InvalidProviderId,
    #[error("optional provider '{provider_id}' requires an explicit vault_ref when enabled")]
    MissingVaultRef { provider_id: String },
    #[error("invalid vault_ref: {reason}")]
    InvalidVaultRef { reason: &'static str },
    #[error("ambient environment variable references are forbidden for optional providers")]
    AmbientEnvForbidden,
    #[error("vault backend unavailable for provider '{provider_id}'")]
    VaultUnavailable { provider_id: String },
    #[error("unsupported optional provider query: {reason}")]
    UnsupportedOperation { reason: &'static str },
}

/// Read-only query sent across the optional provider boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionalProviderQuery {
    pub symbol: String,
    pub category: OptionalProviderCategory,
}

/// Response payload emitted by an explicitly enabled optional provider adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionalProviderPayload {
    pub provider_id: String,
    pub licensing: SourceLicensingMetadata,
    pub as_of_utc: String,
    pub payload_json: serde_json::Value,
}

pub type OptionalProviderFuture<'a> = Pin<
    Box<dyn Future<Output = Result<OptionalProviderPayload, OptionalProviderError>> + Send + 'a>,
>;

/// Object-safe, disabled-by-default boundary for opt-in personal BYO-key
/// commercial/proprietary data feeds.
pub trait OptionalProviderAdapter: Send + Sync {
    fn provider_id(&self) -> &str;
    fn category(&self) -> OptionalProviderCategory;
    fn licensing(&self) -> SourceLicensingMetadata;
    fn is_enabled(&self) -> bool;

    fn status(&self) -> LiveProviderStatus;

    fn fetch<'a>(&'a self, query: &'a OptionalProviderQuery) -> OptionalProviderFuture<'a>;
}

/// Default stub implementation representing any unconfigured/disabled optional
/// BYO-key provider. Always reports `Unconfigured` and fails closed with
/// `DisabledByDefault` without reading environment variables or opening sockets.
#[derive(Debug, Clone)]
pub struct DisabledOptionalProvider {
    config: OptionalProviderConfig,
}

impl DisabledOptionalProvider {
    pub fn new(mut config: OptionalProviderConfig) -> Self {
        config.enabled = false;
        config.vault_ref = None;
        Self { config }
    }

    pub fn exchange_realtime_quotes(
        provider_id: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self::new(OptionalProviderConfig::disabled(
            provider_id,
            name,
            OptionalProviderCategory::ExchangeRealtimeQuotes,
            "BYO commercial exchange-licensed real-time quotes — disabled by default; redistribution prohibited.",
        ))
    }

    pub fn sell_side_consensus(provider_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::new(OptionalProviderConfig::disabled(
            provider_id,
            name,
            OptionalProviderCategory::SellSideConsensus,
            "BYO commercial sell-side consensus — disabled by default; redistribution prohibited.",
        ))
    }

    pub fn analyst_ratings(provider_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::new(OptionalProviderConfig::disabled(
            provider_id,
            name,
            OptionalProviderCategory::AnalystRatings,
            "BYO commercial analyst ratings — disabled by default; redistribution prohibited.",
        ))
    }
}

impl OptionalProviderAdapter for DisabledOptionalProvider {
    fn provider_id(&self) -> &str {
        &self.config.provider_id
    }

    fn category(&self) -> OptionalProviderCategory {
        self.config.category
    }

    fn licensing(&self) -> SourceLicensingMetadata {
        self.config.licensing()
    }

    fn is_enabled(&self) -> bool {
        false
    }

    fn status(&self) -> LiveProviderStatus {
        LiveProviderStatus::Unconfigured
    }

    fn fetch<'a>(&'a self, _query: &'a OptionalProviderQuery) -> OptionalProviderFuture<'a> {
        let provider_id = self.config.provider_id.clone();
        Box::pin(async move { Err(OptionalProviderError::DisabledByDefault { provider_id }) })
    }
}

/// Checks whether a candidate `OptionalProviderConfig` is allowed to activate
/// while refusing ambient environment variable lookups.
pub fn validate_optional_provider_activation(
    config: &OptionalProviderConfig,
) -> Result<SourceLicensingMetadata, OptionalProviderError> {
    config.validate()?;
    if !config.enabled {
        return Err(OptionalProviderError::DisabledByDefault {
            provider_id: config.provider_id.clone(),
        });
    }
    Ok(config.licensing())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disabled_optional_providers_report_unconfigured_and_fail_closed() {
        let adapters: Vec<Box<dyn OptionalProviderAdapter>> = vec![
            Box::new(DisabledOptionalProvider::exchange_realtime_quotes(
                "byo_exch_rt",
                "Exchange RT",
            )),
            Box::new(DisabledOptionalProvider::sell_side_consensus(
                "byo_consensus",
                "Sell-Side Consensus",
            )),
            Box::new(DisabledOptionalProvider::analyst_ratings(
                "byo_ratings",
                "Analyst Ratings",
            )),
        ];

        for adapter in adapters {
            assert!(!adapter.is_enabled());
            assert_eq!(adapter.status(), LiveProviderStatus::Unconfigured);
            let lic = adapter.licensing();
            assert_eq!(lic.license_class, LicenseClass::ByoCommercial);
            assert!(!lic.redistribution_allowed);
            let q = OptionalProviderQuery {
                symbol: "ACME".to_owned(),
                category: adapter.category(),
            };
            assert!(matches!(
                adapter.fetch(&q).await,
                Err(OptionalProviderError::DisabledByDefault { .. })
            ));
        }
    }

    #[test]
    fn vault_ref_validation_allows_explicit_vaults_and_blocks_env_or_raw_keys() {
        assert!(validate_optional_vault_ref("keyring://terminalq/byo_consensus").is_ok());
        assert!(validate_optional_vault_ref("keychain://terminalq/quotes").is_ok());
        assert!(validate_optional_vault_ref("vault://kv/market-data").is_ok());

        for env_ref in ["env:MY_API_KEY", "env://MY_API_KEY", "$MY_API_KEY"] {
            assert_eq!(
                validate_optional_vault_ref(env_ref),
                Err(OptionalProviderError::AmbientEnvForbidden)
            );
        }
        for bad in [
            "",
            "sk-1234567890abcdef",
            "https://example.test/key",
            "keyring://../escape",
            "keyring://bad space",
            " keyring://terminalq/byo",
            "keyring://terminalq/byo\r\n",
            "keyring://terminalq/byo\t",
        ] {
            assert!(
                matches!(
                    validate_optional_vault_ref(bad),
                    Err(OptionalProviderError::InvalidVaultRef { .. })
                ),
                "must reject {bad}"
            );
        }
        let padded_over = format!("{}keyring://terminalq/ok", " ".repeat(MAX_VAULT_REF_LEN));
        assert!(matches!(
            validate_optional_vault_ref(&padded_over),
            Err(OptionalProviderError::InvalidVaultRef { .. })
        ));
    }

    #[test]
    fn provider_id_rejects_surrounding_whitespace_and_control_chars() {
        for bad_id in [" byo_quotes", "byo_quotes\n", "byo quotes", ""] {
            let cfg = OptionalProviderConfig::disabled(
                bad_id,
                "BYO Quotes",
                OptionalProviderCategory::ExchangeRealtimeQuotes,
                "BYO commercial feed",
            );
            assert_eq!(
                cfg.validate(),
                Err(OptionalProviderError::InvalidProviderId)
            );
        }
    }

    #[test]
    fn activation_and_debug_redact_vault_refs_and_enforce_license_serializations() {
        let mut cfg = OptionalProviderConfig::disabled(
            "byo_quotes",
            "BYO Quotes",
            OptionalProviderCategory::ExchangeRealtimeQuotes,
            "BYO commercial feed",
        );
        assert!(matches!(
            validate_optional_provider_activation(&cfg),
            Err(OptionalProviderError::DisabledByDefault { .. })
        ));

        cfg.enabled = true;
        assert!(matches!(
            validate_optional_provider_activation(&cfg),
            Err(OptionalProviderError::MissingVaultRef { .. })
        ));

        cfg.vault_ref = Some("keyring://terminalq/byo_quotes".to_owned());
        let lic = validate_optional_provider_activation(&cfg).expect("valid opt-in config");
        assert_eq!(lic.license_class, LicenseClass::ByoCommercial);
        assert!(!lic.redistribution_allowed);
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("keyring://terminalq/byo_quotes"));
        assert!(dbg.contains("vault_ref_configured: true"));

        assert_eq!(
            serde_json::to_string(&LicenseClass::OpenGovernment).unwrap(),
            "\"open_government\""
        );
        assert_eq!(
            serde_json::to_string(&LicenseClass::OpenReference).unwrap(),
            "\"open_reference\""
        );
        assert_eq!(
            serde_json::to_string(&LicenseClass::PersonalFreeTier).unwrap(),
            "\"personal_free_tier\""
        );
        assert_eq!(
            serde_json::to_string(&LicenseClass::ByoCommercial).unwrap(),
            "\"byo_commercial\""
        );
        assert_eq!(
            serde_json::to_string(&LicenseClass::UserSupplied).unwrap(),
            "\"user_supplied\""
        );
    }
}
