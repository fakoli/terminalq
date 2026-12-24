use std::collections::VecDeque;

use chrono::DateTime;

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
        let timestamp = self
            .timestamps
            .pop_front()
            .ok_or_else(|| SyntheticError::Script("scripted clock is exhausted".to_string()))?;
        validate_timestamp(&timestamp)?;
        Ok(timestamp)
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

fn validate_timestamp(value: &str) -> Result<(), SyntheticError> {
    let message = || {
        SyntheticError::Script(
            "scripted clock values must be canonical RFC 3339 UTC timestamps ending in Z"
                .to_string(),
        )
    };
    if !has_canonical_utc_shape(value) {
        return Err(message());
    }
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| message())?;
    if parsed.offset().local_minus_utc() == 0 {
        Ok(())
    } else {
        Err(message())
    }
}

fn has_canonical_utc_shape(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[bytes.len() - 1] != b'Z'
    {
        return false;
    }
    if ![0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
        .iter()
        .all(|&index| bytes[index].is_ascii_digit())
    {
        return false;
    }
    match bytes.len() {
        20 => true,
        _ => {
            bytes.len() >= 22
                && bytes[19] == b'.'
                && bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit)
        }
    }
}
