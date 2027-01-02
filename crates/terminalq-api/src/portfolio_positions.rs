//! Owner-only portfolio positions, target mix, drift, and single-name cap breach routes:
//! - `GET /api/v1/portfolio/positions`
//! - `PUT /api/v1/portfolio/positions`
//!
//! Security and integrity invariants:
//! - Owner-only enforcement at BOTH `member_access::member_route_allowed` (denied)
//!   AND inside both route handlers (HTTP `403` for non-owners or non-human callers).
//! - Mode isolation: persisted rows are keyed by `(mode, owner_principal_id)` inside
//!   the mode-isolated SQLite database. `Mode::Live` NEVER falls back to synthetic
//!   demo holdings when empty.
//! - Optimistic concurrency & idempotency: `PUT` requires `expected_revision` matching
//!   current persisted revision, returning HTTP `409 PortfolioConflictProblem`
//!   (`stale_revision` or `conflicting_idempotency_key`) without modifying state.
//! - Strict JSON parsing (`deny_unknown_fields`, duplicate-key rejection, finite
//!   non-negative values, `target_mix` sum within `100.0 +/- 0.1`,
//!   `single_name_cap_tenths_pct` in `10..=1000`, zero partial writes).
//! - All derived weights, drift rows, breaches, and formatted totals are computed
//!   strictly on the server via `terminalq_finance::{valuation, cap_policy, drift}`.
//! - `room_bot_read_grants` always defaults to `bot_read_allowed: false` and
//!   `disclosure_approval_required: true` for every room (fail-closed).
//! - Always sets `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router, middleware};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use terminalq_finance::cap_policy::{RiskBand, evaluate_cap_policy};
use terminalq_finance::drift::{TargetMix, compute_portfolio_drift};
use terminalq_finance::valuation::{
    AssetClass, HoldingInput, format_currency_minor_units, format_tenths_pct,
    round_weight_tenths_pct, value_portfolio,
};

use crate::auth::AuthState;
use crate::config::Mode;
use crate::errors::{
    CACHE_CONTROL_NO_STORE, ForbiddenCode, PROBLEM_MEDIA_TYPE, ProblemDetails,
    sanitize_problem_instance,
};
use crate::policy_guard::{
    AuthenticatedCaller, PolicyGuardState, apply_no_store_headers,
    enforce_authenticated_policy_guard,
};
use crate::routes::{
    extract_strict_json_bytes, internal_problem, is_application_json, json_response, validation,
};
use crate::submission::valid_idempotency_key;

pub const PORTFOLIO_POSITIONS_PATH: &str = "/api/v1/portfolio/positions";
const MAX_PORTFOLIO_BODY_BYTES: usize = 512 * 1024;
const MAX_POSITIONS_COUNT: usize = 500;
const SYNTHETIC_DEFAULT_UPDATED_AT: &str = "2026-12-31T22:00:00Z";
const DISCLAIMER_TEXT: &str = "Owner-private model portfolio view. Read-only analytics; not investment advice or trade execution.";

/// Frozen OpenAPI constants for `PortfolioConflictProblem` (HTTP 409).
pub const PROBLEM_TYPE_PORTFOLIO_CONFLICT: &str =
    "https://terminalq.local/problems/portfolio-conflict";
pub const PROBLEM_TITLE_PORTFOLIO_CONFLICT: &str = "Conflict";
pub const PROBLEM_DETAIL_PORTFOLIO_CONFLICT: &str =
    "The portfolio update could not be completed because of a conflict.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortfolioConflictCode {
    StaleRevision,
    ConflictingIdempotencyKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioConflictProblem {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
    pub code: PortfolioConflictCode,
    pub instance: String,
}

fn portfolio_conflict_response(code: PortfolioConflictCode, instance: &str) -> Response {
    let problem = PortfolioConflictProblem {
        problem_type: PROBLEM_TYPE_PORTFOLIO_CONFLICT.to_owned(),
        title: PROBLEM_TITLE_PORTFOLIO_CONFLICT.to_owned(),
        status: StatusCode::CONFLICT.as_u16(),
        detail: PROBLEM_DETAIL_PORTFOLIO_CONFLICT.to_owned(),
        code,
        instance: sanitize_problem_instance(instance),
    };
    let Ok(body) = serde_json::to_vec(&problem) else {
        let mut resp = internal_problem(instance);
        apply_no_store_headers(&mut resp);
        return resp;
    };
    let mut response = (StatusCode::CONFLICT, body).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_MEDIA_TYPE));
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    apply_no_store_headers(&mut response);
    response
}

#[derive(Clone)]
pub struct PortfolioPositionsRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
}

impl PortfolioPositionsRoutesState {
    pub fn new(auth: AuthState, mode: Mode, pool: SqlitePool) -> Self {
        Self { auth, mode, pool }
    }
}

