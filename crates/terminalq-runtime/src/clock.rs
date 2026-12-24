use std::collections::VecDeque;

use crate::synthetic::SyntheticError;

/// A deterministic clock backed only by caller-provided RFC 3339 values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedClock {
    timestamps: VecDeque<String>,
}

impl ScriptedClock {
    pub fn new(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            timestamps: values.into_iter().map(Into::into).collect(),
        }
    }

    pub(crate) fn next_timestamp(&mut self) -> Result<String, SyntheticError> {
        self.timestamps
            .pop_front()
            .ok_or_else(|| SyntheticError::Script("scripted clock is exhausted".to_string()))
    }

    pub(crate) fn ensure_consumed(&self) -> Result<(), SyntheticError> {
        if self.timestamps.is_empty() {
            Ok(())
        } else {
            Err(SyntheticError::Script(format!(
                "scripted clock has {} unused timestamps",
                self.timestamps.len()
            )))
        }
    }
}
