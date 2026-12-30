use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use terminalq_domain::identity::PrincipalId;
use terminalq_live::{BindingAccessMode, LiveBookQueryState, LivePortfolioStore};
use terminalq_store::startup::SEED_OWNER_PRINCIPAL_ID;

fn scratch_dir(label: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let mut path = std::env::temp_dir();
    path.push(format!(
        "tq-portfolio-import-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&path).expect("create scratch dir");
    path
}

fn run_tq(args: &[&str], extra_env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tq"));
    cmd.args(args)
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_HOME")
        .env_remove("TERMINALQ_PORT")
        .env_remove("TERMINALQ_LIVE_OPT_IN")
        .env_remove("TERMINALQ_LIVE_ENDPOINT");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("execute tq binary")
}

fn write_file(path: &Path, content: &str) {
    fs::write(path, content).expect("write fixture file");
}

const VALID_HOLDINGS_CSV: &str = "\
symbol,name,asset_class,quantity,market_value,currency,as_of
NVDA,NVIDIA Corp,single_name_equity,100,45000.00,USD,2026-01-10
VTI,Vanguard Total Stock ETF,broad_market_etf,120,30000.00,USD,2026-01-10
SGOV,iShares 0-3 Month Treasury,cash,250,25000.00,USD,2026-01-10
";

const VALID_TARGETS_JSON: &str = r#"{
  "equity_pct": 70.0,
  "fixed_income_pct": 10.0,
  "cash_pct": 20.0
}"#;

const VALID_WATCHLIST_CSV: &str = "\
symbol,priority,notes
MSFT,high,Cloud AI infrastructure
AVGO,medium,Custom silicon
";

const VALID_HOLDINGS_JSON: &str = r#"{
  "as_of": "2026-01-10",
  "currency": "USD",
  "holdings": [
    {
      "symbol": "MSFT",
      "name": "Microsoft Corp",
      "asset_class": "single_name_equity",
      "quantity": 50,
      "market_value": 21500.50
    },
    {
      "symbol": "BND",
      "name": "Vanguard Total Bond ETF",
      "asset_class": "fixed_income_etf",
      "quantity": 200,
      "market_value": 14500.00
    }
  ],
  "target_mix": {
    "equity_pct": 60.0,
    "fixed_income_pct": 30.0,
    "cash_pct": 10.0
  }
}"#;

#[test]
fn setup_and_import_preserve_missing_enrolled_live_root() {
    let home = scratch_dir("restore-live");
    let holdings = home.join("holdings.csv");
    write_file(&holdings, VALID_HOLDINGS_CSV);
    write_file(&home.join("live.accounts-required"), "1\n");

    for mut command in [
        vec!["setup"],
        vec!["portfolio", "import", "--file", holdings.to_str().unwrap()],
    ] {
        command.extend(["--home", home.to_str().unwrap()]);
        let result = run_tq(&command, &[]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("Account files are incomplete"));
        assert!(!home.join("live").exists());
    }
    fs::remove_dir_all(home).expect("remove scratch home");
}

