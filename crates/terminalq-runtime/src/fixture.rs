use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;

use crate::adapters::ScriptedAdapter;
use crate::clock::ScriptedClock;
use crate::ids::ScriptedIdentifiers;
use crate::synthetic::{ScriptedScheduler, SyntheticError, SyntheticPlan};

const NIGHT_WIRE_FIXTURE: &str = include_str!("night_wire_fixture.json");
const NIGHT_WIRE_SUBMISSION_FIXTURE: &str = include_str!("night_wire_submission_fixture.json");

#[derive(Debug, Clone)]
pub struct SyntheticScenario {
    pub plan: SyntheticPlan,
    pub clock: ScriptedClock,
    pub ids: ScriptedIdentifiers,
    pub scheduler: ScriptedScheduler,
    pub adapter: ScriptedAdapter,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureDocument {
    plan: SyntheticPlan,
    timestamps: Vec<String>,
    identifiers: IdentifierDocument,
    completion_order: Vec<String>,
    adapter_responses: Vec<AdapterResponse>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentifierDocument {
    resources: Vec<String>,
    events: Vec<String>,
    idempotency_keys: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdapterResponse {
    job_key: String,
    output: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NightWireSubmissionFixture {
    pub room_id: String,
    pub supported_prompts: Vec<String>,
    pub capture_timestamp: String,
    pub resources: Vec<SubmissionResourceFixture>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubmissionResourceFixture {
    pub operation: String,
    pub resource_id: String,
    pub state: Value,
    pub events: Vec<SubmissionEventFixture>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubmissionEventFixture {
    pub event_id: String,
    pub event_type: String,
    pub occurred_at: String,
    pub payload: Value,
}

/// Loads the complete checked-in submission journey used by the public service.
pub(crate) fn night_wire_submission_fixture() -> Result<NightWireSubmissionFixture, SyntheticError>
{
    let raw: Value = serde_json::from_str(NIGHT_WIRE_SUBMISSION_FIXTURE)
        .map_err(|error| SyntheticError::Script(error.to_string()))?;
    validate_offline_fixture(&raw)?;
    let document: NightWireSubmissionFixture =
        serde_json::from_value(raw).map_err(|error| SyntheticError::Script(error.to_string()))?;
    if document.resources.is_empty() || document.supported_prompts.is_empty() {
        return Err(SyntheticError::Script(
            "Night Wire submission fixture must contain prompts and resources".to_string(),
        ));
    }
    let resource_ids: BTreeSet<_> = document
        .resources
        .iter()
        .map(|resource| resource.resource_id.as_str())
        .collect();
    let operations: BTreeSet<_> = document
        .resources
        .iter()
        .map(|resource| resource.operation.as_str())
        .collect();
    let event_ids: BTreeSet<_> = document
        .resources
        .iter()
        .flat_map(|resource| resource.events.iter())
        .map(|event| event.event_id.as_str())
        .collect();
    let event_count = document
        .resources
        .iter()
        .map(|resource| resource.events.len())
        .sum::<usize>();
    if resource_ids.len() != document.resources.len()
        || operations.len() != document.resources.len()
        || event_ids.len() != event_count
    {
        return Err(SyntheticError::Script(
            "Night Wire submission fixture identifiers must be unique".to_string(),
        ));
    }
    Ok(document)
}

/// Loads the checked-in Night Wire script. The fixture is parsed on every call
/// so tests and local starts receive fresh, unconsumed seams.
pub fn night_wire_scenario() -> Result<SyntheticScenario, SyntheticError> {
    let raw: Value = serde_json::from_str(NIGHT_WIRE_FIXTURE)
        .map_err(|error| SyntheticError::Script(error.to_string()))?;
    validate_offline_fixture(&raw)?;
    let document: FixtureDocument =
        serde_json::from_value(raw).map_err(|error| SyntheticError::Script(error.to_string()))?;
    let response_keys: BTreeSet<_> = document
        .adapter_responses
        .iter()
        .map(|response| response.job_key.as_str())
        .collect();
    if response_keys.len() != document.adapter_responses.len() {
        return Err(SyntheticError::Script(
            "fixture contains duplicate adapter response keys".to_string(),
        ));
    }

    Ok(SyntheticScenario {
        plan: document.plan,
        clock: ScriptedClock::new(document.timestamps),
        ids: ScriptedIdentifiers::new(
            document.identifiers.resources,
            document.identifiers.events,
            document.identifiers.idempotency_keys,
        ),
        scheduler: ScriptedScheduler::new(document.completion_order),
        adapter: ScriptedAdapter::new(
            document
                .adapter_responses
                .into_iter()
                .map(|response| (response.job_key, response.output)),
        ),
    })
}

fn validate_offline_fixture(value: &Value) -> Result<(), SyntheticError> {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                let normalized: String = key
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(|character| character.to_ascii_lowercase())
                    .collect();
                if [
                    "apikey",
                    "accesstoken",
                    "authorization",
                    "password",
                    "secret",
                    "clientsecret",
                    "bearertoken",
                ]
                .contains(&normalized.as_str())
                {
                    return Err(SyntheticError::Script(format!(
                        "synthetic fixture contains forbidden credential field {key:?}"
                    )));
                }
                validate_offline_fixture(child)?;
            }
        }
        Value::Array(values) => {
            for child in values {
                validate_offline_fixture(child)?;
            }
        }
        Value::String(text)
            if text.trim_start().starts_with("http://")
                || text.trim_start().starts_with("https://") =>
        {
            return Err(SyntheticError::Script(
                "synthetic fixture contains an external network locator".to_string(),
            ));
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_offline_fixture;
    use serde_json::json;

    #[test]
    fn credential_guard_normalizes_common_key_spellings() {
        for fixture in [
            json!({"apiKey": "credential"}),
            json!({"Access-Token": "credential"}),
            json!({"client_secret": "credential"}),
            json!({"BearerToken": "credential"}),
        ] {
            assert!(validate_offline_fixture(&fixture).is_err());
        }
    }
}
