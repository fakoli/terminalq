//! Read-only MCP (Model Context Protocol) JSON-RPC 2.0 client bridge supporting
//! both HTTP/Streamable-HTTP and local stdio MCP servers.
//!
//! Enforces strict safety bounds:
//! - HTTP MCP endpoints pass through [`crate::bot_egress`] (respecting
//!   `allow_loopback` for operator-configured local MCP servers and full
//!   SSRF + per-bot domain policy for remote HTTPS MCP servers).
//! - Stdio MCP servers launch with a stripped, allowlisted environment (zero
//!   ambient `*_API_KEY`/`*_SECRET`/`*_TOKEN` leakage), bounded execution time,
//!   and guaranteed child-process kill on timeout or drop.
//! - Per-MCP `allowed_tools` allowlist and read-only annotation checks prevent
//!   unauthorized or destructive tool invocation.

#![forbid(unsafe_code)]

use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bot_egress::{
    BotEgressPolicy, build_hardened_client_for_target, evaluate_url_against_policy,
};

/// Maximum response payload bytes accepted from an MCP server (512 KiB).
pub const MAX_MCP_RESPONSE_BYTES: usize = 512 * 1024;
/// Maximum extracted text returned to the bot from a single MCP tool call (12 KiB).
pub const MAX_MCP_TOOL_OUTPUT_CHARS: usize = 12_000;
/// Minimum/maximum configurable timeout for MCP tool calls.
pub const MIN_MCP_TIMEOUT_MS: u64 = 1_000;
pub const MAX_MCP_TIMEOUT_MS: u64 = 30_000;
/// Protocol version announced during MCP `initialize`.
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Supported MCP transport kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    Http,
    Stdio,
}

impl McpTransport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Stdio => "stdio",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "http" => Some(Self::Http),
            "stdio" => Some(Self::Stdio),
            _ => None,
        }
    }
}

/// Operator-configured MCP server entry from the extensions catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    pub transport: McpTransport,
    /// HTTPS/loopback URL for `Http`, or executable path/name for `Stdio`.
    pub endpoint_or_command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional explicit allowlist of MCP tool names. Empty means all discovered read-only tools.
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// When true, tools declaring `destructiveHint: true` or `readOnlyHint: false` are blocked.
    #[serde(default = "default_true")]
    pub read_only: bool,
    /// Permits `http://127.0.0.1:<port>` for operator-configured local MCP servers.
    #[serde(default = "default_true")]
    pub allow_loopback: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

const fn default_true() -> bool {
    true
}

const fn default_timeout_ms() -> u64 {
    10_000
}

/// Discovered MCP tool metadata from `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
}

/// Sanitized output of a single MCP `tools/call` invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolCallOutput {
    pub mcp_id: String,
    pub tool_name: String,
    pub is_error: bool,
    pub text: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpBridgeError {
    pub code: &'static str,
    pub message: String,
}

impl McpBridgeError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for McpBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for McpBridgeError {}

fn clamped_timeout(ms: u64) -> Duration {
    Duration::from_millis(ms.clamp(MIN_MCP_TIMEOUT_MS, MAX_MCP_TIMEOUT_MS))
}

/// Discovers tools advertised by an MCP server via `initialize` + `tools/list`.
pub async fn discover_mcp_tools(
    config: &McpServerConfig,
    egress_policy: &BotEgressPolicy,
) -> Result<Vec<McpToolInfo>, McpBridgeError> {
    let raw_list = match config.transport {
        McpTransport::Http => {
            let init_req = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "terminalq", "version": "0.1.0" }
                }
            });
            let (_, session_id) = http_jsonrpc_call(config, egress_policy, &init_req, None).await?;

            let list_req = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            });
            let (resp, _) =
                http_jsonrpc_call(config, egress_policy, &list_req, session_id.as_deref()).await?;
            resp
        }
        McpTransport::Stdio => {
            let cfg = config.clone();
            tokio::task::spawn_blocking(move || stdio_discover_blocking(&cfg))
                .await
                .map_err(|_| McpBridgeError::new("mcp_task_failed", "MCP stdio task failed."))??
        }
    };

    parse_tools_list_result(&raw_list, config)
}

