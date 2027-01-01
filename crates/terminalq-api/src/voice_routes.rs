//! Authenticated `/api/v1/voice/*` endpoints integrating local Anvil Voice
//! speech-to-text (STT) preview and optional `llm.voice` transcript tidy-up.
//!
//! Security & mode invariants:
//! - Always requires an authenticated session (`enforce_authenticated_policy_guard`).
//! - Fails closed (`403 Forbidden`) in `Mode::Synthetic` with zero network I/O.
//! - Accepts only loopback Anvil endpoints validated by `validate_loopback_endpoint`.
//! - Reads private key files via `router_access::read_private_key` (0600, non-symlink).
//! - Validates `RIFF....WAVE` header and enforces a 4 MiB audio ceiling.
//! - Returns `Cache-Control: no-store` on all responses and never echoes credentials
//!   or raw upstream error payloads.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::auth::AuthState;
use crate::config::Mode;
use crate::errors::{CACHE_CONTROL_NO_STORE, ForbiddenCode, ProblemDetails};
use crate::policy_guard::{
    PolicyGuardState, apply_no_store_headers, enforce_authenticated_policy_guard,
};
use crate::router_access;

/// Path for checking whether local Anvil Voice dictation is ready.
pub const VOICE_STATUS_PATH: &str = "/api/v1/voice/status";

/// Path for transcribing a 16 kHz mono PCM16 WAV clip (preview or cleanup).
pub const VOICE_TRANSCRIBE_PATH: &str = "/api/v1/voice/transcribe";

/// Maximum WAV upload size accepted for dictation (4 MiB, ~2 minutes at 16 kHz PCM16).
pub const MAX_AUDIO_BYTES: usize = 4 * 1024 * 1024;

/// Minimum valid RIFF/WAVE header length in bytes.
const MIN_WAV_BYTES: usize = 44;

/// Timeout for fast incremental live-preview transcription requests.
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(15);

/// Timeout for final transcription + optional cleanup requests.
const FINAL_TIMEOUT: Duration = Duration::from_secs(45);

/// Default cleanup model alias on the local Anvil router.
pub const DEFAULT_CLEANUP_MODEL: &str = "llm.voice";

/// Exact transcript tidy-up prompt matching Anvil Voice across Pi Roam / Hermes.
pub const DEFAULT_CLEANUP_PROMPT: &str = "\
Clean up the following speech-to-text transcript. Remove filler words (um, uh, like, you know), \
stutters, and false starts. Fix punctuation and capitalization. Preserve exact meaning, numbers, \
technical terms, and names. Output ONLY the cleaned text with no preamble, quotes, or explanation.";

/// Runtime configuration for local Anvil Voice routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceConfig {
    /// Loopback Anvil router base URL (e.g. `http://127.0.0.1:8000`).
    pub endpoint_url: Option<String>,
    /// Optional explicit STT route alias sent to `/v1/audio/transcriptions`.
    pub stt_route: Option<String>,
    /// Model alias used for post-dictation tidy-up on `/v1/chat/completions`.
    pub cleanup_model: String,
    /// Optional dedicated `0600` voice key file (falls back to live router key file).
    pub key_file: Option<PathBuf>,
}

impl VoiceConfig {
    /// Loads non-secret voice routing settings from environment variables with
    /// fallback to the configured live local Anvil router endpoint.
    pub fn from_env(default_endpoint_url: Option<String>) -> Self {
        let endpoint_url = std::env::var("TERMINALQ_VOICE_ENDPOINT")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .or(default_endpoint_url);
        let stt_route = std::env::var("TERMINALQ_VOICE_STT_ROUTE")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let cleanup_model = std::env::var("TERMINALQ_VOICE_CLEANUP_MODEL")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_CLEANUP_MODEL.to_owned());
        let key_file = std::env::var_os("TERMINALQ_VOICE_KEY_FILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            endpoint_url,
            stt_route,
            cleanup_model,
            key_file,
        }
    }

    fn validated_endpoint(&self) -> Option<&str> {
        let endpoint = self.endpoint_url.as_deref()?;
        terminalq_live::validate_loopback_endpoint(endpoint)
            .ok()
            .map(|_| endpoint.trim_end_matches('/'))
    }
}

