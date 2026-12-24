use std::collections::{BTreeSet, VecDeque};

use crate::synthetic::SyntheticError;

/// Separate deterministic identifier streams prevent scheduling from changing
/// identifier grammar or accidentally drawing an event id as a resource id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedIdentifiers {
    resources: VecDeque<String>,
    events: VecDeque<String>,
    idempotency_keys: VecDeque<String>,
}

impl ScriptedIdentifiers {
    pub fn new(
        resources: impl IntoIterator<Item = impl Into<String>>,
        events: impl IntoIterator<Item = impl Into<String>>,
        idempotency_keys: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            resources: resources.into_iter().map(Into::into).collect(),
            events: events.into_iter().map(Into::into).collect(),
            idempotency_keys: idempotency_keys.into_iter().map(Into::into).collect(),
        }
    }

    pub(crate) fn ensure_unique(&self) -> Result<(), SyntheticError> {
        ensure_unique_values(&self.resources, "resource")?;
        ensure_unique_values(&self.events, "event")
    }

    pub(crate) fn next_resource(&mut self) -> Result<String, SyntheticError> {
        next(&mut self.resources, "resource")
    }

    pub(crate) fn next_event(&mut self) -> Result<String, SyntheticError> {
        next(&mut self.events, "event")
    }

    pub(crate) fn next_idempotency_key(&mut self) -> Result<String, SyntheticError> {
        next(&mut self.idempotency_keys, "idempotency key")
    }

    pub(crate) fn ensure_consumed(&self) -> Result<(), SyntheticError> {
        let remaining = self.resources.len() + self.events.len() + self.idempotency_keys.len();
        if remaining == 0 {
            Ok(())
        } else {
            Err(SyntheticError::Script(format!(
                "scripted identifiers have {remaining} unused values"
            )))
        }
    }
}

fn ensure_unique_values(values: &VecDeque<String>, kind: &str) -> Result<(), SyntheticError> {
    let unique: BTreeSet<&str> = values.iter().map(String::as_str).collect();
    if unique.len() == values.len() {
        Ok(())
    } else {
        Err(SyntheticError::Script(format!(
            "scripted identifiers contain a duplicate {kind} identifier"
        )))
    }
}

fn next(values: &mut VecDeque<String>, kind: &str) -> Result<String, SyntheticError> {
    values
        .pop_front()
        .ok_or_else(|| SyntheticError::Script(format!("scripted {kind} identifiers are exhausted")))
}
