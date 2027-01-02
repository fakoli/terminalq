//! Optional disabled-by-default BEA and EIA macro adapters (PRD-12 R006 / R009).
//!
//! Both BEA (`apps.bea.gov`) and EIA (`api.eia.gov`) require API keys. Per
//! PRD-12 owner policy:
//! - Both adapters default to disabled (`LiveProviderStatus::Unconfigured`,
//!   diagnostic status `"disabled_unconfigured"`) and perform **zero outbound
//!   HTTP requests**.
//! - Ambient `*_API_KEY` environment variables are **never** read or trusted.
//! - Enabling either adapter requires an explicit non-secret `vault_ref`
//!   (`keyring://`, `keychain://`, or `vault://`) validated via
//!   [`validate_optional_vault_ref`].

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

use crate::adapters::LiveProviderStatus;
use crate::optional_provider::{
    LicenseClass, LicenseClassOption, OptionalProviderAdapter, OptionalProviderCategory,
    OptionalProviderConfig, OptionalProviderError, OptionalProviderFuture, OptionalProviderQuery,
    SourceLicensingMetadata,
};

/// Canonical BEA provider identifier.
pub const BEA_PROVIDER_ID: &str = "bea";
/// Canonical EIA provider identifier.
pub const EIA_PROVIDER_ID: &str = "eia";
/// Stable diagnostic status string emitted when BEA/EIA keys are absent.
pub const DISABLED_UNCONFIGURED_STATUS: &str = "disabled_unconfigured";
/// Verbatim BEA attribution notice.
pub const BEA_ATTRIBUTION_TEXT: &str = "U.S. Bureau of Economic Analysis (BEA.gov, public domain)";
/// Verbatim EIA attribution notice.
pub const EIA_ATTRIBUTION_TEXT: &str =
    "U.S. Energy Information Administration (EIA.gov, public domain)";

/// Readiness snapshot emitted by [`BeaAdapter`] and [`EiaAdapter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroExtraStatus {
    pub provider_id: String,
    pub status: LiveProviderStatus,
    pub diagnostic_status: String,
    pub enabled: bool,
    pub licensing: SourceLicensingMetadata,
}

/// Optional BEA macro adapter — disabled by default unless explicitly configured
/// with a validated `vault_ref` (never reads ambient env vars).
#[derive(Debug, Clone)]
pub struct BeaAdapter {
    config: OptionalProviderConfig,
}

impl BeaAdapter {
    /// Constructs a disabled-by-default BEA adapter (`disabled_unconfigured`).
    pub fn unconfigured() -> Self {
        Self {
            config: OptionalProviderConfig {
                provider_id: BEA_PROVIDER_ID.to_owned(),
                display_name: "U.S. Bureau of Economic Analysis".to_owned(),
                category: OptionalProviderCategory::Custom,
                enabled: false,
                vault_ref: None,
                license_class: LicenseClassOption(LicenseClass::OpenGovernment),
                redistribution_allowed: true,
                attribution_text: BEA_ATTRIBUTION_TEXT.to_owned(),
            },
        }
    }

    /// Validates an explicit operator configuration. Fails closed if `enabled`
    /// is true without a valid `keyring://` / `keychain://` / `vault://` ref.
    pub fn from_config(config: OptionalProviderConfig) -> Result<Self, OptionalProviderError> {
        if config.provider_id != BEA_PROVIDER_ID {
            return Err(OptionalProviderError::InvalidProviderId);
        }
        require_vault_ref_when_enabled(&config)?;
        Ok(Self { config })
    }

    /// Returns the credential-free readiness snapshot for BEA.
    pub fn status_snapshot(&self) -> MacroExtraStatus {
        build_status_snapshot(&self.config)
    }
}

impl OptionalProviderAdapter for BeaAdapter {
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
        self.config.enabled && self.config.vault_ref.is_some()
    }

    fn status(&self) -> LiveProviderStatus {
        if self.is_enabled() {
            LiveProviderStatus::Unavailable
        } else {
            LiveProviderStatus::Unconfigured
        }
    }

    fn fetch<'a>(&'a self, _query: &'a OptionalProviderQuery) -> OptionalProviderFuture<'a> {
        let provider_id = self.config.provider_id.clone();
        let enabled = self.is_enabled();
        Box::pin(async move {
            if !enabled {
                return Err(OptionalProviderError::DisabledByDefault { provider_id });
            }
            Err(OptionalProviderError::VaultUnavailable { provider_id })
        })
    }
}

/// Optional EIA energy macro adapter — disabled by default unless explicitly
/// configured with a validated `vault_ref` (never reads ambient env vars).
#[derive(Debug, Clone)]
pub struct EiaAdapter {
    config: OptionalProviderConfig,
}

impl EiaAdapter {
    /// Constructs a disabled-by-default EIA adapter (`disabled_unconfigured`).
    pub fn unconfigured() -> Self {
        Self {
            config: OptionalProviderConfig {
                provider_id: EIA_PROVIDER_ID.to_owned(),
                display_name: "U.S. Energy Information Administration".to_owned(),
                category: OptionalProviderCategory::Custom,
                enabled: false,
                vault_ref: None,
                license_class: LicenseClassOption(LicenseClass::OpenGovernment),
                redistribution_allowed: true,
                attribution_text: EIA_ATTRIBUTION_TEXT.to_owned(),
            },
        }
    }