/// Shared state for `/api/v1/voice/*` routes.
#[derive(Clone)]
pub struct VoiceRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub config: VoiceConfig,
}

/// Wire payload returned by `GET /api/v1/voice/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceStatusResponse {
    pub configured: bool,
    pub mode: String,
    pub cleanup_enabled: bool,
}

/// Wire payload returned by `POST /api/v1/voice/transcribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceTranscribeResponse {
    pub text: String,
    pub raw_text: String,
    pub cleaned: bool,
}

#[derive(Debug, Serialize)]
struct SttUpstreamRequest<'a> {
    purpose: &'static str,
    format: &'static str,
    is_final: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<&'a str>,
    audio_b64: String,
}

#[derive(Debug, Deserialize)]
struct SttUpstreamResponse {
    #[serde(default)]
    text: String,
}

#[derive(Debug, Serialize)]
struct CleanupChatRequest<'a> {
    model: &'a str,
    temperature: f32,
    stream: bool,
    messages: [CleanupChatMessage<'a>; 2],
}

#[derive(Debug, Serialize)]
struct CleanupChatMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Debug, Deserialize)]
struct CleanupChatResponse {
    #[serde(default)]
    choices: Vec<CleanupChatChoice>,
}

#[derive(Debug, Deserialize)]
struct CleanupChatChoice {
    message: Option<CleanupChatMessageOut>,
}

#[derive(Debug, Deserialize)]
struct CleanupChatMessageOut {
    content: Option<String>,
}

/// Builds the authenticated, loopback-guarded voice router.
pub fn router(state: VoiceRoutesState) -> Router {
    let policy_guard = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(VOICE_STATUS_PATH, get(get_voice_status))
        .route(
            VOICE_TRANSCRIBE_PATH,
            post(transcribe_voice).layer(DefaultBodyLimit::max(MAX_AUDIO_BYTES)),
        )
        .layer(middleware::from_fn_with_state(
            policy_guard,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

fn json_ok<T: Serialize>(status: StatusCode, payload: &T) -> Response {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = (status, body).into_response();
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    apply_no_store_headers(&mut resp);
    resp
}

fn is_valid_wav_header(bytes: &[u8]) -> bool {
    bytes.len() >= MIN_WAV_BYTES && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

struct TranscribeQuery {
    preview: bool,
    cleanup: bool,
}

#[allow(clippy::result_large_err)]
fn parse_transcribe_query(query: Option<&str>) -> Result<TranscribeQuery, Response> {
    let mut preview = false;
    let mut cleanup = false;
    let Some(raw) = query else {
        return Ok(TranscribeQuery { preview, cleanup });
    };
    if raw.is_empty() {
        return Ok(TranscribeQuery { preview, cleanup });
    }
    for pair in raw.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(ProblemDetails::validation_field(
                VOICE_TRANSCRIBE_PATH,
                "$query",
                "invalid_query",
                "Query parameter syntax is invalid.",
            )
            .into_response());
        };
        let parsed = match value {
            "1" | "true" => true,
            "0" | "false" => false,
            _ => {
                return Err(ProblemDetails::validation_field(
                    VOICE_TRANSCRIBE_PATH,
                    "$query",
                    "invalid_boolean",
                    "Voice query flags must be 1, 0, true, or false.",
                )
                .into_response());
            }
        };
        match key {
            "preview" => preview = parsed,
            "cleanup" => cleanup = parsed,
            _ => {
                return Err(ProblemDetails::validation_field(
                    VOICE_TRANSCRIBE_PATH,
                    "$query",
                    "not_allowed",
                    "Unsupported query parameter for voice transcription.",
                )
                .into_response());
            }
        }
    }
    Ok(TranscribeQuery { preview, cleanup })
}

/// Strips optional `<think>...</think>` reasoning blocks and spurious outer quotes
/// emitted by small cleanup models.
pub fn sanitize_cleaned_transcript(raw_text: &str, candidate: &str) -> Option<String> {
    let mut cleaned = candidate.trim();
    if let Some(rest) = cleaned.strip_prefix("<think>") {
        if let Some((_, after)) = rest.split_once("</think>") {
            cleaned = after.trim();
        } else {
            return None;
        }
    }
    if cleaned.len() >= 2
        && ((cleaned.starts_with('"') && cleaned.ends_with('"') && !raw_text.starts_with('"'))
            || (cleaned.starts_with('\'')
                && cleaned.ends_with('\'')
                && !raw_text.starts_with('\'')))
    {
        cleaned = cleaned[1..cleaned.len() - 1].trim();
    }
    if cleaned.is_empty() {
        return None;
    }
    // Guard against runaway hallucinations or explanations from the cleanup model.
    if cleaned.len() > raw_text.len().saturating_mul(3).saturating_add(64) {
        return None;
    }
    Some(cleaned.to_owned())
}

fn resolve_voice_auth(
    config: &VoiceConfig,
    endpoint: &str,
) -> Result<Option<String>, &'static str> {
    if let Some(path) = config.key_file.as_deref() {
        return router_access::read_private_key(path).map(Some);
    }
    router_access::authorization(endpoint)
}

fn voice_is_configured(mode: Mode, config: &VoiceConfig) -> bool {
    if mode != Mode::Live {
        return false;
    }
    let Some(endpoint) = config.validated_endpoint() else {
        return false;
    };
    if let Some(path) = config.key_file.as_deref() {
        return is_private_key_file_present(path);
    }
    resolve_voice_auth(config, endpoint).is_ok()
}

fn is_private_key_file_present(path: &Path) -> bool {
    router_access::read_private_key(path).is_ok()
}

fn build_voice_client(timeout: Duration) -> Result<reqwest::Client, Response> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .no_proxy()
        .build()
        .map_err(|_| ProblemDetails::internal(VOICE_TRANSCRIBE_PATH).into_response())
}