/// Invokes a single MCP tool via `initialize` + `tools/call` with allowlist enforcement.
pub async fn call_mcp_tool(
    config: &McpServerConfig,
    tool_name: &str,
    arguments: Value,
    egress_policy: &BotEgressPolicy,
) -> Result<McpToolCallOutput, McpBridgeError> {
    let clean_name = tool_name.trim();
    if clean_name.is_empty() || clean_name.len() > 128 {
        return Err(McpBridgeError::new(
            "invalid_tool_name",
            "MCP tool name is empty or too long.",
        ));
    }
    if !config.allowed_tools.is_empty()
        && !config
            .allowed_tools
            .iter()
            .any(|allowed| allowed == clean_name)
    {
        return Err(McpBridgeError::new(
            "mcp_tool_not_allowed",
            format!(
                "Tool '{clean_name}' is not in the allowlist for MCP '{}'.",
                config.name
            ),
        ));
    }

    let started = Instant::now();
    let args_obj = if arguments.is_object() {
        arguments
    } else {
        json!({})
    };

    let result_val = match config.transport {
        McpTransport::Http => {
            let init_req = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "terminalq", "version": "0.1.0" }
                }
            });
            let (_, session_id) = http_jsonrpc_call(config, egress_policy, &init_req, None).await?;

            // When read_only is enforced, fail closed: tools/list must succeed,
            // include the exact tool, and declare readOnlyHint == true (non-destructive).
            if config.read_only {
                let list_req = json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/list",
                    "params": {}
                });
                let (list_resp, _) =
                    http_jsonrpc_call(config, egress_policy, &list_req, session_id.as_deref())
                        .await
                        .map_err(|err| {
                            McpBridgeError::new(
                                "mcp_readonly_verification_failed",
                                format!(
                                    "Read-only policy requires successful tools/list verification before calling '{clean_name}': {}",
                                    err.message
                                ),
                            )
                        })?;
                verify_tool_readonly_annotations(&list_resp, clean_name)?;
            }

            let call_req = json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": clean_name,
                    "arguments": args_obj
                }
            });
            let (resp, _) =
                http_jsonrpc_call(config, egress_policy, &call_req, session_id.as_deref()).await?;
            resp
        }
        McpTransport::Stdio => {
            let cfg = config.clone();
            let tool = clean_name.to_owned();
            tokio::task::spawn_blocking(move || stdio_call_blocking(&cfg, &tool, &args_obj))
                .await
                .map_err(|_| McpBridgeError::new("mcp_task_failed", "MCP stdio task failed."))??
        }
    };

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (text, is_error) = extract_mcp_call_text(&result_val);
    Ok(McpToolCallOutput {
        mcp_id: config.id.clone(),
        tool_name: clean_name.to_owned(),
        is_error,
        text,
        elapsed_ms,
    })
}

async fn http_jsonrpc_call(
    config: &McpServerConfig,
    egress_policy: &BotEgressPolicy,
    payload: &Value,
    session_id: Option<&str>,
) -> Result<(Value, Option<String>), McpBridgeError> {
    let target = evaluate_url_against_policy(
        &config.endpoint_or_command,
        egress_policy,
        config.allow_loopback,
    )
    .map_err(|denial| McpBridgeError::new(denial.code, denial.message))?;

    let timeout = clamped_timeout(config.timeout_ms);
    let client = build_hardened_client_for_target(&target, timeout, None)
        .await
        .map_err(|denial| McpBridgeError::new(denial.code, denial.message))?;

    let mut req = client
        .post(target.url.clone())
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(payload);
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }

    let response = req
        .send()
        .await
        .map_err(|_| McpBridgeError::new("mcp_transport_error", "Could not reach MCP endpoint."))?;

    let status = response.status();
    let returned_session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        McpBridgeError::new("mcp_read_error", "Failed to read MCP HTTP response body.")
    })? {
        if bytes.len().saturating_add(chunk.len()) > MAX_MCP_RESPONSE_BYTES {
            return Err(McpBridgeError::new(
                "mcp_response_too_large",
                "MCP response exceeded 512 KiB size limit.",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        return Err(McpBridgeError::new(
            "mcp_http_error",
            format!("MCP server returned HTTP {}.", status.as_u16()),
        ));
    }

    let body_text = std::str::from_utf8(&bytes).map_err(|_| {
        McpBridgeError::new("mcp_invalid_utf8", "MCP response was not valid UTF-8.")
    })?;

    let parsed = if content_type.contains("text/event-stream") {
        parse_sse_jsonrpc_message(body_text)?
    } else {
        serde_json::from_str::<Value>(body_text).map_err(|_| {
            McpBridgeError::new("mcp_invalid_json", "MCP server returned malformed JSON.")
        })?
    };

    if let Some(err_obj) = parsed.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP JSON-RPC error");
        return Err(McpBridgeError::new("mcp_rpc_error", msg));
    }

    let result = parsed
        .get("result")
        .cloned()
        .ok_or_else(|| McpBridgeError::new("mcp_missing_result", "MCP response missing result."))?;

    Ok((result, returned_session))
}

fn parse_sse_jsonrpc_message(raw: &str) -> Result<Value, McpBridgeError> {
    let mut last_valid: Option<Value> = None;
    for line in raw.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            let trimmed = data.trim();
            if trimmed.is_empty() || trimmed == "[DONE]" {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if val.get("result").is_some() || val.get("error").is_some() {
                    last_valid = Some(val);
                }
            }
        }
    }
    last_valid.ok_or_else(|| {
        McpBridgeError::new(
            "mcp_invalid_sse",
            "No JSON-RPC result frame found in MCP SSE stream.",
        )
    })
}

