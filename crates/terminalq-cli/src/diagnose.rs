//! `tq diagnose`: readiness, versions, mode and actionable remediation.

use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;
use terminalq_api::config::AppConfig;
use terminalq_api::health::{HealthReport, HealthStatus, LiveDependencies};

/// Startup stage reported by diagnose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupStage {
    Prepared,
    Unconfigured,
}

impl fmt::Display for StartupStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartupStage::Prepared => f.write_str("prepared"),
            StartupStage::Unconfigured => f.write_str("unconfigured"),
        }
    }
}

/// Safe diagnose report; it checks metadata only and never reads private data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnoseReport {
    pub stage: StartupStage,
    pub mode: &'static str,
    pub application_version: &'static str,
    pub schema_version: u32,
    pub remediation: Option<String>,
}

fn parse_health_response_is_ready(raw: &[u8], mode: &str, instance_id: &str) -> bool {
    let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        return false;
    };
    let Ok(head) = std::str::from_utf8(&raw[..split]) else {
        return false;
    };
    let mut lines = head.split("\r\n");
    let Some(status_line) = lines.next() else {
        return false;
    };
    let mut status_parts = status_line.split_whitespace();
    let Some(version) = status_parts.next() else {
        return false;
    };
    let Some(code) = status_parts.next() else {
        return false;
    };
    if !version.starts_with("HTTP/1.") || code != "200" {
        return false;
    }
    let has_json_content_type = lines.any(|line| {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        if !name.trim().eq_ignore_ascii_case("content-type") {
            return false;
        }
        value
            .split(';')
            .next()
            .map(str::trim)
            .is_some_and(|media_type| media_type.eq_ignore_ascii_case("application/json"))
    });
    if !has_json_content_type {
        return false;
    }
    let body = &raw[split + 4..];
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    payload.get("status").and_then(serde_json::Value::as_str) == Some("ok")
        && payload.get("mode").and_then(serde_json::Value::as_str) == Some(mode)
        && payload
            .get("instance_id")
            .and_then(serde_json::Value::as_str)
            == Some(instance_id)
}

fn running_terminalq_is_ready(port: u16, mode: &str, instance_id: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(100),
    ) else {
        return false;
    };
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    let request = "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = Vec::new();
    let mut buffer = [0u8; 512];
    while response.len() < 16_384 {
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        let _ = stream.set_read_timeout(Some(deadline - now));
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => response.extend_from_slice(&buffer[..count]),
            Err(_) => return false,
        }
    }
    parse_health_response_is_ready(&response, mode, instance_id)
}

/// Computes the diagnose report from filesystem metadata and mode settings.
pub fn diagnose(config: &AppConfig, live: &LiveDependencies, port: u16) -> DiagnoseReport {
    let report = HealthReport::for_config(config, live);
    let bind_error = TcpListener::bind(("127.0.0.1", port)).err();
    let port_available = bind_error.is_none();
    let instance_id = terminalq_api::health::instance_identity(config);
    let running = !port_available
        && bind_error
            .as_ref()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::AddrInUse)
        && running_terminalq_is_ready(port, config.mode.as_str(), &instance_id);
    let stage = if report.status == HealthStatus::Ok && (port_available || running) {
        StartupStage::Prepared
    } else {
        StartupStage::Unconfigured
    };
    let remediation = match stage {
        StartupStage::Prepared if running => Some(format!(
            "TerminalQ is already running on http://127.0.0.1:{port}; use the existing instance."
        )),
        StartupStage::Prepared => None,
        StartupStage::Unconfigured if report.status == HealthStatus::Ok => Some(match bind_error {
            Some(error) if error.kind() == std::io::ErrorKind::AddrInUse => format!(
                "Port 127.0.0.1:{port} is already in use; stop the process using it or run `tq start --port <free-port>`."
            ),
            Some(error) => format!(
                "Cannot bind 127.0.0.1:{port}: {error}; check loopback binding permissions or choose another port."
            ),
            None => format!("Port 127.0.0.1:{port} is unavailable; choose another port."),
        }),
        StartupStage::Unconfigured => report.primary_remediation().map(str::to_owned),
    };
    DiagnoseReport {
        stage,
        mode: config.mode.as_str(),
        application_version: terminalq_api::health::APPLICATION_VERSION,
        schema_version: terminalq_store::STORE_SCHEMA_VERSION,
        remediation,
    }
}

/// Formats diagnose lines for terminal output.
pub fn format_report(report: &DiagnoseReport) -> Vec<String> {
    vec![
        format!("startup_stage: {}", report.stage),
        format!("application_version: {}", report.application_version),
        format!("schema_version: {}", report.schema_version),
        format!("mode: {}", report.mode),
        format!(
            "remediation: {}",
            report.remediation.as_deref().unwrap_or("none")
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::parse_health_response_is_ready;

    #[test]
    fn health_probe_accepts_only_http_200_json_with_ok_status_and_matching_identity() {
        let ok_response = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: application/json\r\n",
            "Cache-Control: no-store\r\n",
            "X-Content-Type-Options: nosniff\r\n",
            "\r\n",
            "{\"status\":\"ok\",\"mode\":\"synthetic\",\"instance_id\":\"0123456789abcdef\"}"
        );
        assert!(parse_health_response_is_ready(
            ok_response.as_bytes(),
            "synthetic",
            "0123456789abcdef"
        ));

        // Legacy `"status":"ready"` must be rejected.
        let legacy_ready = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: application/json\r\n",
            "\r\n",
            "{\"status\":\"ready\",\"mode\":\"synthetic\",\"instance_id\":\"0123456789abcdef\"}"
        );
        assert!(!parse_health_response_is_ready(
            legacy_ready.as_bytes(),
            "synthetic",
            "0123456789abcdef"
        ));

        // Non-200 status (e.g., 503) must be rejected even if the body contains `"status":"ok"`.
        let status_503 = concat!(
            "HTTP/1.1 503 Service Unavailable\r\n",
            "Content-Type: application/json\r\n",
            "\r\n",
            "{\"status\":\"ok\",\"mode\":\"synthetic\",\"instance_id\":\"0123456789abcdef\"}"
        );
        assert!(!parse_health_response_is_ready(
            status_503.as_bytes(),
            "synthetic",
            "0123456789abcdef"
        ));

        // Non-JSON content-type must be rejected.
        let wrong_ct = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/plain\r\n",
            "\r\n",
            "{\"status\":\"ok\",\"mode\":\"synthetic\",\"instance_id\":\"0123456789abcdef\"}"
        );
        assert!(!parse_health_response_is_ready(
            wrong_ct.as_bytes(),
            "synthetic",
            "0123456789abcdef"
        ));

        // Mismatched mode or instance_id must be rejected.
        assert!(!parse_health_response_is_ready(
            ok_response.as_bytes(),
            "live",
            "0123456789abcdef"
        ));
        assert!(!parse_health_response_is_ready(
            ok_response.as_bytes(),
            "synthetic",
            "fedcba9876543210"
        ));
    }
}