    /// Validates an explicit operator configuration. Fails closed if `enabled`
    /// is true without a valid `keyring://` / `keychain://` / `vault://` ref.
    pub fn from_config(config: OptionalProviderConfig) -> Result<Self, OptionalProviderError> {
        if config.provider_id != EIA_PROVIDER_ID {
            return Err(OptionalProviderError::InvalidProviderId);
        }
        require_vault_ref_when_enabled(&config)?;
        Ok(Self { config })
    }

    /// Returns the credential-free readiness snapshot for EIA.
    pub fn status_snapshot(&self) -> MacroExtraStatus {
        build_status_snapshot(&self.config)
    }
}

impl OptionalProviderAdapter for EiaAdapter {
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
        self.config.enabled && self.config.vault_ref.is_some()
    }

    fn status(&self) -> LiveProviderStatus {
        if self.is_enabled() {
            LiveProviderStatus::Unavailable
        } else {
            LiveProviderStatus::Unconfigured
        }
    }

    fn fetch<'a>(&'a self, _query: &'a OptionalProviderQuery) -> OptionalProviderFuture<'a> {
        let provider_id = self.config.provider_id.clone();
        let enabled = self.is_enabled();
        Box::pin(async move {
            if !enabled {
                return Err(OptionalProviderError::DisabledByDefault { provider_id });
            }
            Err(OptionalProviderError::VaultUnavailable { provider_id })
        })
    }
}

fn require_vault_ref_when_enabled(
    config: &OptionalProviderConfig,
) -> Result<(), OptionalProviderError> {
    config.validate()?;
    if config.enabled && config.vault_ref.is_none() {
        return Err(OptionalProviderError::MissingVaultRef {
            provider_id: config.provider_id.clone(),
        });
    }
    Ok(())
}

fn build_status_snapshot(config: &OptionalProviderConfig) -> MacroExtraStatus {
    let enabled = config.enabled && config.vault_ref.is_some();
    MacroExtraStatus {
        provider_id: config.provider_id.clone(),
        status: if enabled {
            LiveProviderStatus::Unavailable
        } else {
            LiveProviderStatus::Unconfigured
        },
        diagnostic_status: if enabled {
            "vault_unavailable".to_owned()
        } else {
            DISABLED_UNCONFIGURED_STATUS.to_owned()
        },
        enabled,
        licensing: config.licensing(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bea_and_eia_default_to_disabled_unconfigured_with_zero_outbound() {
        let bea = BeaAdapter::unconfigured();
        let eia = EiaAdapter::unconfigured();

        assert!(!bea.is_enabled());
        assert_eq!(bea.status(), LiveProviderStatus::Unconfigured);
        assert_eq!(
            bea.status_snapshot().diagnostic_status,
            "disabled_unconfigured"
        );
        assert_eq!(bea.licensing().license_class, LicenseClass::OpenGovernment);

        assert!(!eia.is_enabled());
        assert_eq!(eia.status(), LiveProviderStatus::Unconfigured);
        assert_eq!(
            eia.status_snapshot().diagnostic_status,
            "disabled_unconfigured"
        );

        let query = OptionalProviderQuery {
            symbol: "GDP".to_owned(),
            category: OptionalProviderCategory::Custom,
        };
        assert_eq!(
            bea.fetch(&query).await.unwrap_err(),
            OptionalProviderError::DisabledByDefault {
                provider_id: "bea".to_owned()
            }
        );
        assert_eq!(
            eia.fetch(&query).await.unwrap_err(),
            OptionalProviderError::DisabledByDefault {
                provider_id: "eia".to_owned()
            }
        );
    }

    #[test]
    fn rejects_enabled_without_vault_ref_and_ambient_env_refs() {
        let missing = OptionalProviderConfig {
            provider_id: BEA_PROVIDER_ID.to_owned(),
            display_name: "BEA".to_owned(),
            category: OptionalProviderCategory::Custom,
            enabled: true,
            vault_ref: None,
            license_class: LicenseClassOption(LicenseClass::OpenGovernment),
            redistribution_allowed: true,
            attribution_text: BEA_ATTRIBUTION_TEXT.to_owned(),
        };
        assert!(matches!(
            BeaAdapter::from_config(missing),
            Err(OptionalProviderError::MissingVaultRef { .. })
        ));

        let ambient_env = OptionalProviderConfig {
            provider_id: EIA_PROVIDER_ID.to_owned(),
            display_name: "EIA".to_owned(),
            category: OptionalProviderCategory::Custom,
            enabled: true,
            vault_ref: Some("env:EIA_API_KEY".to_owned()),
            license_class: LicenseClassOption(LicenseClass::OpenGovernment),
            redistribution_allowed: true,
            attribution_text: EIA_ATTRIBUTION_TEXT.to_owned(),
        };
        assert_eq!(
            EiaAdapter::from_config(ambient_env).unwrap_err(),
            OptionalProviderError::AmbientEnvForbidden
        );
    }
}
