//! Isolated in-process synthetic credential vault for deterministic offline mode.
//!
//! The synthetic vault never invokes OS keychain CLIs, never reads or writes
//! filesystem/environment files and never initiates outbound network calls.
//! Entries are strictly isolated by `(owner_principal_id, vault_ref)`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use terminalq_domain::identity::PrincipalId;

use crate::credential_broker::{BrokerError, SecretValue, VaultRef, VaultStatus};
use crate::os_keyring::{KeychainBackendKind, StoreUnavailableReason};

/// Default synthetic owner principal aligned with `contracts/examples/services.json`.
pub const DEFAULT_SYNTHETIC_OWNER_PRINCIPAL: &str = "prn_owner_human";

/// Non-secret metadata for a fictional synthetic service account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntheticAccountMetadata {
    pub owner_principal_id: String,
    pub vault_ref: VaultRef,
    pub provider: String,
    pub account_ref: String,
    pub account_label: String,
    pub vault_status: VaultStatus,
}

struct SyntheticVaultEntry {
    owner_principal_id: PrincipalId,
    secret: SecretValue,
    metadata: Option<SyntheticAccountMetadata>,
}

impl fmt::Debug for SyntheticVaultEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyntheticVaultEntry")
            .field("owner_principal_id", &self.owner_principal_id.as_str())
            .field("secret", &"[REDACTED]")
            .field("metadata", &self.metadata)
            .finish()
    }
}

#[derive(Default)]
struct SyntheticVaultState {
    locked: bool,
    entries: BTreeMap<VaultRef, SyntheticVaultEntry>,
}

/// Isolated, thread-safe in-process synthetic credential vault.
///
/// Cloning produces a handle to the same isolated in-process vault state,
/// allowing deterministic tests to toggle lock state while a broker holds it.
#[derive(Clone)]
pub struct SyntheticVault {
    state: Arc<RwLock<SyntheticVaultState>>,
}

impl fmt::Debug for SyntheticVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("SyntheticVault")
            .field("locked", &guard.locked)
            .field("entry_count", &guard.entries.len())
            .finish()
    }
}

impl Default for SyntheticVault {
    fn default() -> Self {
        Self::new()
    }
}