/// Environment variable containing a comma-separated operator allowlist of
/// approved stdio MCP executables (exact binary names like `uvx` or absolute
/// paths like `/usr/local/bin/my-mcp`). Empty/unset fails closed so browser
/// clients cannot execute arbitrary host binaries.
pub const ENV_MCP_STDIO_ALLOWLIST: &str = "TERMINALQ_MCP_STDIO_ALLOWLIST";

/// Validates that a stdio MCP executable is syntactically safe and explicitly
/// permitted by the operator's `TERMINALQ_MCP_STDIO_ALLOWLIST`.
pub fn validate_stdio_executable_allowed(exe: &str) -> Result<(), McpBridgeError> {
    let raw_allowlist = std::env::var(ENV_MCP_STDIO_ALLOWLIST).unwrap_or_default();
    let allowlist: Vec<&str> = raw_allowlist
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    validate_stdio_executable_against(exe, &allowlist)
}

fn validate_stdio_executable_against(exe: &str, allowlist: &[&str]) -> Result<(), McpBridgeError> {
    let trimmed = exe.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains("..")
    {
        return Err(McpBridgeError::new(
            "invalid_command",
            "MCP stdio command is empty or contains disallowed characters.",
        ));
    }

    if allowlist.is_empty() {
        return Err(McpBridgeError::new(
            "mcp_stdio_not_allowed",
            "Stdio MCP execution is disabled until executables are explicitly allowlisted via TERMINALQ_MCP_STDIO_ALLOWLIST.",
        ));
    }

    let is_path = trimmed.contains('/') || trimmed.contains('\\');
    let allowed = allowlist.iter().any(|entry| {
        if entry.contains('/') || entry.contains('\\') {
            *entry == trimmed
        } else {
            !is_path && *entry == trimmed
        }
    });
    if !allowed {
        return Err(McpBridgeError::new(
            "mcp_stdio_not_allowed",
            format!("Stdio executable '{trimmed}' is not in TERMINALQ_MCP_STDIO_ALLOWLIST."),
        ));
    }
    Ok(())
}

