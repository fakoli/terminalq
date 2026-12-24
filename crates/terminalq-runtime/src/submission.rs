use serde::Serialize;
use terminalq_store::tx::AtomicMutationStore;

use crate::fixture::night_wire_scenario;
use crate::night_wire::NightWireJourney;
use crate::synthetic::{SyntheticError, SyntheticRuntime};

pub const NIGHT_WIRE_STARTER_PROMPT: &str =
    "Review the synthetic book against the mandate and highlight dissent.";
pub const UNSUPPORTED_SCOPE_EXPLANATION: &str = "The synthetic mode supports only the deterministic Night Wire demonstration prompt. It does not provide live market or trading analysis.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SubmissionStatus {
    Filed,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubmissionOutcome {
    pub status: SubmissionStatus,
    pub scope_explanation: Option<String>,
    pub journey: Option<NightWireJourney>,
}

/// Executes the checked-in Night Wire script through the real durable store.
/// Unsupported questions stop before any adapter, identifier or store work.
#[derive(Debug, Clone)]
pub struct NightWireSubmissionService {
    store: AtomicMutationStore,
}

impl NightWireSubmissionService {
    pub fn new(store: AtomicMutationStore) -> Self {
        Self { store }
    }

    pub const fn starter_prompt(&self) -> &'static str {
        NIGHT_WIRE_STARTER_PROMPT
    }

    pub async fn submit(&self, prompt: &str) -> Result<SubmissionOutcome, SyntheticError> {
        if !is_supported_prompt(prompt) {
            return Ok(SubmissionOutcome {
                status: SubmissionStatus::Unsupported,
                scope_explanation: Some(UNSUPPORTED_SCOPE_EXPLANATION.to_string()),
                journey: None,
            });
        }

        let scenario = night_wire_scenario()?;
        let run = SyntheticRuntime::new(
            self.store.clone(),
            scenario.clock,
            scenario.ids,
            scenario.scheduler,
            scenario.adapter,
        )
        .run(scenario.plan)
        .await?;
        Ok(SubmissionOutcome {
            status: SubmissionStatus::Filed,
            scope_explanation: None,
            journey: Some(NightWireJourney::from_synthetic(run)?),
        })
    }
}

fn is_supported_prompt(prompt: &str) -> bool {
    normalized_words(prompt).eq(normalized_words(NIGHT_WIRE_STARTER_PROMPT))
}

fn normalized_words(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split_whitespace()
        .map(|word| word.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::is_supported_prompt;

    #[test]
    fn prompt_matching_accepts_only_the_scripted_prompt_with_cosmetic_whitespace() {
        assert!(is_supported_prompt(
            "  REVIEW the synthetic book against the mandate and highlight dissent.  "
        ));
        assert!(!is_supported_prompt(
            "Review the live book against the mandate and highlight dissent."
        ));
        assert!(!is_supported_prompt(""));
    }
}
