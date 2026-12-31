use std::process::Command;
use terminalq_api::config::Mode;
use terminalq_cli::privacy_admin::{AdminCommand, parse_admin_args};

fn parse(options: &[&str]) -> Result<AdminCommand, String> {
    let arguments = std::iter::once("rename-owner")
        .chain(options.iter().copied())
        .map(String::from)
        .collect::<Vec<_>>();
    parse_admin_args(&arguments).map_err(|e| e.message)
}

#[test]
fn requires_only_an_explicit_home_and_mode() {
    for options in [
        &[][..],
        &["--mode", "live"],
        &["--home", "private"],
        &["--home", "", "--mode", "live"],
        &["--home", "private", "--mode", "development"],
        &["--home", "private", "--mode", "live", "--mode", "live"],
        &[
            "--mode",
            "synthetic",
            "--home",
            "private",
            "--home",
            "private",
        ],
        &[
            "--home",
            "private",
            "--mode",
            "live",
            "--password",
            "argument_marker",
        ],
        &[
            "--home",
            "private",
            "--mode",
            "live",
            "--username=argument_marker",
        ],
        &[
            "--home",
            "private",
            "--mode",
            "live",
            "--store",
            "argument_marker",
        ],
        &["--home", "private", "--mode", "live", "--json"],
    ] {
        assert!(!parse(options).unwrap_err().contains("argument_marker"));
    }
    let AdminCommand::RenameOwner(config) =
        parse(&["--mode", "synthetic", "--home", "private"]).unwrap()
    else {
        panic!("expected an offline rename");
    };
    assert_eq!(config.mode, Mode::Synthetic);
    assert_eq!(config.home, std::path::Path::new("private"));
}

#[test]
fn a_pipe_cannot_supply_credentials_or_initialize_a_workspace() {
    let home = std::env::temp_dir().join(format!("tq-missing-rename-{}", std::process::id()));
    assert!(!home.exists());
    let result = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args(["admin", "rename-owner", "--mode", "live", "--home"])
        .arg(&home)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("local terminal"));
    assert!(result.stdout.is_empty());
    assert!(!home.exists());
}