fn sanitized_stdio_command_with_allowlist(
    config: &McpServerConfig,
    allowlist: Option<&[&str]>,
) -> Result<Command, McpBridgeError> {
    let exe = config.endpoint_or_command.trim();
    match allowlist {
        Some(list) => validate_stdio_executable_against(exe, list)?,
        None => validate_stdio_executable_allowed(exe)?,
    }
    let mut cmd = Command::new(exe);
    cmd.args(&config.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear();

    // Pass strictly non-secret runtime basics (never API keys or tokens).
    for key in ["PATH", "HOME", "LANG", "LC_ALL", "TERM", "USER"] {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    Ok(cmd)
}

fn stdio_exchange(
    config: &McpServerConfig,
    messages: &[Value],
    expect_id: i64,
) -> Result<Value, McpBridgeError> {
    stdio_exchange_with_allowlist(config, messages, expect_id, None)
}

fn stdio_exchange_with_allowlist(
    config: &McpServerConfig,
    messages: &[Value],
    expect_id: i64,
    allowlist: Option<&[&str]>,
) -> Result<Value, McpBridgeError> {
    let mut child = sanitized_stdio_command_with_allowlist(config, allowlist)?
        .spawn()
        .map_err(|err| {
            McpBridgeError::new(
                "mcp_spawn_failed",
                format!("Could not launch stdio MCP command: {err}"),
            )
        })?;

    let timeout = clamped_timeout(config.timeout_ms);
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| McpBridgeError::new("mcp_io_error", "Failed to open MCP stdin."))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| McpBridgeError::new("mcp_io_error", "Failed to open MCP stdout."))?;

    for msg in messages {
        let mut line = serde_json::to_string(msg)
            .map_err(|_| McpBridgeError::new("mcp_encode_error", "Failed to encode JSON-RPC."))?;
        line.push('\n');
        if stdin.write_all(line.as_bytes()).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(McpBridgeError::new(
                "mcp_write_failed",
                "Failed writing JSON-RPC request to stdio MCP.",
            ));
        }
    }
    let _ = stdin.flush();
    drop(stdin);

    let (tx, rx) = mpsc::channel::<Result<Value, McpBridgeError>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut total_read = 0usize;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    let _ = tx.send(Err(McpBridgeError::new(
                        "mcp_eof",
                        "Stdio MCP exited before sending expected response.",
                    )));
                    break;
                }
                Ok(n) => {
                    total_read = total_read.saturating_add(n);
                    if total_read > MAX_MCP_RESPONSE_BYTES {
                        let _ = tx.send(Err(McpBridgeError::new(
                            "mcp_response_too_large",
                            "Stdio MCP output exceeded 512 KiB limit.",
                        )));
                        break;
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                        if val.get("id").and_then(Value::as_i64) == Some(expect_id) {
                            let _ = tx.send(Ok(val));
                            break;
                        }
                    }
                }
                Err(_) => {
                    let _ = tx.send(Err(McpBridgeError::new(
                        "mcp_read_error",
                        "Failed reading from stdio MCP stdout.",
                    )));
                    break;
                }
            }
        }
    });

    let recv = rx.recv_timeout(timeout);
    let _ = child.kill();
    let _ = child.wait();

    let parsed = match recv {
        Ok(Ok(val)) => val,
        Ok(Err(err)) => return Err(err),
        Err(_) => {
            return Err(McpBridgeError::new(
                "mcp_timeout",
                format!("Stdio MCP timed out after {}ms.", timeout.as_millis()),
            ));
        }
    };

    if let Some(err_obj) = parsed.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP JSON-RPC error");
        return Err(McpBridgeError::new("mcp_rpc_error", msg));
    }

    parsed
        .get("result")
        .cloned()
        .ok_or_else(|| McpBridgeError::new("mcp_missing_result", "MCP response missing result."))
}

fn stdio_discover_blocking(config: &McpServerConfig) -> Result<Value, McpBridgeError> {
    let msgs = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "terminalq", "version": "0.1.0" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
    ];
    stdio_exchange(config, &msgs, 2)
}

fn stdio_call_blocking(
    config: &McpServerConfig,
    tool_name: &str,
    arguments: &Value,
) -> Result<Value, McpBridgeError> {
    if config.read_only {
        let list_res = stdio_discover_blocking(config).map_err(|err| {
            McpBridgeError::new(
                "mcp_readonly_verification_failed",
                format!(
                    "Read-only policy requires successful tools/list verification before calling '{tool_name}': {}",
                    err.message
                ),
            )
        })?;
        verify_tool_readonly_annotations(&list_res, tool_name)?;
    }
    let msgs = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "terminalq", "version": "0.1.0" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments
            }
        }),
    ];
    stdio_exchange(config, &msgs, 3)
}

fn parse_tools_list_result(
    result: &Value,
    config: &McpServerConfig,
) -> Result<Vec<McpToolInfo>, McpBridgeError> {
    let tools_arr = result
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            McpBridgeError::new(
                "mcp_invalid_tools_list",
                "MCP tools/list response missing 'tools' array.",
            )
        })?;

    let mut out = Vec::new();
    for item in tools_arr.iter().take(64) {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !config.allowed_tools.is_empty()
            && !config.allowed_tools.iter().any(|allowed| allowed == name)
        {
            continue;
        }
        let annotations = item.get("annotations");
        let read_only_hint = annotations
            .and_then(|a| a.get("readOnlyHint"))
            .and_then(Value::as_bool);
        let destructive_hint = annotations
            .and_then(|a| a.get("destructiveHint"))
            .and_then(Value::as_bool);
        if config.read_only && (destructive_hint == Some(true) || read_only_hint != Some(true)) {
            continue;
        }
        out.push(McpToolInfo {
            name: name.to_owned(),
            description: item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(300)
                .collect(),
            input_schema: item
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
            read_only_hint,
            destructive_hint,
        });
    }
    Ok(out)
}