#[test]
fn csv_import_persists_to_live_store_registers_readonly_binding_and_redacts_summary() {
    let root = scratch_dir("csv-happy");
    let home = root.join("home");
    let holdings = root.join("holdings.csv");
    let targets = root.join("targets.json");
    let watchlist = root.join("watchlist.csv");

    write_file(&holdings, VALID_HOLDINGS_CSV);
    write_file(&targets, VALID_TARGETS_JSON);
    write_file(&watchlist, VALID_WATCHLIST_CSV);

    let output = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings.to_str().unwrap(),
            "--targets",
            targets.to_str().unwrap(),
            "--watchlist",
            watchlist.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
        ],
        &[],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );

    // Summary contains safe operational metadata and read-only binding flags.
    assert!(stdout.contains("mode=live"), "stdout:\n{stdout}");
    assert!(stdout.contains("room_revision=1"), "stdout:\n{stdout}");
    assert!(stdout.contains("replayed=false"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("format=csv as_of=2026-01-10 currency=USD holdings=3 cap_eligible=1 target_mix=true watchlist=2"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("access=read_only automatic_bot_access=false automatic_room_access=false"),
        "stdout:\n{stdout}"
    );

    // Output strictly redacts raw holdings symbols, names, and monetary values.
    for forbidden in [
        "NVDA", "NVIDIA", "VTI", "SGOV", "45000", "45,000", "30000", "25000", "100000", "100,000",
        "$", "MSFT", "AVGO",
    ] {
        assert!(
            !stdout.contains(forbidden) && !stderr.contains(forbidden),
            "raw holding detail {forbidden:?} leaked in CLI output!\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    // Strict live/synthetic isolation: live/store.sqlite3 exists; synthetic/ was NEVER created.
    let live_db = home.join("live").join("store.sqlite3");
    assert!(live_db.is_file(), "expected live store at {live_db:?}");
    assert!(
        !home.join("synthetic").exists(),
        "live portfolio import must never create or touch synthetic/"
    );

    // Inspect persisted live store directly.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        let store = LivePortfolioStore::open(&live_db)
            .await
            .expect("open live store");
        let owner = PrincipalId::parse(SEED_OWNER_PRINCIPAL_ID).expect("owner id");
        let state = store.latest_import(&owner).await.expect("latest import");
        let LiveBookQueryState::Configured {
            room_revision,
            latest,
        } = state
        else {
            panic!("expected configured live portfolio book");
        };
        assert_eq!(room_revision, 1);
        assert_eq!(latest.book.valued_portfolio.holdings.len(), 3);
        assert_eq!(latest.book.valued_portfolio.total_value_cents, 10_000_000);
        assert!(latest.book.target_mix.is_some());
        assert!(latest.book.drift.is_some());
        assert_eq!(latest.book.watchlist.as_ref().unwrap().entries.len(), 2);
        assert_eq!(
            latest.service_binding.access_mode,
            BindingAccessMode::ReadOnly
        );
        assert!(!latest.service_binding.automatic_bot_access);
        assert!(!latest.service_binding.automatic_room_access);
        assert_eq!(
            latest.service_binding.owner_principal_id,
            SEED_OWNER_PRINCIPAL_ID
        );
        store.close().await;

        // Confirm zero synthetic rooms and zero bot principals/grants in SQLite.
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&live_db)
                    .read_only(true),
            )
            .await
            .expect("readonly inspect pool");
        let synthetic_rooms: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
                .fetch_one(&pool)
                .await
                .expect("query rooms");
        assert_eq!(
            synthetic_rooms, 0,
            "live DB must not contain synthetic room"
        );

        let bot_principals: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM principals WHERE kind = 'bot'")
                .fetch_one(&pool)
                .await
                .expect("query bot principals");
        assert_eq!(
            bot_principals, 0,
            "live portfolio import must not grant automatic bot access"
        );
        pool.close().await;
    });

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn json_import_with_json_output_vault_ref_and_default_live_mode() {
    let root = scratch_dir("json-happy");
    let home = root.join("home");
    let holdings = root.join("portfolio.json");
    let watchlist = root.join("watchlist.csv");

    write_file(&holdings, VALID_HOLDINGS_JSON);
    write_file(&watchlist, VALID_WATCHLIST_CSV);

    // Omit --mode (with TERMINALQ_MODE unset) to verify live default, and request --json.
    let output = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings.to_str().unwrap(),
            "--watchlist",
            watchlist.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--vault-ref",
            "vlt_live_portfolio_001",
            "--json",
        ],
        &[],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );

    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be valid JSON");
    assert_eq!(parsed["mode"], "live");
    assert_eq!(parsed["source_format"], "json");
    assert_eq!(parsed["as_of"], "2026-01-10");
    assert_eq!(parsed["currency"], "USD");
    assert_eq!(parsed["holdings_count"], 2);
    assert_eq!(parsed["cap_eligible_count"], 1);
    assert_eq!(parsed["has_target_mix"], true);
    assert_eq!(parsed["watchlist_count"], 2);
    assert_eq!(parsed["replayed"], false);
    assert_eq!(parsed["service_binding"]["access_mode"], "read_only");
    assert_eq!(parsed["service_binding"]["automatic_bot_access"], false);
    assert_eq!(parsed["service_binding"]["automatic_room_access"], false);
    assert_eq!(
        parsed["service_binding"]["vault_ref"],
        "vlt_live_portfolio_001"
    );

    // Raw holdings details must never appear in JSON summary.
    for forbidden in ["MSFT", "Microsoft", "BND", "21500", "14500", "36000"] {
        assert!(
            !stdout.contains(forbidden),
            "raw holding detail {forbidden:?} leaked in JSON summary:\n{stdout}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn idempotency_key_replays_identical_book_and_conflicts_on_different_book() {
    let root = scratch_dir("idempotency");
    let home = root.join("home");
    let holdings_a = root.join("holdings_a.csv");
    let holdings_b = root.join("holdings_b.csv");

    write_file(&holdings_a, VALID_HOLDINGS_CSV);
    write_file(
        &holdings_b,
        "\
symbol,name,asset_class,quantity,market_value,currency,as_of
NVDA,NVIDIA Corp,single_name_equity,150,67500.00,USD,2026-01-10
SGOV,iShares 0-3 Month Treasury,cash,250,25000.00,USD,2026-01-10
",
    );

    // First import with explicit key.
    let first = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings_a.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--idempotency-key",
            "import-key-2026-01-10-a",
            "--json",
        ],
        &[],
    );
    assert!(first.status.success());
    let first_json: serde_json::Value = serde_json::from_slice(&first.stdout).expect("first json");
    assert_eq!(first_json["replayed"], false);
    assert_eq!(first_json["room_revision"], 1);

    // Replay with same key and same file -> replayed=true, same import_id & revision.
    let replay = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings_a.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--idempotency-key",
            "import-key-2026-01-10-a",
            "--json",
        ],
        &[],
    );
    assert!(replay.status.success());
    let replay_json: serde_json::Value =
        serde_json::from_slice(&replay.stdout).expect("replay json");
    assert_eq!(replay_json["replayed"], true);
    assert_eq!(replay_json["import_id"], first_json["import_id"]);
    assert_eq!(replay_json["room_revision"], 1);

    // Conflicting reuse of same key with a different book -> exit non-zero + 409 conflict.
    let conflict = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings_b.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--idempotency-key",
            "import-key-2026-01-10-a",
            "--json",
        ],
        &[],
    );
    assert!(!conflict.status.success());
    assert!(
        conflict.stdout.is_empty(),
        "failed JSON run must not write to stdout"
    );
    let err_json: serde_json::Value =
        serde_json::from_slice(&conflict.stderr).expect("conflict stderr json");
    assert_eq!(err_json["ok"], false);
    assert_eq!(err_json["error"]["code"], "portfolio_import_conflict");

    // Importing updated book without explicit key refreshes binding at room_revision=2.
    let refresh = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings_b.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--json",
        ],
        &[],
    );
    assert!(refresh.status.success());
    let refresh_json: serde_json::Value =
        serde_json::from_slice(&refresh.stdout).expect("refresh json");
    assert_eq!(refresh_json["replayed"], false);
    assert_eq!(refresh_json["room_revision"], 2);
    assert_eq!(refresh_json["holdings_count"], 2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn refuses_synthetic_mode_and_synthetic_store_with_zero_writes() {
    let root = scratch_dir("synthetic-refusal");
    let home = root.join("home");
    let holdings = root.join("holdings.csv");
    write_file(&holdings, VALID_HOLDINGS_CSV);

    // Explicit --mode synthetic -> exit 2, zero writes.
    let out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "synthetic",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("synthetic"), "stderr:\n{stderr}");
    assert!(
        !home.exists(),
        "home must not be created on synthetic refusal"
    );

    // TERMINALQ_MODE=synthetic without --mode -> exit 2, zero writes.
    let env_out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
        ],
        &[("TERMINALQ_MODE", "synthetic")],
    );
    assert_eq!(env_out.status.code(), Some(2));
    assert!(
        !home.exists(),
        "home must not be created when TERMINALQ_MODE=synthetic is refused"
    );

    // Pre-existing synthetic Night Wire database placed at live/store.sqlite3 -> refused!
    let live_dir = home.join("live");
    fs::create_dir_all(&live_dir).expect("create live dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("chmod home");
        fs::set_permissions(&live_dir, fs::Permissions::from_mode(0o700)).expect("chmod live");
    }
    let poisoned_db = live_dir.join("store.sqlite3");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        terminalq_store::provision::provision_night_wire_store(&poisoned_db)
            .await
            .expect("seed synthetic store");
    });

    let before_bytes = fs::read(&poisoned_db).expect("read poisoned db before");
    let poisoned_out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--json",
        ],
        &[],
    );
    assert_eq!(poisoned_out.status.code(), Some(1));
    let err_json: serde_json::Value =
        serde_json::from_slice(&poisoned_out.stderr).expect("error json");
    assert_eq!(err_json["error"]["code"], "synthetic_store_forbidden");
    let after_bytes = fs::read(&poisoned_db).expect("read poisoned db after");
    assert_eq!(
        before_bytes, after_bytes,
        "refused import must perform zero writes to synthetic store"
    );

    // Empty/whitespace TERMINALQ_MODE fails closed like AppConfig::from_env (F8).
    let empty_env_home = root.join("home_empty_env");
    let empty_env_out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            holdings.to_str().unwrap(),
            "--home",
            empty_env_home.to_str().unwrap(),
        ],
        &[("TERMINALQ_MODE", "   ")],
    );
    assert_eq!(empty_env_out.status.code(), Some(2));
    assert!(
        !empty_env_home.exists(),
        "empty TERMINALQ_MODE must fail closed with zero writes"
    );

    // Dangling symlink at home/synthetic is rejected BEFORE creating home/live (F3).
    #[cfg(unix)]
    {
        let symlink_home = root.join("home_dangling_synthetic");
        fs::create_dir_all(&symlink_home).expect("create symlink home");
        std::os::unix::fs::symlink(
            symlink_home.join("nonexistent_target"),
            symlink_home.join("synthetic"),
        )
        .expect("create dangling synthetic symlink");
        let symlink_out = run_tq(
            &[
                "portfolio",
                "import",
                "--file",
                holdings.to_str().unwrap(),
                "--home",
                symlink_home.to_str().unwrap(),
                "--mode",
                "live",
            ],
            &[],
        );
        assert!(!symlink_out.status.success());
        assert!(
            !symlink_home.join("live").exists(),
            "dangling home/synthetic symlink must fail closed BEFORE creating home/live"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn fails_closed_with_field_diagnostics_and_zero_writes_on_invalid_inputs() {
    let root = scratch_dir("invalid-inputs");
    let home = root.join("home");

    // 1. Mixed currencies
    let mixed_csv = root.join("mixed_currency.csv");
    write_file(
        &mixed_csv,
        "\
symbol,name,asset_class,quantity,market_value,currency,as_of
NVDA,NVIDIA Corp,single_name_equity,10,5000.00,USD,2026-01-10
SAP,SAP SE,single_name_equity,10,2000.00,EUR,2026-01-10
",
    );
    let out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            mixed_csv.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
        ],
        &[],
    );
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("currency"), "stderr:\n{stderr}");
    assert!(!home.exists(), "mixed currencies must perform zero writes");

    // 2. Future as_of date
    let future_csv = root.join("future_date.csv");
    write_file(
        &future_csv,
        "\
symbol,name,asset_class,quantity,market_value,currency,as_of
NVDA,NVIDIA Corp,single_name_equity,10,5000.00,USD,2099-12-31
",
    );
    let out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            future_csv.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
        ],
        &[],
    );
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("as_of"), "stderr:\n{stderr}");
    assert!(!home.exists(), "future as_of date must perform zero writes");

    // 3. Malformed CSV
    let malformed_csv = root.join("malformed.csv");
    write_file(&malformed_csv, "symbol,name\n\"unterminated,quote\n");
    let out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            malformed_csv.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
        ],
        &[],
    );
    assert!(!out.status.success());
    assert!(!home.exists(), "malformed CSV must perform zero writes");

    // 4. Invalid target mix (does not sum to 100)
    let valid_csv = root.join("valid.csv");
    write_file(&valid_csv, VALID_HOLDINGS_CSV);
    let bad_targets = root.join("bad_targets.json");
    write_file(
        &bad_targets,
        r#"{"equity_pct": 50.0, "fixed_income_pct": 10.0, "cash_pct": 10.0}"#,
    );
    let out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            valid_csv.to_str().unwrap(),
            "--targets",
            bad_targets.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
        ],
        &[],
    );
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("target_mix"), "stderr:\n{stderr}");
    assert!(
        !home.exists(),
        "invalid target_mix must perform zero writes"
    );

    // 5. Credential-free diagnostics when someone accidentally passes a secret or
    // non-OpenAPI vault_ref, AND when unknown CSV headers contain credential patterns (F1/F2/F5/F9).
    let secret_like = "sk-live-supersecret-token-9876543210";
    for bad_vref in [secret_like, "vault://local/broker-readonly"] {
        let out = run_tq(
            &[
                "portfolio",
                "import",
                "--file",
                valid_csv.to_str().unwrap(),
                "--home",
                home.to_str().unwrap(),
                "--mode",
                "live",
                "--vault-ref",
                bad_vref,
            ],
            &[],
        );
        assert_eq!(out.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains(bad_vref),
            "rejected --vault-ref {bad_vref:?} must never be echoed in stderr:\n{stderr}"
        );
        assert!(
            !home.exists(),
            "invalid --vault-ref must perform zero writes"
        );
    }

    // Unknown CSV headers with secret patterns (including no-space Authorization:Bearer /
    // Authorization=Basic) must be redacted in BOTH field and message for human and --json stderr.
    let secret_header_csv = root.join("secret_headers.csv");
    write_file(
        &secret_header_csv,
        "symbol,name,asset_class,quantity,market_value,currency,as_of,foo=sk-live-hdr-999,Authorization: Bearer opaque_tok_888,Authorization:Bearer nospace_tok_666,Authorization=Basic nospace_basic_555,api_key: raw_key_777\n\
         NVDA,NVIDIA Corp,single_name_equity,10,5000.00,USD,2026-01-10,x,y,z,a,b\n",
    );
    for use_json in [false, true] {
        let mut args = vec![
            "portfolio",
            "import",
            "--file",
            secret_header_csv.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
        ];
        if use_json {
            args.push("--json");
        }
        let out = run_tq(&args, &[]);
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        for leaked in [
            "sk-live-hdr-999",
            "opaque_tok_888",
            "nospace_tok_666",
            "nospace_basic_555",
            "raw_key_777",
        ] {
            assert!(
                !stderr.contains(leaked),
                "secret {leaked:?} leaked in stderr (json={use_json}):\n{stderr}"
            );
        }
        assert!(
            stderr.contains("[REDACTED]"),
            "expected [REDACTED] marker in stderr (json={use_json}):\n{stderr}"
        );
        assert!(!home.exists(), "secret-header CSV must perform zero writes");
    }

    // 6. Symlink input rejected with zero writes (Unix)
    #[cfg(unix)]
    {
        let link_path = root.join("symlink_holdings.csv");
        std::os::unix::fs::symlink(&valid_csv, &link_path).expect("create symlink");
        let out = run_tq(
            &[
                "portfolio",
                "import",
                "--file",
                link_path.to_str().unwrap(),
                "--home",
                home.to_str().unwrap(),
                "--mode",
                "live",
            ],
            &[],
        );
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("symlink"), "stderr:\n{stderr}");
        assert!(!home.exists(), "symlink input must perform zero writes");
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn help_and_usage_errors_are_clear() {
    let help = run_tq(&["--help"], &[]);
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("tq portfolio import"));

    let portfolio_help = run_tq(&["portfolio", "--help"], &[]);
    assert!(portfolio_help.status.success());
    assert!(String::from_utf8_lossy(&portfolio_help.stdout).contains("tq portfolio import"));

    let missing_sub = run_tq(&["portfolio"], &[]);
    assert_eq!(missing_sub.status.code(), Some(2));

    let missing_file = run_tq(&["portfolio", "import"], &[]);
    assert_eq!(missing_file.status.code(), Some(2));
}