pub fn router(state: PortfolioPositionsRoutesState) -> Router {
    let policy_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(
            PORTFOLIO_POSITIONS_PATH,
            get(get_positions)
                .put(put_positions)
                .layer(DefaultBodyLimit::max(MAX_PORTFOLIO_BODY_BYTES)),
        )
        .layer(middleware::from_fn_with_state(
            policy_state,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

// ============================================================================
// Wire request / response schemas matching contracts/openapi.yaml exactly
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortfolioAssetClassWire {
    SingleNameEquity,
    EquityEtf,
    FixedIncomeEtf,
    Bond,
    Cash,
}

impl PortfolioAssetClassWire {
    const fn to_finance(self) -> AssetClass {
        match self {
            Self::SingleNameEquity => AssetClass::SingleNameEquity,
            Self::EquityEtf => AssetClass::BroadMarketEtf,
            Self::FixedIncomeEtf | Self::Bond => AssetClass::FixedIncomeEtf,
            Self::Cash => AssetClass::Cash,
        }
    }

    const fn is_equity(self) -> bool {
        matches!(self, Self::SingleNameEquity | Self::EquityEtf)
    }

    const fn is_fixed_income(self) -> bool {
        matches!(self, Self::FixedIncomeEtf | Self::Bond)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapStatusWire {
    WithinCap,
    OverCap,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioPositionInput {
    pub symbol: String,
    pub name: String,
    pub asset_class: PortfolioAssetClassWire,
    pub shares: f64,
    pub last_price_cents: i64,
    #[serde(default)]
    pub cost_basis_cents: Option<i64>,
    #[serde(default)]
    pub sector: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioPositionsTargetMix {
    pub equity_pct: f64,
    pub fixed_income_pct: f64,
    pub cash_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioPositionsUpdateRequest {
    pub expected_revision: i64,
    pub positions: Vec<PortfolioPositionInput>,
    pub target_mix: PortfolioPositionsTargetMix,
    pub single_name_cap_tenths_pct: i64,
    pub base_currency: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioPositionEntry {
    pub symbol: String,
    pub name: String,
    pub asset_class: PortfolioAssetClassWire,
    pub shares: f64,
    pub market_value_cents: i64,
    pub last_price_cents: i64,
    pub cost_basis_cents: Option<i64>,
    pub sector: Option<String>,
    pub weight_tenths_pct: i64,
    pub weight_display: String,
    pub cap_eligible: bool,
    pub cap_status: CapStatusWire,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioDriftRow {
    pub asset_class_group: String,
    pub actual_tenths_pct: i64,
    pub target_tenths_pct: i64,
    pub drift_tenths_pct: i64,
    pub display: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioDriftSummary {
    pub max_abs_drift_tenths_pct: i64,
    pub summary_display: String,
    pub rows: Vec<PortfolioDriftRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioCapBreach {
    pub symbol: String,
    pub weight_tenths_pct: i64,
    pub cap_tenths_pct: i64,
    pub over_tenths_pct: i64,
    pub display: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioRoomBotReadGrant {
    pub room_id: String,
    pub bot_read_allowed: bool,
    pub disclosure_approval_required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioPositionsResponse {
    pub revision: i64,
    pub base_currency: String,
    pub positions: Vec<PortfolioPositionEntry>,
    pub target_mix: PortfolioPositionsTargetMix,
    pub single_name_cap_tenths_pct: i64,
    pub drift: PortfolioDriftSummary,
    pub breaches: Vec<PortfolioCapBreach>,
    pub total_market_value_cents: i64,
    pub total_market_value_display: String,
    pub room_bot_read_grants: Vec<PortfolioRoomBotReadGrant>,
    pub disclaimer: String,
    pub updated_at: String,
}

// ============================================================================
// Validation & server-owned computation
// ============================================================================

const fn mode_key(mode: Mode) -> &'static str {
    match mode {
        Mode::Synthetic => "synthetic",
        Mode::Live => "live",
    }
}

/// Matches OpenAPI `PortfolioSymbol`: `^[A-Z][A-Z0-9._-]{0,15}$`.
fn is_valid_portfolio_symbol(sym: &str) -> bool {
    let bytes = sym.as_bytes();
    if bytes.is_empty() || bytes.len() > 16 {
        return false;
    }
    bytes[0].is_ascii_uppercase()
        && bytes.iter().all(|b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn is_valid_currency(ccy: &str) -> bool {
    ccy.len() == 3 && ccy.bytes().all(|b| b.is_ascii_uppercase())
}

fn validate_update_request(req: &PortfolioPositionsUpdateRequest) -> Result<(), Response> {
    if req.expected_revision < 0 {
        return Err(validation(
            PORTFOLIO_POSITIONS_PATH,
            "expected_revision",
            "invalid_revision",
            "expected_revision must be non-negative.",
        ));
    }
    if !is_valid_currency(&req.base_currency) {
        return Err(validation(
            PORTFOLIO_POSITIONS_PATH,
            "base_currency",
            "invalid_currency",
            "base_currency must be a 3-letter uppercase ISO 4217 code.",
        ));
    }
    if !(10..=1000).contains(&req.single_name_cap_tenths_pct) {
        return Err(validation(
            PORTFOLIO_POSITIONS_PATH,
            "single_name_cap_tenths_pct",
            "invalid_cap",
            "single_name_cap_tenths_pct must be between 10 and 1000.",
        ));
    }
    if req.positions.len() > MAX_POSITIONS_COUNT {
        return Err(validation(
            PORTFOLIO_POSITIONS_PATH,
            "positions",
            "too_many_positions",
            "Portfolio may contain at most 500 positions.",
        ));
    }
    let mix = &req.target_mix;
    for (field, val) in [
        ("target_mix.equity_pct", mix.equity_pct),
        ("target_mix.fixed_income_pct", mix.fixed_income_pct),
        ("target_mix.cash_pct", mix.cash_pct),
    ] {
        if !val.is_finite() || !(0.0..=100.0).contains(&val) {
            return Err(validation(
                PORTFOLIO_POSITIONS_PATH,
                field,
                "invalid_target_mix",
                "Target mix percentages must be finite values between 0 and 100.",
            ));
        }
    }
    let sum = mix.equity_pct + mix.fixed_income_pct + mix.cash_pct;
    if (sum - 100.0).abs() > 0.1 + 1e-9 {
        return Err(validation(
            PORTFOLIO_POSITIONS_PATH,
            "target_mix",
            "target_mix_sum_invalid",
            "Target mix percentages must sum to 100.0 within +/- 0.1.",
        ));
    }

    if let Some(ref key) = req.idempotency_key {
        if !valid_idempotency_key(key) {
            return Err(validation(
                PORTFOLIO_POSITIONS_PATH,
                "idempotency_key",
                "invalid_idempotency_key",
                "idempotency_key must match the contract identifier format.",
            ));
        }
    }

    let mut seen = HashSet::with_capacity(req.positions.len());
    for pos in &req.positions {
        if !is_valid_portfolio_symbol(&pos.symbol) {
            return Err(validation(
                PORTFOLIO_POSITIONS_PATH,
                "positions",
                "invalid_symbol",
                "Each position symbol must be uppercase matching contract format.",
            ));
        }
        if !seen.insert(pos.symbol.as_str()) {
            return Err(validation(
                PORTFOLIO_POSITIONS_PATH,
                "positions",
                "duplicate_symbol",
                "Duplicate position symbols are not permitted.",
            ));
        }
        let name_trimmed = pos.name.trim();
        if name_trimmed.is_empty() || pos.name.chars().count() > 160 {
            return Err(validation(
                PORTFOLIO_POSITIONS_PATH,
                "positions",
                "invalid_name",
                "Each position name must be between 1 and 160 characters.",
            ));
        }
        if !pos.shares.is_finite() || pos.shares < 0.0 {
            return Err(validation(
                PORTFOLIO_POSITIONS_PATH,
                "positions",
                "invalid_shares",
                "Position shares must be finite and non-negative.",
            ));
        }
        if pos.last_price_cents < 0 {
            return Err(validation(
                PORTFOLIO_POSITIONS_PATH,
                "positions",
                "invalid_price",
                "Position last_price_cents must be non-negative.",
            ));
        }
        if let Some(cb) = pos.cost_basis_cents {
            if cb < 0 {
                return Err(validation(
                    PORTFOLIO_POSITIONS_PATH,
                    "positions",
                    "invalid_cost_basis",
                    "Position cost_basis_cents must be non-negative.",
                ));
            }
        }
        if let Some(ref sector) = pos.sector {
            if sector.trim().is_empty() || sector.chars().count() > 80 {
                return Err(validation(
                    PORTFOLIO_POSITIONS_PATH,
                    "positions",
                    "invalid_sector",
                    "Position sector must be between 1 and 80 characters when provided.",
                ));
            }
        }
    }
    Ok(())
}

fn format_signed_pp(tenths: i64) -> String {
    let abs = tenths.unsigned_abs();
    let whole = abs / 10;
    let frac = abs % 10;
    if tenths > 0 {
        format!("+{whole}.{frac} pp")
    } else if tenths < 0 {
        format!("-{whole}.{frac} pp")
    } else {
        "0.0 pp".to_owned()
    }
}

fn format_unsigned_pp(tenths: i64) -> String {
    let abs = tenths.unsigned_abs();
    let whole = abs / 10;
    let frac = abs % 10;
    format!("{whole}.{frac} pp")
}

fn risk_band_for_cap(cap_tenths_pct: i64) -> Option<RiskBand> {
    match cap_tenths_pct {
        100 => Some(RiskBand::Conservative),
        150 => Some(RiskBand::Balanced),
        220 => Some(RiskBand::Active),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_portfolio_response(
    revision: i64,
    base_currency: &str,
    inputs: &[PortfolioPositionInput],
    target_mix: &PortfolioPositionsTargetMix,
    single_name_cap_tenths_pct: i64,
    room_bot_read_grants: Vec<PortfolioRoomBotReadGrant>,
    updated_at: &str,
) -> Result<PortfolioPositionsResponse, Response> {
    let target_eq_tenths = (target_mix.equity_pct * 10.0).round() as i64;
    let target_fi_tenths = (target_mix.fixed_income_pct * 10.0).round() as i64;
    let target_cash_tenths = (target_mix.cash_pct * 10.0).round() as i64;

    if inputs.is_empty() {
        let rows = vec![
            PortfolioDriftRow {
                asset_class_group: "equity".to_owned(),
                actual_tenths_pct: 0,
                target_tenths_pct: target_eq_tenths,
                drift_tenths_pct: -target_eq_tenths,
                display: format!(
                    "Equity 0.0% vs {} ({})",
                    format_tenths_pct(target_eq_tenths),
                    format_signed_pp(-target_eq_tenths)
                ),
            },
            PortfolioDriftRow {
                asset_class_group: "fixed_income".to_owned(),
                actual_tenths_pct: 0,
                target_tenths_pct: target_fi_tenths,
                drift_tenths_pct: -target_fi_tenths,
                display: format!(
                    "Fixed Income 0.0% vs {} ({})",
                    format_tenths_pct(target_fi_tenths),
                    format_signed_pp(-target_fi_tenths)
                ),
            },
            PortfolioDriftRow {
                asset_class_group: "cash".to_owned(),
                actual_tenths_pct: 0,
                target_tenths_pct: target_cash_tenths,
                drift_tenths_pct: -target_cash_tenths,
                display: format!(
                    "Cash 0.0% vs {} ({})",
                    format_tenths_pct(target_cash_tenths),
                    format_signed_pp(-target_cash_tenths)
                ),
            },
        ];
        let (max_abs, summary_display) = summarize_drift(&rows);
        return Ok(PortfolioPositionsResponse {
            revision,
            base_currency: base_currency.to_owned(),
            positions: Vec::new(),
            target_mix: target_mix.clone(),
            single_name_cap_tenths_pct,
            drift: PortfolioDriftSummary {
                max_abs_drift_tenths_pct: max_abs,
                summary_display,
                rows,
            },
            breaches: Vec::new(),
            total_market_value_cents: 0,
            total_market_value_display: format_currency_minor_units(0, base_currency),
            room_bot_read_grants,
            disclaimer: DISCLAIMER_TEXT.to_owned(),
            updated_at: updated_at.to_owned(),
        });
    }

    let mut finance_inputs = Vec::with_capacity(inputs.len());
    for pos in inputs {
        let mut h = HoldingInput::from_fractional_shares_and_price(
            pos.symbol.clone(),
            pos.name.trim().to_owned(),
            pos.asset_class.to_finance(),
            pos.shares,
            pos.last_price_cents,
            None,
        )
        .map_err(|_| {
            validation(
                PORTFOLIO_POSITIONS_PATH,
                "positions",
                "invalid_position_value",
                "Position market value calculation overflowed or was invalid.",
            )
        })?;
        h.cost_basis_cents = pos.cost_basis_cents;
        h.sector = pos.sector.as_deref().map(|s| s.trim().to_owned());
        finance_inputs.push(h);
    }

    let total_sum: i64 = finance_inputs
        .iter()
        .try_fold(0i64, |acc, h| acc.checked_add(h.market_value_cents))
        .ok_or_else(|| {
            validation(
                PORTFOLIO_POSITIONS_PATH,
                "positions",
                "value_overflow",
                "Total portfolio market value exceeded supported integer bounds.",
            )
        })?;

    if total_sum <= 0 {
        let positions = inputs
            .iter()
            .zip(finance_inputs.iter())
            .map(|(pos, h)| PortfolioPositionEntry {
                symbol: pos.symbol.clone(),
                name: h.name.clone(),
                asset_class: pos.asset_class,
                shares: pos.shares,
                market_value_cents: 0,
                last_price_cents: pos.last_price_cents,
                cost_basis_cents: pos.cost_basis_cents,
                sector: h.sector.clone(),
                weight_tenths_pct: 0,
                weight_display: "0.0%".to_owned(),
                cap_eligible: h.asset_class.cap_eligible(),
                cap_status: if h.asset_class.cap_eligible() {
                    CapStatusWire::WithinCap
                } else {
                    CapStatusWire::NotApplicable
                },
            })
            .collect();
        let rows = vec![
            PortfolioDriftRow {
                asset_class_group: "equity".to_owned(),
                actual_tenths_pct: 0,
                target_tenths_pct: target_eq_tenths,
                drift_tenths_pct: -target_eq_tenths,
                display: format!(
                    "Equity 0.0% vs {} ({})",
                    format_tenths_pct(target_eq_tenths),
                    format_signed_pp(-target_eq_tenths)
                ),
            },
            PortfolioDriftRow {
                asset_class_group: "fixed_income".to_owned(),
                actual_tenths_pct: 0,
                target_tenths_pct: target_fi_tenths,
                drift_tenths_pct: -target_fi_tenths,
                display: format!(
                    "Fixed Income 0.0% vs {} ({})",
                    format_tenths_pct(target_fi_tenths),
                    format_signed_pp(-target_fi_tenths)
                ),
            },
            PortfolioDriftRow {
                asset_class_group: "cash".to_owned(),
                actual_tenths_pct: 0,
                target_tenths_pct: target_cash_tenths,
                drift_tenths_pct: -target_cash_tenths,
                display: format!(
                    "Cash 0.0% vs {} ({})",
                    format_tenths_pct(target_cash_tenths),
                    format_signed_pp(-target_cash_tenths)
                ),
            },
        ];
        let (max_abs, summary_display) = summarize_drift(&rows);
        return Ok(PortfolioPositionsResponse {
            revision,
            base_currency: base_currency.to_owned(),
            positions,
            target_mix: target_mix.clone(),
            single_name_cap_tenths_pct,
            drift: PortfolioDriftSummary {
                max_abs_drift_tenths_pct: max_abs,
                summary_display,
                rows,
            },
            breaches: Vec::new(),
            total_market_value_cents: 0,
            total_market_value_display: format_currency_minor_units(0, base_currency),
            room_bot_read_grants,
            disclaimer: DISCLAIMER_TEXT.to_owned(),
            updated_at: updated_at.to_owned(),
        });
    }

    let valued = value_portfolio(updated_at, base_currency, &finance_inputs)
        .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;

    // Compute breaches via terminalq_finance::cap_policy when matching a standard RiskBand,
    // and use the exact same integer tenths rule for arbitrary caps in 10..=1000.
    let mut breaches: Vec<PortfolioCapBreach> =
        if let Some(band) = risk_band_for_cap(single_name_cap_tenths_pct) {
            let eval = evaluate_cap_policy(&valued, band)
                .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
            let mut all = Vec::new();
            if let Some(p) = eval.primary_breach {
                all.push(p);
            }
            all.extend(eval.secondary_breaches);
            all.into_iter()
                .map(|b| PortfolioCapBreach {
                    display: format!(
                        "{} {} (+{} over {} cap)",
                        b.symbol,
                        format_tenths_pct(b.weight_tenths_pct),
                        format_unsigned_pp(b.over_tenths_pct),
                        format_tenths_pct(single_name_cap_tenths_pct),
                    ),
                    symbol: b.symbol,
                    weight_tenths_pct: b.weight_tenths_pct,
                    cap_tenths_pct: single_name_cap_tenths_pct,
                    over_tenths_pct: b.over_tenths_pct,
                })
                .collect()
        } else {
            let mut out = Vec::new();
            for h in &valued.holdings {
                if h.cap_eligible && h.weight_tenths_pct > single_name_cap_tenths_pct {
                    let over = h.weight_tenths_pct - single_name_cap_tenths_pct;
                    out.push(PortfolioCapBreach {
                        symbol: h.symbol.clone(),
                        weight_tenths_pct: h.weight_tenths_pct,
                        cap_tenths_pct: single_name_cap_tenths_pct,
                        over_tenths_pct: over,
                        display: format!(
                            "{} {} (+{} over {} cap)",
                            h.symbol,
                            h.weight_display,
                            format_unsigned_pp(over),
                            format_tenths_pct(single_name_cap_tenths_pct),
                        ),
                    });
                }
            }
            out.sort_by(|a, b| {
                b.over_tenths_pct
                    .cmp(&a.over_tenths_pct)
                    .then_with(|| a.symbol.cmp(&b.symbol))
            });
            out
        };
    breaches.sort_by(|a, b| {
        b.over_tenths_pct
            .cmp(&a.over_tenths_pct)
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    let breaching_set: HashSet<&str> = breaches.iter().map(|b| b.symbol.as_str()).collect();
    let positions: Vec<PortfolioPositionEntry> = inputs
        .iter()
        .zip(valued.holdings.iter())
        .map(|(pos, h)| {
            let cap_status = if !h.cap_eligible {
                CapStatusWire::NotApplicable
            } else if breaching_set.contains(h.symbol.as_str()) {
                CapStatusWire::OverCap
            } else {
                CapStatusWire::WithinCap
            };
            PortfolioPositionEntry {
                symbol: pos.symbol.clone(),
                name: h.name.clone(),
                asset_class: pos.asset_class,
                shares: pos.shares,
                market_value_cents: h.market_value_cents,
                last_price_cents: pos.last_price_cents,
                cost_basis_cents: h.cost_basis_cents,
                sector: h.sector.clone(),
                weight_tenths_pct: h.weight_tenths_pct,
                weight_display: h.weight_display.clone(),
                cap_eligible: h.cap_eligible,
                cap_status,
            }
        })
        .collect();

    // Compute drift via terminalq_finance::drift when target mix uses whole percentages summing to 100.
    let (actual_eq, actual_fi, actual_cash) = if target_eq_tenths % 10 == 0
        && target_fi_tenths % 10 == 0
        && target_cash_tenths % 10 == 0
        && target_eq_tenths + target_fi_tenths + target_cash_tenths == 1000
    {
        let mix = TargetMix::new(
            (target_eq_tenths / 10) as u8,
            (target_fi_tenths / 10) as u8,
            (target_cash_tenths / 10) as u8,
        )
        .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
        let d = compute_portfolio_drift(&valued, mix)
            .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
        (
            d.equity_tenths_pct,
            d.fixed_income_tenths_pct,
            d.cash_tenths_pct,
        )
    } else {
        let mut eq_cents = 0i64;
        let mut fi_cents = 0i64;
        let mut cash_cents = 0i64;
        for (pos, h) in inputs.iter().zip(valued.holdings.iter()) {
            if pos.asset_class.is_equity() {
                eq_cents += h.market_value_cents;
            } else if pos.asset_class.is_fixed_income() {
                fi_cents += h.market_value_cents;
            } else {
                cash_cents += h.market_value_cents;
            }
        }
        (
            round_weight_tenths_pct(eq_cents, valued.total_value_cents)
                .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?,
            round_weight_tenths_pct(fi_cents, valued.total_value_cents)
                .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?,
            round_weight_tenths_pct(cash_cents, valued.total_value_cents)
                .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?,
        )
    };

    let eq_drift = actual_eq - target_eq_tenths;
    let fi_drift = actual_fi - target_fi_tenths;
    let cash_drift = actual_cash - target_cash_tenths;
    let rows = vec![
        PortfolioDriftRow {
            asset_class_group: "equity".to_owned(),
            actual_tenths_pct: actual_eq,
            target_tenths_pct: target_eq_tenths,
            drift_tenths_pct: eq_drift,
            display: format!(
                "Equity {} vs {} ({})",
                format_tenths_pct(actual_eq),
                format_tenths_pct(target_eq_tenths),
                format_signed_pp(eq_drift)
            ),
        },
        PortfolioDriftRow {
            asset_class_group: "fixed_income".to_owned(),
            actual_tenths_pct: actual_fi,
            target_tenths_pct: target_fi_tenths,
            drift_tenths_pct: fi_drift,
            display: format!(
                "Fixed Income {} vs {} ({})",
                format_tenths_pct(actual_fi),
                format_tenths_pct(target_fi_tenths),
                format_signed_pp(fi_drift)
            ),
        },
        PortfolioDriftRow {
            asset_class_group: "cash".to_owned(),
            actual_tenths_pct: actual_cash,
            target_tenths_pct: target_cash_tenths,
            drift_tenths_pct: cash_drift,
            display: format!(
                "Cash {} vs {} ({})",
                format_tenths_pct(actual_cash),
                format_tenths_pct(target_cash_tenths),
                format_signed_pp(cash_drift)
            ),
        },
    ];
    let (max_abs, summary_display) = summarize_drift(&rows);

    Ok(PortfolioPositionsResponse {
        revision,
        base_currency: base_currency.to_owned(),
        positions,
        target_mix: target_mix.clone(),
        single_name_cap_tenths_pct,
        drift: PortfolioDriftSummary {
            max_abs_drift_tenths_pct: max_abs,
            summary_display,
            rows,
        },
        breaches,
        total_market_value_cents: valued.total_value_cents,
        total_market_value_display: valued.total_value_display,
        room_bot_read_grants,
        disclaimer: DISCLAIMER_TEXT.to_owned(),
        updated_at: updated_at.to_owned(),
    })
}

fn summarize_drift(rows: &[PortfolioDriftRow]) -> (i64, String) {
    let worst = rows.iter().max_by_key(|r| r.drift_tenths_pct.abs());
    let Some(w) = worst else {
        return (0, "Max drift 0.0 pp (on target)".to_owned());
    };
    let abs = w.drift_tenths_pct.abs();
    if abs == 0 {
        return (0, "Max drift 0.0 pp (on target)".to_owned());
    }
    let dir = if w.drift_tenths_pct > 0 {
        "overweight"
    } else {
        "underweight"
    };
    let label = w.asset_class_group.replace('_', " ");
    (
        abs,
        format!("Max drift {} ({label} {dir})", format_unsigned_pp(abs)),
    )
}

// ============================================================================
// SQLite schema & mode-isolated persistence
// ============================================================================

async fn ensure_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    #[cfg(test)]
    {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS owner_portfolio_state (
                mode TEXT NOT NULL,
                owner_principal_id TEXT NOT NULL,
                revision INTEGER NOT NULL,
                base_currency TEXT NOT NULL,
                single_name_cap_tenths_pct INTEGER NOT NULL,
                target_equity_tenths_pct INTEGER NOT NULL,
                target_fixed_income_tenths_pct INTEGER NOT NULL,
                target_cash_tenths_pct INTEGER NOT NULL,
                positions_json TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (mode, owner_principal_id)
            )",
        )
        .execute(pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS owner_portfolio_idempotency (
                mode TEXT NOT NULL,
                owner_principal_id TEXT NOT NULL,
                idempotency_key TEXT NOT NULL,
                request_sha256 TEXT NOT NULL,
                response_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (mode, owner_principal_id, idempotency_key)
            )",
        )
        .execute(pool)
        .await?;
    }
    let _ = pool;
    Ok(())
}

async fn load_room_bot_read_grants<'e, E>(executor: E) -> Vec<PortfolioRoomBotReadGrant>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    // Always fail closed: every room defaults to bot_read_allowed=false and disclosure_approval_required=true.
    let rows = sqlx::query("SELECT id FROM rooms ORDER BY id ASC LIMIT 200")
        .fetch_all(executor)
        .await;
    let Ok(rows) = rows else {
        return Vec::new();
    };
    rows.into_iter()
        .filter_map(|row| row.try_get::<String, _>("id").ok())
        .map(|room_id| PortfolioRoomBotReadGrant {
            room_id,
            bot_read_allowed: false,
            disclosure_approval_required: true,
        })
        .collect()
}

fn synthetic_default_positions() -> (
    String,
    i64,
    PortfolioPositionsTargetMix,
    Vec<PortfolioPositionInput>,
    String,
) {
    (
        "USD".to_owned(),
        150,
        PortfolioPositionsTargetMix {
            equity_pct: 80.0,
            fixed_income_pct: 18.0,
            cash_pct: 2.0,
        },
        vec![
            PortfolioPositionInput {
                symbol: "NVDA".to_owned(),
                name: "NVIDIA Corp.".to_owned(),
                asset_class: PortfolioAssetClassWire::SingleNameEquity,
                shares: 140.0,
                last_price_cents: 13_800,
                cost_basis_cents: Some(1_540_000),
                sector: Some("Semiconductors".to_owned()),
            },
            PortfolioPositionInput {
                symbol: "VTI".to_owned(),
                name: "Vanguard Total Stock Market ETF".to_owned(),
                asset_class: PortfolioAssetClassWire::EquityEtf,
                shares: 200.0,
                last_price_cents: 32_840,
                cost_basis_cents: Some(5_900_000),
                sector: Some("Broad Market".to_owned()),
            },
            PortfolioPositionInput {
                symbol: "SGOV".to_owned(),
                name: "iShares 0-3 Month Treasury Bond ETF".to_owned(),
                asset_class: PortfolioAssetClassWire::FixedIncomeEtf,
                shares: 150.0,
                last_price_cents: 10_000,
                cost_basis_cents: Some(1_498_500),
                sector: Some("Short Treasury".to_owned()),
            },
        ],
        SYNTHETIC_DEFAULT_UPDATED_AT.to_owned(),
    )
}

fn live_empty_default() -> (
    String,
    i64,
    PortfolioPositionsTargetMix,
    Vec<PortfolioPositionInput>,
    String,
) {
    let now: chrono::DateTime<Utc> = std::time::SystemTime::now().into();
    (
        "USD".to_owned(),
        150,
        PortfolioPositionsTargetMix {
            equity_pct: 60.0,
            fixed_income_pct: 30.0,
            cash_pct: 10.0,
        },
        Vec::new(),
        now.to_rfc3339_opts(SecondsFormat::Secs, true),
    )
}

fn canonical_request_sha256(req: &PortfolioPositionsUpdateRequest) -> Result<String, Response> {
    let payload = serde_json::json!({
        "expected_revision": req.expected_revision,
        "base_currency": req.base_currency,
        "single_name_cap_tenths_pct": req.single_name_cap_tenths_pct,
        "target_mix": {
            "equity_pct": req.target_mix.equity_pct,
            "fixed_income_pct": req.target_mix.fixed_income_pct,
            "cash_pct": req.target_mix.cash_pct,
        },
        "positions": req.positions,
    });
    let bytes =
        serde_json::to_vec(&payload).map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    Ok(format!("{:x}", hasher.finalize()))
}

// ============================================================================
// HTTP Handlers (explicit owner-only authorization)
// ============================================================================

fn ensure_owner(caller: &AuthenticatedCaller) -> Result<(), Response> {
    if caller.session.principal.role != "owner" || caller.session.principal.kind != "human" {
        return Err(
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, PORTFOLIO_POSITIONS_PATH)
                .into_response(),
        );
    }
    Ok(())
}

pub(crate) async fn load_portfolio_payload(
    mode: Mode,
    pool: &SqlitePool,
    owner_id: &str,
    instance: &str,
) -> Result<PortfolioPositionsResponse, Response> {
    ensure_schema(pool)
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let mode_str = mode_key(mode);
    let row = sqlx::query(
        "SELECT revision, base_currency, single_name_cap_tenths_pct,
                target_equity_tenths_pct, target_fixed_income_tenths_pct,
                target_cash_tenths_pct, positions_json, updated_at
         FROM owner_portfolio_state
         WHERE mode = ?1 AND owner_principal_id = ?2",
    )
    .bind(mode_str)
    .bind(owner_id)
    .fetch_optional(pool)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;

    let grants = load_room_bot_read_grants(pool).await;

    if let Some(row) = row {
        let revision: i64 = row
            .try_get("revision")
            .map_err(|_| internal_problem(instance))?;
        let base_currency: String = row
            .try_get("base_currency")
            .map_err(|_| internal_problem(instance))?;
        let cap_tenths: i64 = row
            .try_get("single_name_cap_tenths_pct")
            .map_err(|_| internal_problem(instance))?;
        let eq_t: i64 = row
            .try_get("target_equity_tenths_pct")
            .map_err(|_| internal_problem(instance))?;
        let fi_t: i64 = row
            .try_get("target_fixed_income_tenths_pct")
            .map_err(|_| internal_problem(instance))?;
        let cash_t: i64 = row
            .try_get("target_cash_tenths_pct")
            .map_err(|_| internal_problem(instance))?;
        let positions_json: String = row
            .try_get("positions_json")
            .map_err(|_| internal_problem(instance))?;
        let updated_at: String = row
            .try_get("updated_at")
            .map_err(|_| internal_problem(instance))?;
        let positions: Vec<PortfolioPositionInput> =
            serde_json::from_str(&positions_json).map_err(|_| internal_problem(instance))?;
        let target_mix = PortfolioPositionsTargetMix {
            equity_pct: eq_t as f64 / 10.0,
            fixed_income_pct: fi_t as f64 / 10.0,
            cash_pct: cash_t as f64 / 10.0,
        };
        build_portfolio_response(
            revision,
            &base_currency,
            &positions,
            &target_mix,
            cap_tenths,
            grants,
            &updated_at,
        )
    } else {
        // Strict mode isolation: Live mode NEVER falls back to synthetic demo holdings.
        let (ccy, cap, mix, positions, updated_at) = match mode {
            Mode::Synthetic => synthetic_default_positions(),
            Mode::Live => live_empty_default(),
        };
        build_portfolio_response(0, &ccy, &positions, &mix, cap, grants, &updated_at)
    }
}

async fn get_positions(
    State(state): State<PortfolioPositionsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
) -> Result<Response, Response> {
    ensure_owner(&caller)?;
    let response = load_portfolio_payload(
        state.mode,
        &state.pool,
        &caller.session.principal.principal_id,
        PORTFOLIO_POSITIONS_PATH,
    )
    .await?;
    Ok(json_response(StatusCode::OK, response))
}

async fn put_positions(
    State(state): State<PortfolioPositionsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Response> {
    ensure_owner(&caller)?;
    if !is_application_json(&headers) {
        return Err(validation(
            PORTFOLIO_POSITIONS_PATH,
            "$body",
            "invalid_content_type",
            "Send a JSON request.",
        ));
    }
    let bytes =
        extract_strict_json_bytes(PORTFOLIO_POSITIONS_PATH, body, MAX_PORTFOLIO_BODY_BYTES)?;
    let req: PortfolioPositionsUpdateRequest = serde_json::from_slice(&bytes).map_err(|_| {
        validation(
            PORTFOLIO_POSITIONS_PATH,
            "$body",
            "invalid_portfolio_payload",
            "Request body does not match PortfolioPositionsUpdateRequest.",
        )
    })?;
    validate_update_request(&req)?;

    let fingerprint = canonical_request_sha256(&req)?;
    ensure_schema(&state.pool)
        .await
        .map_err(|_| ProblemDetails::unavailable(PORTFOLIO_POSITIONS_PATH).into_response())?;

    let mode = mode_key(state.mode);
    let owner_id = &caller.session.principal.principal_id;
    let now: chrono::DateTime<Utc> = std::time::SystemTime::now().into();
    let now_iso = now.to_rfc3339_opts(SecondsFormat::Secs, true);

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|_| ProblemDetails::unavailable(PORTFOLIO_POSITIONS_PATH).into_response())?;

    if let Some(ref idem_key) = req.idempotency_key {
        let existing = sqlx::query(
            "SELECT request_sha256, response_json FROM owner_portfolio_idempotency
             WHERE mode = ?1 AND owner_principal_id = ?2 AND idempotency_key = ?3",
        )
        .bind(mode)
        .bind(owner_id)
        .bind(idem_key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| ProblemDetails::unavailable(PORTFOLIO_POSITIONS_PATH).into_response())?;

        if let Some(row) = existing {
            let stored_hash: String = row
                .try_get("request_sha256")
                .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
            if stored_hash != fingerprint {
                return Err(portfolio_conflict_response(
                    PortfolioConflictCode::ConflictingIdempotencyKey,
                    PORTFOLIO_POSITIONS_PATH,
                ));
            }
            let stored_json: String = row
                .try_get("response_json")
                .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
            let cached: PortfolioPositionsResponse = serde_json::from_str(&stored_json)
                .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
            let _ = tx.rollback().await;
            return Ok(json_response(StatusCode::OK, cached));
        }
    }

    let current_rev_row = sqlx::query(
        "SELECT revision FROM owner_portfolio_state
         WHERE mode = ?1 AND owner_principal_id = ?2",
    )
    .bind(mode)
    .bind(owner_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| ProblemDetails::unavailable(PORTFOLIO_POSITIONS_PATH).into_response())?;

    let current_revision: i64 = match current_rev_row {
        Some(row) => row
            .try_get("revision")
            .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?,
        None => 0,
    };

    if req.expected_revision != current_revision {
        let _ = tx.rollback().await;
        return Err(portfolio_conflict_response(
            PortfolioConflictCode::StaleRevision,
            PORTFOLIO_POSITIONS_PATH,
        ));
    }

    let new_revision = current_revision + 1;
    let grants = load_room_bot_read_grants(&mut *tx).await;
    let response = build_portfolio_response(
        new_revision,
        &req.base_currency,
        &req.positions,
        &req.target_mix,
        req.single_name_cap_tenths_pct,
        grants,
        &now_iso,
    )?;

    let positions_json = serde_json::to_string(&req.positions)
        .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
    let target_eq_tenths = (req.target_mix.equity_pct * 10.0).round() as i64;
    let target_fi_tenths = (req.target_mix.fixed_income_pct * 10.0).round() as i64;
    let target_cash_tenths = (req.target_mix.cash_pct * 10.0).round() as i64;

    sqlx::query(
        "INSERT INTO owner_portfolio_state (
            mode, owner_principal_id, revision, base_currency, single_name_cap_tenths_pct,
            target_equity_tenths_pct, target_fixed_income_tenths_pct, target_cash_tenths_pct,
            positions_json, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
        ON CONFLICT(mode, owner_principal_id) DO UPDATE SET
            revision = excluded.revision,
            base_currency = excluded.base_currency,
            single_name_cap_tenths_pct = excluded.single_name_cap_tenths_pct,
            target_equity_tenths_pct = excluded.target_equity_tenths_pct,
            target_fixed_income_tenths_pct = excluded.target_fixed_income_tenths_pct,
            target_cash_tenths_pct = excluded.target_cash_tenths_pct,
            positions_json = excluded.positions_json,
            updated_at = excluded.updated_at",
    )
    .bind(mode)
    .bind(owner_id)
    .bind(new_revision)
    .bind(&req.base_currency)
    .bind(req.single_name_cap_tenths_pct)
    .bind(target_eq_tenths)
    .bind(target_fi_tenths)
    .bind(target_cash_tenths)
    .bind(&positions_json)
    .bind(&now_iso)
    .execute(&mut *tx)
    .await
    .map_err(|_| ProblemDetails::unavailable(PORTFOLIO_POSITIONS_PATH).into_response())?;

    if let Some(ref idem_key) = req.idempotency_key {
        let response_json = serde_json::to_string(&response)
            .map_err(|_| internal_problem(PORTFOLIO_POSITIONS_PATH))?;
        sqlx::query(
            "INSERT INTO owner_portfolio_idempotency (
                mode, owner_principal_id, idempotency_key, request_sha256, response_json, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(mode)
        .bind(owner_id)
        .bind(idem_key)
        .bind(&fingerprint)
        .bind(&response_json)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await
        .map_err(|_| ProblemDetails::unavailable(PORTFOLIO_POSITIONS_PATH).into_response())?;
    }

    tx.commit()
        .await
        .map_err(|_| ProblemDetails::unavailable(PORTFOLIO_POSITIONS_PATH).into_response())?;

    Ok(json_response(StatusCode::OK, response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use sqlx::sqlite::SqlitePoolOptions;
    use tower::ServiceExt;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE rooms (id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO rooms (id) VALUES ('room_night_wire')")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    fn owner_auth(mode: Mode) -> (AuthState, String) {
        let (auth, secret) = AuthState::generate_for_launcher(mode).unwrap();
        let established = auth.exchange(secret.expose_for_launcher()).unwrap();
        (auth, format!("tq_session={}", established.credential))
    }

    fn member_auth(mode: Mode) -> (AuthState, String) {
        let principal = crate::auth::SessionPrincipal {
            principal_id: "prn_member_1",
            display_name: "Member One",
            role: "member",
            kind: "human",
            owner_principal_id: Some("prn_owner_human"),
        };
        let auth =
            AuthState::from_bootstrap_secret_for_principal("member-secret-1234", mode, principal);
        let established = auth.exchange("member-secret-1234").unwrap();
        (auth, format!("tq_session={}", established.credential))
    }

    async fn send_json(
        router: Router,
        method: &str,
        cookie: &str,
        body: Option<String>,
    ) -> (StatusCode, Option<String>, Vec<u8>) {
        let builder = Request::builder()
            .method(method)
            .uri(PORTFOLIO_POSITIONS_PATH)
            .header("Host", "127.0.0.1:7313")
            .header("Cookie", cookie);
        let req = match body {
            Some(payload) => builder
                .header("Origin", "http://127.0.0.1:7313")
                .header("Content-Type", "application/json")
                .body(Body::from(payload))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let cc = resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (status, cc, bytes)
    }

    #[tokio::test]
    async fn owner_get_and_put_round_trip_with_breaches_and_fail_closed_room_grants() {
        let pool = test_pool().await;
        let (auth, cookie) = owner_auth(Mode::Synthetic);
        let app = router(PortfolioPositionsRoutesState::new(
            auth,
            Mode::Synthetic,
            pool,
        ));

        let (status, cc, bytes) = send_json(app.clone(), "GET", &cookie, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cc.as_deref(), Some("no-store"));
        let initial: PortfolioPositionsResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(initial.revision, 0);
        assert_eq!(initial.total_market_value_cents, 10_000_000);
        assert_eq!(initial.total_market_value_display, "$100,000.00");
        assert_eq!(initial.breaches.len(), 1);
        assert_eq!(initial.breaches[0].symbol, "NVDA");
        assert_eq!(initial.room_bot_read_grants.len(), 1);
        assert!(!initial.room_bot_read_grants[0].bot_read_allowed);
        assert!(initial.room_bot_read_grants[0].disclosure_approval_required);

        let update = serde_json::json!({
            "expected_revision": 0,
            "base_currency": "USD",
            "single_name_cap_tenths_pct": 150,
            "target_mix": { "equity_pct": 80.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
            "idempotency_key": "portfolio-update-001",
            "positions": [
                {
                    "symbol": "AAPL",
                    "name": "Apple Inc.",
                    "asset_class": "single_name_equity",
                    "shares": 100.0,
                    "last_price_cents": 20000,
                    "cost_basis_cents": 1500000,
                    "sector": "Technology"
                },
                {
                    "symbol": "VTI",
                    "name": "Vanguard Total Stock Market ETF",
                    "asset_class": "equity_etf",
                    "shares": 200.0,
                    "last_price_cents": 30000
                },
                {
                    "symbol": "CASH",
                    "name": "Cash",
                    "asset_class": "cash",
                    "shares": 20000.0,
                    "last_price_cents": 100
                }
            ]
        });

        let (put_status, put_cc, put_bytes) =
            send_json(app.clone(), "PUT", &cookie, Some(update.to_string())).await;
        assert_eq!(put_status, StatusCode::OK);
        assert_eq!(put_cc.as_deref(), Some("no-store"));
        let updated: PortfolioPositionsResponse = serde_json::from_slice(&put_bytes).unwrap();
        assert_eq!(updated.revision, 1);
        assert_eq!(updated.total_market_value_cents, 10_000_000);
        assert_eq!(updated.breaches.len(), 1);
        assert_eq!(updated.breaches[0].symbol, "AAPL");
        assert_eq!(updated.breaches[0].over_tenths_pct, 50);
        assert!(!updated.room_bot_read_grants[0].bot_read_allowed);

        // Stale revision fails closed with 409 stale_revision without mutating state.
        let (stale_status, stale_cc, stale_bytes) = send_json(
            app.clone(),
            "PUT",
            &cookie,
            Some(
                serde_json::json!({
                    "expected_revision": 0,
                    "base_currency": "USD",
                    "single_name_cap_tenths_pct": 150,
                    "target_mix": { "equity_pct": 80.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
                    "positions": []
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(stale_status, StatusCode::CONFLICT);
        assert_eq!(stale_cc.as_deref(), Some("no-store"));
        let stale_prob: PortfolioConflictProblem = serde_json::from_slice(&stale_bytes).unwrap();
        assert_eq!(stale_prob.code, PortfolioConflictCode::StaleRevision);

        let (_, _, after_bytes) = send_json(app, "GET", &cookie, None).await;
        let after: PortfolioPositionsResponse = serde_json::from_slice(&after_bytes).unwrap();
        assert_eq!(after.revision, 1);
        assert_eq!(after.positions.len(), 3);
    }

    #[tokio::test]
    async fn idempotency_key_replays_matching_and_rejects_conflicting_payload() {
        let pool = test_pool().await;
        let (auth, cookie) = owner_auth(Mode::Synthetic);
        let app = router(PortfolioPositionsRoutesState::new(
            auth,
            Mode::Synthetic,
            pool,
        ));

        let payload = serde_json::json!({
            "expected_revision": 0,
            "base_currency": "USD",
            "single_name_cap_tenths_pct": 150,
            "target_mix": { "equity_pct": 80.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
            "idempotency_key": "idem-key-unique-0001",
            "positions": []
        });
        let (s1, _, b1) = send_json(app.clone(), "PUT", &cookie, Some(payload.to_string())).await;
        assert_eq!(s1, StatusCode::OK);
        let (s2, _, b2) = send_json(app.clone(), "PUT", &cookie, Some(payload.to_string())).await;
        assert_eq!(s2, StatusCode::OK);
        assert_eq!(b1, b2);

        let conflict_payload = serde_json::json!({
            "expected_revision": 0,
            "base_currency": "EUR",
            "single_name_cap_tenths_pct": 150,
            "target_mix": { "equity_pct": 80.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
            "idempotency_key": "idem-key-unique-0001",
            "positions": []
        });
        let (s3, cc3, b3) =
            send_json(app, "PUT", &cookie, Some(conflict_payload.to_string())).await;
        assert_eq!(s3, StatusCode::CONFLICT);
        assert_eq!(cc3.as_deref(), Some("no-store"));
        let prob: PortfolioConflictProblem = serde_json::from_slice(&b3).unwrap();
        assert_eq!(prob.code, PortfolioConflictCode::ConflictingIdempotencyKey);
    }

    #[tokio::test]
    async fn non_owner_is_denied_on_get_and_put() {
        let pool = test_pool().await;
        let (auth, cookie) = member_auth(Mode::Synthetic);
        let app = router(PortfolioPositionsRoutesState::new(
            auth,
            Mode::Synthetic,
            pool,
        ));

        let (get_status, _, get_bytes) = send_json(app.clone(), "GET", &cookie, None).await;
        assert_eq!(get_status, StatusCode::FORBIDDEN);
        let get_prob: serde_json::Value = serde_json::from_slice(&get_bytes).unwrap();
        assert_eq!(get_prob["code"], "forbidden");

        let (put_status, _, put_bytes) = send_json(
            app,
            "PUT",
            &cookie,
            Some(
                serde_json::json!({
                    "expected_revision": 0,
                    "base_currency": "USD",
                    "single_name_cap_tenths_pct": 150,
                    "target_mix": { "equity_pct": 80.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
                    "positions": []
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(put_status, StatusCode::FORBIDDEN);
        let put_prob: serde_json::Value = serde_json::from_slice(&put_bytes).unwrap();
        assert_eq!(put_prob["code"], "forbidden");
    }

    #[tokio::test]
    async fn invalid_currency_negative_shares_and_bad_target_sum_return_400_without_writes() {
        let pool = test_pool().await;
        let (auth, cookie) = owner_auth(Mode::Synthetic);
        let app = router(PortfolioPositionsRoutesState::new(
            auth,
            Mode::Synthetic,
            pool,
        ));

        for bad in [
            serde_json::json!({
                "expected_revision": 0,
                "base_currency": "usd",
                "single_name_cap_tenths_pct": 150,
                "target_mix": { "equity_pct": 80.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
                "positions": []
            }),
            serde_json::json!({
                "expected_revision": 0,
                "base_currency": "USD",
                "single_name_cap_tenths_pct": 150,
                "target_mix": { "equity_pct": 80.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
                "positions": [{
                    "symbol": "AAPL",
                    "name": "Apple Inc.",
                    "asset_class": "single_name_equity",
                    "shares": -1.0,
                    "last_price_cents": 20000
                }]
            }),
            serde_json::json!({
                "expected_revision": 0,
                "base_currency": "USD",
                "single_name_cap_tenths_pct": 150,
                "target_mix": { "equity_pct": 70.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
                "positions": []
            }),
        ] {
            let (status, cc, _) =
                send_json(app.clone(), "PUT", &cookie, Some(bad.to_string())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "expected 400 for {bad}");
            assert_eq!(cc.as_deref(), Some("no-store"));
        }

        let (_, _, after_bytes) = send_json(app, "GET", &cookie, None).await;
        let after: PortfolioPositionsResponse = serde_json::from_slice(&after_bytes).unwrap();
        assert_eq!(after.revision, 0);
    }

    #[tokio::test]
    async fn live_mode_never_falls_back_to_synthetic_demo_holdings() {
        let pool = test_pool().await;
        // Write a synthetic portfolio first into the same pool to verify mode isolation.
        let (syn_auth, syn_cookie) = owner_auth(Mode::Synthetic);
        let syn_app = router(PortfolioPositionsRoutesState::new(
            syn_auth,
            Mode::Synthetic,
            pool.clone(),
        ));
        let (put_status, _, _) = send_json(
            syn_app,
            "PUT",
            &syn_cookie,
            Some(
                serde_json::json!({
                    "expected_revision": 0,
                    "base_currency": "USD",
                    "single_name_cap_tenths_pct": 150,
                    "target_mix": { "equity_pct": 80.0, "fixed_income_pct": 18.0, "cash_pct": 2.0 },
                    "positions": [{
                        "symbol": "NVDA",
                        "name": "NVIDIA Corp.",
                        "asset_class": "single_name_equity",
                        "shares": 10.0,
                        "last_price_cents": 13800
                    }]
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(put_status, StatusCode::OK);

        let (auth, cookie) = owner_auth(Mode::Live);
        let app = router(PortfolioPositionsRoutesState::new(auth, Mode::Live, pool));

        let (status, _, bytes) = send_json(app, "GET", &cookie, None).await;
        assert_eq!(status, StatusCode::OK);
        let resp: PortfolioPositionsResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(resp.revision, 0);
        assert!(resp.positions.is_empty());
        assert_eq!(resp.total_market_value_cents, 0);
        assert_eq!(resp.total_market_value_display, "$0.00");
    }
}
