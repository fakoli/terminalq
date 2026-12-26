//! Opt-in live Night Wire smoke binary (`TERMINALQ_LIVE_OPT_IN=1`) emitting a
//! SHA-256-bound redacted promotion evidence receipt (PRD R014 / D008).

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use terminalq_live::live_smoke::{
    LIVE_SMOKE_COST_LABEL, LIVE_SMOKE_DESTINATION_NAME, LiveSmokeAuthorization,
    LiveSmokeCostAuthorization, LiveSmokeGate, LiveSmokeRunConfig, run_live_night_wire_smoke,
};

const USAGE: &str = "Usage: TERMINALQ_LIVE_OPT_IN=1 terminalq-live-nightwire-smoke \\\n  \
  --capability live-night-wire \\\n  \
  --destination 127.0.0.1:PORT \\\n  \
  --data-scope local-test-book \\\n  \
  --cost no-paid-spend \\\n  \
  --book PATH \\\n  \
  --model MODEL_ID \\\n  \
  [--destination-name local-anvil] \\\n  \
  [--build-id BUILD_ID] \\\n  \
  [--contract-file PATH] \\\n  \
  [--receipt-out PATH] \\\n  \
  [--unverified-capability CAP]... \\\n  \
  [--timeout-secs SECS]";

#[derive(Default)]
struct CliArgs {
    capability: Option<String>,
    destination: Option<String>,
    destination_name: Option<String>,
    data_scope: Option<String>,
    cost: Option<String>,
    book: Option<PathBuf>,
    model: Option<String>,
    build_id: Option<String>,
    contract_file: Option<PathBuf>,
    receipt_out: Option<PathBuf>,
    unverified_capabilities: Vec<String>,
    timeout_secs: Option<u64>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    match run_cli(&raw).await {
        Ok(receipt_json) => {
            println!("{receipt_json}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

async fn run_cli(raw: &[String]) -> Result<String, String> {
    // Default-deny opt-in check reads ONLY TERMINALQ_LIVE_OPT_IN; ambient
    // *_API_KEY variables are ignored and never authorize execution.
    let gate = LiveSmokeGate::from_process_env();
    let args = parse_args(raw)?;

    let mut authorization = LiveSmokeAuthorization::default();
    if let Some(capability) = args.capability {
        authorization = authorization.authorize_capability(capability);
    }
    if let Some(dest_str) = args.destination {
        let addr = dest_str
            .parse::<SocketAddr>()
            .map_err(|_| "destination must be a concrete 127.0.0.1:PORT socket".to_owned())?;
        let name = args
            .destination_name
            .unwrap_or_else(|| LIVE_SMOKE_DESTINATION_NAME.to_owned());
        authorization = authorization.authorize_destination(name, addr);
    }
    if let Some(data_scope) = args.data_scope {
        authorization = authorization.authorize_data_scope(data_scope);
    }
    if let Some(cost_str) = args.cost {
        let cost = match cost_str.as_str() {
            LIVE_SMOKE_COST_LABEL => LiveSmokeCostAuthorization::NoPaidSpend,
            _ => LiveSmokeCostAuthorization::PaidSpend {
                maximum_microunits: 1,
            },
        };
        authorization = authorization.authorize_cost(cost);
    }

    // Fail closed on gate/authorization BEFORE requiring or touching book files
    // or opening any network socket.
    gate.validate(&authorization)
        .map_err(|err| err.to_string())?;

    let book_path = args.book.ok_or_else(|| "missing --book".to_owned())?;
    let model_id = args.model.ok_or_else(|| "missing --model".to_owned())?;

    let mut config = LiveSmokeRunConfig::new(authorization, book_path, model_id);
    if let Some(build_id) = args.build_id {
        config = config.with_build_id(build_id);
    }
    if let Some(contract_file) = args.contract_file {
        config = config.with_contract_path(contract_file);
    }
    if let Some(receipt_out) = args.receipt_out {
        config = config.with_receipt_output_path(receipt_out);
    }
    if !args.unverified_capabilities.is_empty() {
        config = config.with_extra_unverified_capabilities(args.unverified_capabilities);
    }
    if let Some(secs) = args.timeout_secs {
        if secs == 0 || secs > 120 {
            return Err("timeout-secs must be between 1 and 120".to_owned());
        }
        config = config.with_per_agent_timeout(Duration::from_secs(secs));
    }

    let receipt = run_live_night_wire_smoke(&gate, &config)
        .await
        .map_err(|err| err.to_string())?;
    receipt.to_pretty_json().map_err(|err| err.to_string())
}

fn parse_args(raw: &[String]) -> Result<CliArgs, String> {
    let mut parsed = CliArgs::default();
    let mut idx = 0;
    while idx < raw.len() {
        let flag = raw[idx].as_str();
        idx += 1;
        let value = raw
            .get(idx)
            .ok_or_else(|| format!("option {flag} requires a value"))?
            .clone();
        idx += 1;
        match flag {
            "--capability" if parsed.capability.is_none() => parsed.capability = Some(value),
            "--destination" if parsed.destination.is_none() => parsed.destination = Some(value),
            "--destination-name" if parsed.destination_name.is_none() => {
                parsed.destination_name = Some(value);
            }
            "--data-scope" if parsed.data_scope.is_none() => parsed.data_scope = Some(value),
            "--cost" if parsed.cost.is_none() => parsed.cost = Some(value),
            "--book" if parsed.book.is_none() => parsed.book = Some(PathBuf::from(value)),
            "--model" if parsed.model.is_none() => parsed.model = Some(value),
            "--build-id" if parsed.build_id.is_none() => parsed.build_id = Some(value),
            "--contract-file" if parsed.contract_file.is_none() => {
                parsed.contract_file = Some(PathBuf::from(value));
            }
            "--receipt-out" if parsed.receipt_out.is_none() => {
                parsed.receipt_out = Some(PathBuf::from(value));
            }
            "--unverified-capability" => parsed.unverified_capabilities.push(value),
            "--timeout-secs" if parsed.timeout_secs.is_none() => {
                let secs = value
                    .parse::<u64>()
                    .map_err(|_| "timeout-secs must be an unsigned integer".to_owned())?;
                parsed.timeout_secs = Some(secs);
            }
            "--capability" | "--destination" | "--destination-name" | "--data-scope" | "--cost"
            | "--book" | "--model" | "--build-id" | "--contract-file" | "--receipt-out"
            | "--timeout-secs" => {
                return Err(format!("single-value option {flag} was repeated"));
            }
            _ => return Err("unknown option".to_owned()),
        }
    }
    Ok(parsed)
}
