//! Transport model for the scripted Night Wire submission operation.
//!
//! HTTP routing is deliberately separate from the runtime service. This module
//! binds the public request shape and starter prompt without moving scripted
//! analysis or domain arithmetic into Axum handlers.

use serde::Deserialize;

pub use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, SubmissionOutcome, SubmissionStatus,
    UNSUPPORTED_SCOPE_EXPLANATION,
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmissionRequest {
    pub prompt: String,
    pub idempotency_key: String,
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionRequestError {
    PromptLength,
    IdempotencyKey,
}

impl std::fmt::Display for SubmissionRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PromptLength => formatter.write_str("prompt must contain 1 to 4000 characters"),
            Self::IdempotencyKey => formatter
                .write_str("idempotency_key must contain 8 to 128 contract-safe characters"),
        }
    }
}

impl std::error::Error for SubmissionRequestError {}

impl SubmissionRequest {
    pub fn validate(&self) -> Result<(), SubmissionRequestError> {
        let prompt_length = self.prompt.chars().count();
        if prompt_length == 0 || prompt_length > 4000 {
            return Err(SubmissionRequestError::PromptLength);
        }
        if !valid_idempotency_key(&self.idempotency_key) {
            return Err(SubmissionRequestError::IdempotencyKey);
        }
        Ok(())
    }
}

fn valid_idempotency_key(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value.bytes().enumerate().all(|(index, byte)| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => true,
            b'_' | b'.' | b':' | b'-' => index > 0,
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_validation_matches_the_contract_bounds() {
        let request = SubmissionRequest {
            prompt: NIGHT_WIRE_STARTER_PROMPT.to_string(),
            idempotency_key: "night-wire:0001".to_string(),
            expected_revision: Some(0),
        };
        assert_eq!(request.validate(), Ok(()));

        for key in ["short", "-leading1", "contains space"] {
            let mut invalid = request.clone();
            invalid.idempotency_key = key.to_string();
            assert_eq!(
                invalid.validate(),
                Err(SubmissionRequestError::IdempotencyKey)
            );
        }
    }
}