#[tokio::test]
async fn cli_portfolio_import_is_immediately_visible_to_live_portfolio_service() {
    use terminalq_api::config::{AppConfig, Mode};
    use terminalq_api::health::LiveDependencies;
    use terminalq_api::live_portfolio::LivePortfolioService;
    use terminalq_live::adapters::LiveProviderStatus;

    let root = scratch_dir("cli-api-unity");
    let home = root.join("home");
    let json_path = root.join("fractional_holdings.json");
    write_file(
        &json_path,
        r#"{
            "as_of": "2026-01-10",
            "currency": "USD",
            "holdings": [
                {
                    "symbol": "AAPL",
                    "name": "Apple Inc.",
                    "asset_class": "single_name_equity",
                    "quantity": 12.3456,
                    "market_value": 2469.12,
                    "currency": "USD"
                },
                {
                    "symbol": "VTI",
                    "name": "Vanguard Total Stock Market ETF",
                    "asset_class": "equity_etf",
                    "quantity": 10.5,
                    "market_value": 2835.0,
                    "currency": "USD"
                }
            ]
        }"#,
    );

    let out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            json_path.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--json",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "CLI import failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).expect("CLI JSON summary");

    // Cold-start LivePortfolioService (never touching live_intelligence.sqlite3)
    // and verify it reads the exact CLI-imported book and marks local_portfolio healthy.
    let app_config = AppConfig::new(&home, Mode::Live);
    let service = LivePortfolioService::from_config(&app_config, LiveDependencies::default());
    let bundle = service
        .latest_bundle_for_owner(terminalq_api::auth::LOCAL_OWNER_PRINCIPAL_ID, None)
        .await
        .expect("query latest bundle")
        .expect("CLI-imported book must be visible to LivePortfolioService");

    assert_eq!(
        bundle.record.import_id,
        summary["import_id"].as_str().unwrap()
    );
    assert_eq!(
        bundle.record.content_sha256,
        summary["content_sha256"].as_str().unwrap()
    );
    let aapl = bundle
        .record
        .holdings
        .iter()
        .find(|h| h.symbol == "AAPL")
        .unwrap();
    assert!((aapl.quantity - 12.3456).abs() < 1e-12);
    let vti = bundle
        .record
        .holdings
        .iter()
        .find(|h| h.symbol == "VTI")
        .unwrap();
    assert!((vti.quantity - 10.5).abs() < 1e-12);
    assert_eq!(vti.asset_class, "equity_etf");

    let health_providers = service
        .evaluate_health_live_providers()
        .await
        .expect("live providers");
    let local_portfolio = health_providers
        .iter()
        .find(|p| p.provider_id == "local_portfolio")
        .unwrap();
    assert!(local_portfolio.configured);
    assert_eq!(local_portfolio.status, LiveProviderStatus::Healthy);

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn cli_mixed_currency_historical_import_fetches_only_referenced_fx_as_of_and_rejects_unsupported_without_http()
 {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    let recorded_targets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let shutdown = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback FRED FX stub");
    listener
        .set_nonblocking(true)
        .expect("nonblocking loopback stub");
    let port = listener.local_addr().expect("stub addr").port();

    let targets_clone = Arc::clone(&recorded_targets);
    let shutdown_clone = Arc::clone(&shutdown);
    let server_thread = std::thread::spawn(move || {
        while !shutdown_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 4096];
                    if let Ok(n) = stream.read(&mut buf) {
                        if n > 0 {
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let target = req
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("/")
                                .to_owned();
                            targets_clone.lock().unwrap().push(target.clone());
                            let (status, body) = if target.contains("series_id=DEXUSEU")
                                && target.contains("observation_end=2024-06-15")
                            {
                                (
                                    "200 OK",
                                    r#"{"observations":[{"date":"2024-06-14","value":"1.0700"}]}"#,
                                )
                            } else {
                                (
                                    "500 Internal Server Error",
                                    r#"{"error":"unexpected_series_or_date"}"#,
                                )
                            };
                            let resp = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let root = scratch_dir("f04-historical-fx");
    let home = root.join("home");
    let live_dir = home.join("live");
    fs::create_dir_all(&live_dir).expect("create home/live");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("chmod home");
        fs::set_permissions(&live_dir, fs::Permissions::from_mode(0o700)).expect("chmod live");
    }
    write_file(
        &live_dir.join("config.toml"),
        &format!(
            "[live]\nallow_loopback_http = true\n\n[live.providers.fred_macro]\nenabled = true\nbase_url = \"http://127.0.0.1:{port}\"\n"
        ),
    );

    // 1. Historical mixed-currency JSON book (2024-06-15, USD + EUR ONLY).
    let historical_json = root.join("historical_mixed.json");
    write_file(
        &historical_json,
        r#"{
            "as_of": "2024-06-15",
            "currency": "USD",
            "holdings": [
                {
                    "symbol": "AAPL",
                    "name": "Apple Inc.",
                    "asset_class": "single_name_equity",
                    "quantity": 10.5,
                    "market_value": 2100.00,
                    "currency": "USD"
                },
                {
                    "symbol": "SAP",
                    "name": "SAP SE",
                    "asset_class": "single_name_equity",
                    "quantity": 5.25,
                    "market_value": 1000.00,
                    "currency": "EUR"
                }
            ]
        }"#,
    );

    let out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            historical_json.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--json",
        ],
        &[("TERMINALQ_LIVE_OPT_IN", "1")],
    );
    assert!(
        out.status.success(),
        "historical mixed-currency CLI import failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify ONLY DEXUSEU was requested, with `observation_end=2024-06-15`.
    {
        let mut reqs = recorded_targets.lock().unwrap();
        assert_eq!(
            reqs.len(),
            1,
            "must fetch ONLY referenced non-USD currency (EUR), got: {reqs:?}"
        );
        assert!(reqs[0].contains("series_id=DEXUSEU"), "req={}", reqs[0]);
        assert!(
            reqs[0].contains("observation_end=2024-06-15"),
            "req={}",
            reqs[0]
        );
        reqs.clear();
    }

    // Verify persisted FX provenance & normalized market value in LivePortfolioStore.
    let persisted = LivePortfolioStore::read_latest_for_owner_readonly(
        &live_dir.join("store.sqlite3"),
        SEED_OWNER_PRINCIPAL_ID,
        None,
    )
    .await
    .expect("read latest book")
    .expect("historical FX book must persist");
    let imported_holdings = persisted.import.book.imported_holdings();
    let sap = imported_holdings
        .iter()
        .find(|h| h.symbol == "SAP")
        .expect("SAP holding");
    assert!((sap.quantity - 5.25).abs() < 1e-12);
    assert!((sap.market_value - 1070.0).abs() < 1e-6);
    assert_eq!(sap.source_currency.as_deref(), Some("EUR"));
    assert_eq!(sap.source_market_value, Some(1000.0));
    assert_eq!(sap.fx_rate_applied, Some(1.07));
    assert_eq!(sap.fx_as_of.as_deref(), Some("2024-06-14"));

    // 2. Historical mixed-currency CSV book (2024-06-15, USD + EUR ONLY).
    let historical_csv = root.join("historical_mixed.csv");
    write_file(
        &historical_csv,
        "\
symbol,name,asset_class,quantity,market_value,currency,as_of
AAPL,Apple Inc.,single_name_equity,10.5,2100.00,USD,2024-06-15
SAP,SAP SE,single_name_equity,5.25,1000.00,EUR,2024-06-15
",
    );
    let csv_out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            historical_csv.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--json",
        ],
        &[("TERMINALQ_LIVE_OPT_IN", "1")],
    );
    assert!(
        csv_out.status.success(),
        "historical mixed-currency CSV import failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&csv_out.stdout),
        String::from_utf8_lossy(&csv_out.stderr)
    );
    {
        let mut reqs = recorded_targets.lock().unwrap();
        assert_eq!(reqs.len(), 1, "CSV must fetch only EUR, got: {reqs:?}");
        assert!(reqs[0].contains("series_id=DEXUSEU"));
        assert!(reqs[0].contains("observation_end=2024-06-15"));
        reqs.clear();
    }

    // 3. Mixed-currency book containing an unsupported currency (`BRL`) MUST fail
    //    closed with `unsupported_currency` and ZERO HTTP requests!
    let unsupported_json = root.join("unsupported_mixed.json");
    write_file(
        &unsupported_json,
        r#"{
            "as_of": "2024-06-15",
            "currency": "USD",
            "holdings": [
                {
                    "symbol": "AAPL",
                    "name": "Apple Inc.",
                    "asset_class": "single_name_equity",
                    "quantity": 10.0,
                    "market_value": 2000.00,
                    "currency": "USD"
                },
                {
                    "symbol": "VALE",
                    "name": "Vale SA",
                    "asset_class": "single_name_equity",
                    "quantity": 50.0,
                    "market_value": 500.00,
                    "currency": "BRL"
                }
            ]
        }"#,
    );
    let bad_out = run_tq(
        &[
            "portfolio",
            "import",
            "--file",
            unsupported_json.to_str().unwrap(),
            "--home",
            home.to_str().unwrap(),
            "--mode",
            "live",
            "--json",
        ],
        &[("TERMINALQ_LIVE_OPT_IN", "1")],
    );
    assert!(!bad_out.status.success());
    let err_json: serde_json::Value =
        serde_json::from_slice(&bad_out.stderr).expect("unsupported currency stderr json");
    assert_eq!(err_json["ok"], false);
    assert_eq!(err_json["error"]["code"], "unsupported_currency");
    assert!(
        recorded_targets.lock().unwrap().is_empty(),
        "unsupported currency must fail closed with ZERO FRED HTTP requests"
    );

    shutdown.store(true, Ordering::SeqCst);
    let _ = server_thread.join();
    let _ = fs::remove_dir_all(&root);
}
