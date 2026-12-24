use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use terminalq_qualification::live::{
    Capability, CostAuthorization, DataScope, LOCAL_ANVIL_DESTINATION, LiveAuthorization,
    LiveDestination, ReleaseCapabilityInventory, ReleaseSmokeRunner,
};

const USAGE: &str = "Usage: terminalq-live-smoke \
  --opt-in local-anvil-smoke \
  --capability local-anvil-adapter \
  --destination 127.0.0.1:PORT \
  --data-scope local-test-book \
  --cost no-paid-spend \
  --release-manifest PATH";

#[derive(Default)]
struct Arguments {
    opt_in: Option<String>,
    capability: Option<String>,
    destination: Option<String>,
    data_scope: Option<String>,
    cost: Option<String>,
    release_manifest: Option<String>,
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(&raw) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run(raw: &[String]) -> Result<(), String> {
    let arguments = parse_arguments(raw)?;
    let opt_in = arguments
        .opt_in
        .ok_or_else(|| "missing --opt-in".to_owned())?;
    let capability = arguments
        .capability
        .ok_or_else(|| "missing --capability".to_owned())?;
    let destination = arguments
        .destination
        .ok_or_else(|| "missing --destination".to_owned())?
        .parse::<SocketAddr>()
        .map_err(|_| "destination must be a concrete IP socket".to_owned())?;
    let data_scope = arguments
        .data_scope
        .ok_or_else(|| "missing --data-scope".to_owned())?;
    let cost = match arguments.cost.as_deref() {
        Some("no-paid-spend") => CostAuthorization::NoPaidSpend,
        Some(_) => return Err("cost must be exactly no-paid-spend".to_owned()),
        None => return Err("missing --cost".to_owned()),
    };
    let release_manifest = arguments
        .release_manifest
        .ok_or_else(|| "missing --release-manifest".to_owned())?;
    for value in [capability.as_str(), data_scope.as_str()] {
        if !is_safe_identifier(value) {
            return Err("capability and scope identifiers must use lowercase ASCII letters, digits, and hyphens".to_owned());
        }
    }

    let authorization = LiveAuthorization::default()
        .authorize_capability(Capability::new(capability))
        .authorize_destination(LiveDestination::new(LOCAL_ANVIL_DESTINATION, destination))
        .authorize_data_scope(DataScope::new(data_scope))
        .authorize_cost(cost);
    let release_inventory = ReleaseCapabilityInventory::load(Path::new(&release_manifest))
        .map_err(|error| error.to_string())?;
    let mut runner = ReleaseSmokeRunner::from_opt_in_value(Some(&opt_in));
    let evidence = runner
        .run(&authorization, &release_inventory)
        .map_err(|error| error.to_string())?;

    let unverified = if evidence.unverified_capabilities.is_empty() {
        "none".to_owned()
    } else {
        evidence
            .unverified_capabilities
            .iter()
            .map(Capability::as_str)
            .collect::<Vec<_>>()
            .join(",")
    };
    println!("status=verified");
    println!("release_id={}", evidence.release_id);
    println!(
        "capability_manifest_sha256={}",
        evidence.capability_manifest_sha256
    );
    println!("capability={}", evidence.capability.as_str());
    println!("destination={}", evidence.destination.address());
    println!("data_scope={}", evidence.data_scope.as_str());
    println!("paid_spend_microunits={}", evidence.paid_spend_microunits);
    println!("unverified={unverified}");
    Ok(())
}

fn parse_arguments(raw: &[String]) -> Result<Arguments, String> {
    let mut parsed = Arguments::default();
    let mut index = 0;
    while index < raw.len() {
        let flag = raw[index].as_str();
        index += 1;
        let value = raw
            .get(index)
            .ok_or_else(|| "every option requires a value".to_owned())?
            .clone();
        index += 1;
        match flag {
            "--opt-in" if parsed.opt_in.is_none() => parsed.opt_in = Some(value),
            "--capability" if parsed.capability.is_none() => parsed.capability = Some(value),
            "--destination" if parsed.destination.is_none() => parsed.destination = Some(value),
            "--data-scope" if parsed.data_scope.is_none() => parsed.data_scope = Some(value),
            "--cost" if parsed.cost.is_none() => parsed.cost = Some(value),
            "--release-manifest" if parsed.release_manifest.is_none() => {
                parsed.release_manifest = Some(value);
            }
            "--opt-in" | "--capability" | "--destination" | "--data-scope" | "--cost"
            | "--release-manifest" => {
                return Err("single-value option was repeated".to_owned());
            }
            _ => return Err("unknown option".to_owned()),
        }
    }
    Ok(parsed)
}

fn is_safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}