fn verify_tool_readonly_annotations(
    list_result: &Value,
    tool_name: &str,
) -> Result<(), McpBridgeError> {
    let tools = list_result
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            McpBridgeError::new(
                "mcp_readonly_verification_failed",
                "MCP tools/list response missing 'tools' array during read-only check.",
            )
        })?;
    let Some(item) = tools
        .iter()
        .find(|item| item.get("name").and_then(Value::as_str) == Some(tool_name))
    else {
        return Err(McpBridgeError::new(
            "mcp_write_tool_blocked",
            format!(
                "MCP tool '{tool_name}' was not declared in tools/list and is blocked by read-only policy."
            ),
        ));
    };
    let annotations = item.get("annotations");
    let destructive = annotations
        .and_then(|a| a.get("destructiveHint"))
        .and_then(Value::as_bool);
    let read_only = annotations
        .and_then(|a| a.get("readOnlyHint"))
        .and_then(Value::as_bool);
    if destructive == Some(true) || read_only != Some(true) {
        return Err(McpBridgeError::new(
            "mcp_write_tool_blocked",
            format!(
                "MCP tool '{tool_name}' does not declare readOnlyHint=true (non-destructive) and is blocked by read-only policy."
            ),
        ));
    }
    Ok(())
}

fn extract_mcp_call_text(result: &Value) -> (String, bool) {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for item in content {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(text.to_owned());
            } else if let Some(uri) = item.get("uri").and_then(Value::as_str) {
                parts.push(format!("[resource: {uri}]"));
            }
        }
    }
    let combined = if parts.is_empty() {
        serde_json::to_string_pretty(result).unwrap_or_default()
    } else {
        parts.join("\n")
    };
    let truncated: String = combined.chars().take(MAX_MCP_TOOL_OUTPUT_CHARS).collect();
    (truncated, is_error)
}

#[cfg(test)]
fn stdio_discover_with_allowlist(
    config: &McpServerConfig,
    allowlist: &[&str],
) -> Result<Vec<McpToolInfo>, McpBridgeError> {
    let msgs = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "terminalq", "version": "0.1.0" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
    ];
    let raw_list = stdio_exchange_with_allowlist(config, &msgs, 2, Some(allowlist))?;
    parse_tools_list_result(&raw_list, config)
}

