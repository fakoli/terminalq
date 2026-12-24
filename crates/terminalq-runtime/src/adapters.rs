use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::synthetic::SyntheticError;

/// Offline adapter whose complete response set is injected before execution.
///
/// It deliberately has no URL, credential, socket or HTTP configuration. A
/// synthetic run can only replay these in-memory values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedAdapter {
    responses: BTreeMap<String, Value>,
    used: BTreeSet<String>,
}

impl ScriptedAdapter {
    pub fn new(responses: impl IntoIterator<Item = (impl Into<String>, Value)>) -> Self {
        Self {
            responses: responses
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
            used: BTreeSet::new(),
        }
    }

    pub fn replace_response(&mut self, job_key: impl Into<String>, response: Value) {
        self.responses.insert(job_key.into(), response);
    }

    pub(crate) fn execute(&mut self, job_key: &str) -> Result<Value, SyntheticError> {
        if !self.used.insert(job_key.to_string()) {
            return Err(SyntheticError::Script(format!(
                "scripted adapter job {job_key:?} was executed more than once"
            )));
        }
        self.responses.get(job_key).cloned().ok_or_else(|| {
            SyntheticError::Script(format!(
                "scripted adapter has no response for job {job_key:?}"
            ))
        })
    }

    pub(crate) fn ensure_consumed(&self) -> Result<(), SyntheticError> {
        let unused: Vec<_> = self
            .responses
            .keys()
            .filter(|key| !self.used.contains(*key))
            .cloned()
            .collect();
        if unused.is_empty() {
            Ok(())
        } else {
            Err(SyntheticError::Script(format!(
                "scripted adapter has unused responses: {}",
                unused.join(", ")
            )))
        }
    }
}