fn attach_auth_header(
    builder: reqwest::RequestBuilder,
    auth: Option<&str>,
) -> Result<reqwest::RequestBuilder, Response> {
    let Some(header) = auth else {
        return Ok(builder);
    };
    let mut value = HeaderValue::from_str(header)
        .map_err(|_| ProblemDetails::unavailable(VOICE_TRANSCRIBE_PATH).into_response())?;
    value.set_sensitive(true);
    Ok(builder.header(AUTHORIZATION, value))
}

async fn get_voice_status(State(state): State<VoiceRoutesState>, uri: Uri) -> Response {
    if uri.query().is_some() {
        let mut resp = ProblemDetails::validation_field(
            VOICE_STATUS_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for voice status.",
        )
        .into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    }
    let configured = voice_is_configured(state.mode, &state.config);
    json_ok(
        StatusCode::OK,
        &VoiceStatusResponse {
            configured,
            mode: state.mode.as_str().to_owned(),
            cleanup_enabled: configured && !state.config.cleanup_model.trim().is_empty(),
        },
    )
}

async fn transcribe_voice(
    State(state): State<VoiceRoutesState>,
    uri: Uri,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let query = match parse_transcribe_query(uri.query()) {
        Ok(q) => q,
        Err(mut resp) => {
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    if state.mode != Mode::Live {
        let mut resp = ProblemDetails::forbidden(ForbiddenCode::Forbidden, VOICE_TRANSCRIBE_PATH)
            .into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    }

    let Some(endpoint) = state.config.validated_endpoint().map(str::to_owned) else {
        let mut resp = ProblemDetails::unavailable(VOICE_TRANSCRIBE_PATH).into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    };

    let audio = match body {
        Ok(bytes) => bytes,
        Err(_) => {
            let mut resp = ProblemDetails::validation_field(
                VOICE_TRANSCRIBE_PATH,
                "$body",
                "payload_too_large",
                "Audio clip must be a valid WAV payload up to 4 MiB.",
            )
            .into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    if audio.len() > MAX_AUDIO_BYTES || !is_valid_wav_header(&audio) {
        let mut resp = ProblemDetails::validation_field(
            VOICE_TRANSCRIBE_PATH,
            "$body",
            "invalid_audio",
            "Request body must be a valid RIFF/WAVE audio payload up to 4 MiB.",
        )
        .into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    }

    let auth_header = match resolve_voice_auth(&state.config, &endpoint) {
        Ok(header) => header,
        Err(_) => {
            let mut resp = ProblemDetails::unavailable(VOICE_TRANSCRIBE_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    let timeout = if query.preview {
        PREVIEW_TIMEOUT
    } else {
        FINAL_TIMEOUT
    };
    let client = match build_voice_client(timeout) {
        Ok(c) => c,
        Err(mut resp) => {
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    let audio_b64 = base64::engine::general_purpose::STANDARD.encode(&audio);
    let stt_url = format!("{endpoint}/v1/audio/transcriptions");
    let stt_req = match attach_auth_header(client.post(&stt_url), auth_header.as_deref()) {
        Ok(req) => req.json(&SttUpstreamRequest {
            purpose: "stt",
            format: "wav",
            is_final: true,
            route: state.config.stt_route.as_deref(),
            audio_b64,
        }),
        Err(mut resp) => {
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    let stt_resp = match stt_req.send().await {
        Ok(resp) if resp.status().is_success() => resp,
        Ok(_) | Err(_) => {
            let mut resp = ProblemDetails::unavailable(VOICE_TRANSCRIBE_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    let stt_parsed: SttUpstreamResponse = match stt_resp.json().await {
        Ok(parsed) => parsed,
        Err(_) => {
            let mut resp = ProblemDetails::unavailable(VOICE_TRANSCRIBE_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    let raw_text = stt_parsed.text.trim().to_owned();
    if raw_text.is_empty() || query.preview || !query.cleanup {
        return json_ok(
            StatusCode::OK,
            &VoiceTranscribeResponse {
                text: raw_text.clone(),
                raw_text,
                cleaned: false,
            },
        );
    }

    let cleaned = run_cleanup_pass(
        &client,
        &endpoint,
        auth_header.as_deref(),
        &state.config.cleanup_model,
        &raw_text,
    )
    .await;

    match cleaned {
        Some(text) => json_ok(
            StatusCode::OK,
            &VoiceTranscribeResponse {
                text,
                raw_text,
                cleaned: true,
            },
        ),
        None => json_ok(
            StatusCode::OK,
            &VoiceTranscribeResponse {
                text: raw_text.clone(),
                raw_text,
                cleaned: false,
            },
        ),
    }
}

async fn run_cleanup_pass(
    client: &reqwest::Client,
    endpoint: &str,
    auth_header: Option<&str>,
    cleanup_model: &str,
    raw_text: &str,
) -> Option<String> {
    if cleanup_model.trim().is_empty() {
        return None;
    }
    let chat_url = format!("{endpoint}/v1/chat/completions");
    let req = attach_auth_header(client.post(&chat_url), auth_header)
        .ok()?
        .json(&CleanupChatRequest {
            model: cleanup_model,
            temperature: 0.0,
            stream: false,
            messages: [
                CleanupChatMessage {
                    role: "system",
                    content: DEFAULT_CLEANUP_PROMPT,
                },
                CleanupChatMessage {
                    role: "user",
                    content: raw_text,
                },
            ],
        });
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let parsed: CleanupChatResponse = resp.json().await.ok()?;
    let candidate = parsed.choices.into_iter().next()?.message?.content?;
    sanitize_cleaned_transcript(raw_text, &candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_wav_header() {
        let mut wav = vec![0u8; 44];
        wav[0..4].copy_from_slice(b"RIFF");
        wav[8..12].copy_from_slice(b"WAVE");
        assert!(is_valid_wav_header(&wav));
        assert!(!is_valid_wav_header(&wav[..43]));
        wav[8..12].copy_from_slice(b"AVI ");
        assert!(!is_valid_wav_header(&wav));
    }

    #[test]
    fn sanitizes_cleanup_output_and_rejects_runaway_text() {
        assert_eq!(
            sanitize_cleaned_transcript("um check nvda", "<think>plan</think> Check NVDA."),
            Some("Check NVDA.".to_owned())
        );
        assert_eq!(
            sanitize_cleaned_transcript("hello world", "\"Hello world.\""),
            Some("Hello world.".to_owned())
        );
        assert_eq!(sanitize_cleaned_transcript("short", &"x".repeat(500)), None);
        assert_eq!(
            sanitize_cleaned_transcript("hello", "<think>unclosed"),
            None
        );
    }
}