impl SyntheticVault {
    /// Creates an empty isolated synthetic vault.
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(SyntheticVaultState::default())),
        }
    }

    /// Creates a deterministic synthetic vault pre-seeded with three fictional
    /// read-only personal service accounts (zero OS keychain or network calls).
    ///
    /// All three entries are seeded in an unlocked, `Available` state for
    /// offline broker operations; callers testing the `unavailable` state shown
    /// for `bnd_market_001` in `contracts/examples/services.json` can simulate a
    /// locked store via [`Self::set_locked`].
    pub fn with_fictional_defaults() -> Self {
        let vault = Self::new();
        let owner = PrincipalId::parse(DEFAULT_SYNTHETIC_OWNER_PRINCIPAL)
            .expect("default synthetic owner principal must be valid");
        let defaults = [
            (
                "vlt_synth_portfolio_001",
                "portfolio",
                "synth-acct-core-01",
                "Synthetic Core Portfolio (Read-Only)",
                "synth_fictional_portfolio_001",
            ),
            (
                "vlt_synth_watchlist_001",
                "watchlist",
                "synth-watch-01",
                "Synthetic Watchlist Feed (Read-Only)",
                "synth_fictional_watchlist_001",
            ),
            (
                "vlt_synth_market_001",
                "market_data",
                "synth-mkt-feed-01",
                "Synthetic Market Data Feed (Read-Only)",
                "synth_fictional_market_001",
            ),
        ];

        for (vault_ref_raw, provider, account_ref, account_label, fictional_value) in defaults {
            let vault_ref =
                VaultRef::parse(vault_ref_raw).expect("default synthetic vault_ref must be valid");
            let secret = SecretValue::new(fictional_value)
                .expect("default synthetic secret value must be valid");
            let metadata = SyntheticAccountMetadata {
                owner_principal_id: owner.as_str().to_string(),
                vault_ref: vault_ref.clone(),
                provider: provider.to_string(),
                account_ref: account_ref.to_string(),
                account_label: account_label.to_string(),
                vault_status: VaultStatus::Available,
            };
            vault
                .seed_fictional_account(&owner, &vault_ref, secret, metadata)
                .expect("seeding deterministic synthetic account must succeed");
        }
        vault
    }

    /// Simulates a locked/unavailable synthetic vault for fail-closed tests.
    pub fn set_locked(&self, locked: bool) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.locked = locked;
    }

    /// Returns true if the synthetic vault is currently simulated as locked.
    pub fn is_locked(&self) -> bool {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.locked
    }

    /// Returns all currently stored `(vault_ref, owner_principal_id)` ownership
    /// pairs (never any secret material) so [`crate::credential_broker::CredentialBroker`]
    /// can synchronize pre-seeded ownership on construction.
    pub(crate) fn owner_entries(&self) -> Vec<(VaultRef, PrincipalId)> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .iter()
            .map(|(vref, entry)| (vref.clone(), entry.owner_principal_id.clone()))
            .collect()
    }

    /// Seeds a fictional account with non-secret display metadata.
    pub fn seed_fictional_account(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
        secret: SecretValue,
        metadata: SyntheticAccountMetadata,
    ) -> Result<(), BrokerError> {
        if metadata.owner_principal_id != owner.as_str() {
            return Err(BrokerError::CrossPrincipalAccessDenied {
                vault_ref: vault_ref.clone(),
            });
        }
        if &metadata.vault_ref != vault_ref {
            return Err(BrokerError::InvalidVaultRef {
                reason: "synthetic account metadata vault_ref does not match target vault_ref",
            });
        }
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_unlocked(guard.locked)?;
        if let Some(existing) = guard.entries.get(vault_ref) {
            if &existing.owner_principal_id != owner {
                return Err(BrokerError::CrossPrincipalAccessDenied {
                    vault_ref: vault_ref.clone(),
                });
            }
        }
        guard.entries.insert(
            vault_ref.clone(),
            SyntheticVaultEntry {
                owner_principal_id: owner.clone(),
                secret,
                metadata: Some(metadata),
            },
        );
        Ok(())
    }

    /// Stores or rotates a synthetic credential strictly scoped to `owner`.
    pub fn store(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
        secret: &SecretValue,
    ) -> Result<(), BrokerError> {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_unlocked(guard.locked)?;
        let preserved_metadata = if let Some(existing) = guard.entries.get(vault_ref) {
            if &existing.owner_principal_id != owner {
                return Err(BrokerError::CrossPrincipalAccessDenied {
                    vault_ref: vault_ref.clone(),
                });
            }
            existing.metadata.clone()
        } else {
            None
        };
        guard.entries.insert(
            vault_ref.clone(),
            SyntheticVaultEntry {
                owner_principal_id: owner.clone(),
                secret: secret.clone(),
                metadata: preserved_metadata,
            },
        );
        Ok(())
    }

    /// Resolves a synthetic credential if and only if `owner` owns `vault_ref`.
    pub fn resolve(
        &self,
        owner: &PrincipalId,
        vault_ref: &VaultRef,
    ) -> Result<SecretValue, BrokerError> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_unlocked(guard.locked)?;
        let Some(entry) = guard.entries.get(vault_ref) else {
            return Err(BrokerError::NotFound {
                vault_ref: vault_ref.clone(),
            });
        };
        if &entry.owner_principal_id != owner {
            return Err(BrokerError::CrossPrincipalAccessDenied {
                vault_ref: vault_ref.clone(),
            });
        }
        Ok(entry.secret.clone())
    }

    /// Deletes a synthetic credential if and only if `owner` owns `vault_ref`.
    pub fn delete(&self, owner: &PrincipalId, vault_ref: &VaultRef) -> Result<(), BrokerError> {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_unlocked(guard.locked)?;
        let Some(existing) = guard.entries.get(vault_ref) else {
            return Err(BrokerError::NotFound {
                vault_ref: vault_ref.clone(),
            });
        };
        if &existing.owner_principal_id != owner {
            return Err(BrokerError::CrossPrincipalAccessDenied {
                vault_ref: vault_ref.clone(),
            });
        }
        guard.entries.remove(vault_ref);
        Ok(())
    }

    /// Lists non-secret fictional account metadata owned by `owner`.
    pub fn list_accounts(&self, owner: &PrincipalId) -> Vec<SyntheticAccountMetadata> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .values()
            .filter(|entry| &entry.owner_principal_id == owner)
            .filter_map(|entry| {
                let mut meta = entry.metadata.clone()?;
                if guard.locked {
                    meta.vault_status = VaultStatus::Unavailable;
                }
                Some(meta)
            })
            .collect()
    }

    /// Checks whether the synthetic vault is unlocked and available.
    pub fn health_check(&self) -> Result<(), BrokerError> {
        ensure_unlocked(self.is_locked())
    }
}

fn ensure_unlocked(locked: bool) -> Result<(), BrokerError> {
    if locked {
        return Err(BrokerError::store_unavailable(
            KeychainBackendKind::SyntheticVault,
            StoreUnavailableReason::SyntheticStoreLocked,
        ));
    }
    Ok(())
}