#[cfg(test)]
fn stdio_call_with_allowlist(
    config: &McpServerConfig,
    tool_name: &str,
    arguments: &Value,
    allowlist: &[&str],
) -> Result<McpToolCallOutput, McpBridgeError> {
    if config.read_only {
        let list_msgs = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "terminalq", "version": "0.1.0" }
                }
            }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        ];
        let list_res = stdio_exchange_with_allowlist(config, &list_msgs, 2, Some(allowlist))?;
        verify_tool_readonly_annotations(&list_res, tool_name)?;
    }
    let call_msgs = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "terminalq", "version": "0.1.0" }
            }
        }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": tool_name, "arguments": arguments }
        }),
    ];
    let raw = stdio_exchange_with_allowlist(config, &call_msgs, 3, Some(allowlist))?;
    let (text, is_error) = extract_mcp_call_text(&raw);
    Ok(McpToolCallOutput {
        mcp_id: config.id.clone(),
        tool_name: tool_name.to_owned(),
        text,
        is_error,
        elapsed_ms: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::net::TcpListener;

    async fn mock_mcp_handler(Json(req): Json<Value>) -> Json<Value> {
        let id = req.get("id").cloned().unwrap_or(json!(1));
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "initialize" => Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "mock-mcp", "version": "1.0.0" }
                }
            })),
            "tools/list" => Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "ping_price",
                            "description": "Returns mock spot price",
                            "inputSchema": { "type": "object", "properties": { "symbol": { "type": "string" } } },
                            "annotations": { "readOnlyHint": true, "destructiveHint": false }
                        },
                        {
                            "name": "delete_everything",
                            "description": "Destructive tool",
                            "inputSchema": { "type": "object" },
                            "annotations": { "readOnlyHint": false, "destructiveHint": true }
                        }
                    ]
                }
            })),
            "tools/call" => {
                let sym = req["params"]["arguments"]["symbol"]
                    .as_str()
                    .unwrap_or("NONE");
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("Spot price for {sym}: 142.50 USD") }],
                        "isError": false
                    }
                }))
            }
            _ => Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "Method not found" }
            })),
        }
    }

    #[tokio::test]
    async fn http_mcp_discovers_calls_and_blocks_destructive_tools() {
        let app = Router::new().route("/mcp", post(mock_mcp_handler));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = McpServerConfig {
            id: "mcp_mock".to_owned(),
            name: "Mock MCP".to_owned(),
            transport: McpTransport::Http,
            endpoint_or_command: format!("http://{addr}/mcp"),
            args: Vec::new(),
            allowed_tools: Vec::new(),
            read_only: true,
            allow_loopback: true,
            timeout_ms: 5_000,
        };
        let policy = BotEgressPolicy::local_only();

        let tools = discover_mcp_tools(&cfg, &policy)
            .await
            .expect("discover succeeds");
        assert_eq!(tools.len(), 1, "destructive tool must be filtered out");
        assert_eq!(tools[0].name, "ping_price");

        let out = call_mcp_tool(&cfg, "ping_price", json!({"symbol": "PINS"}), &policy)
            .await
            .expect("call succeeds");
        assert!(!out.is_error);
        assert!(out.text.contains("142.50 USD"));

        let blocked = call_mcp_tool(&cfg, "delete_everything", json!({}), &policy)
            .await
            .expect_err("destructive tool must be blocked");
        assert_eq!(blocked.code, "mcp_write_tool_blocked");

        // Undeclared / differently-cased tool must fail closed under read_only = true.
        let undeclared = call_mcp_tool(&cfg, "PING_PRICE", json!({}), &policy)
            .await
            .expect_err("case-mismatched/undeclared tool must fail closed");
        assert_eq!(undeclared.code, "mcp_write_tool_blocked");

        // Tool with omitted annotations must also fail closed under read_only = true.
        let unannotated_list = json!({
            "tools": [{ "name": "mystery_tool", "description": "no annotations" }]
        });
        let unannotated_err = verify_tool_readonly_annotations(&unannotated_list, "mystery_tool")
            .expect_err("omitted readOnlyHint must fail closed");
        assert_eq!(unannotated_err.code, "mcp_write_tool_blocked");

        server.abort();
    }

    #[tokio::test]
    async fn stdio_mcp_requires_allowlist_and_discovers_safely_when_allowlisted() {
        let script = r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    mid = req.get("id")
    m = req.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}), flush=True)
    elif m == "tools/list":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"tools":[{"name":"echo_note","description":"Echoes note","annotations":{"readOnlyHint":True}}]}}), flush=True)
    elif m == "tools/call":
        note = req["params"]["arguments"].get("note","")
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"content":[{"type":"text","text":"ECHO:" + note}]}}), flush=True)
"#;
        let cfg = McpServerConfig {
            id: "mcp_stdio_test".to_owned(),
            name: "Stdio Test".to_owned(),
            transport: McpTransport::Stdio,
            endpoint_or_command: "python3".to_owned(),
            args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()],
            allowed_tools: vec!["echo_note".to_owned()],
            read_only: true,
            allow_loopback: true,
            timeout_ms: 5_000,
        };
        // Without TERMINALQ_MCP_STDIO_ALLOWLIST, stdio execution must fail closed.
        let unallowed_err = validate_stdio_executable_allowed("sh")
            .expect_err("unallowlisted shell must be rejected");
        assert_eq!(unallowed_err.code, "mcp_stdio_not_allowed");

        // Test discovery & call using explicit allowlist helper (safe under #![forbid(unsafe_code)]).
        let tools =
            stdio_discover_with_allowlist(&cfg, &["python3"]).expect("allowlisted stdio discover");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo_note");

        let out =
            stdio_call_with_allowlist(&cfg, "echo_note", &json!({"note": "rates"}), &["python3"])
                .expect("allowlisted stdio call");
        assert_eq!(out.text, "ECHO:rates");
    }
}
