//! Daily prices for the private chart and separately authorized bot lookups.
use axum::Extension;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::bot_egress::{BotEgressPolicy, EgressDenial};
use crate::bot_extensions_routes::BotExtensionsRoutesState;
use crate::bot_tools_live::{fetch_market_chart, market_chart_url};
use crate::config::Mode;
use crate::errors::{ForbiddenCode, ProblemDetails};
use crate::policy_guard::AuthenticatedCaller;
use crate::routes::{
    StrictNoDuplicateKeys, extract_strict_json_bytes, is_application_json, json_response,
    validation,
};

pub(crate) const PATH: &str = "/api/v1/market/history";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChartRequest {
    symbol: String,
    range: String,
}

impl ChartRequest {
    fn valid(&self) -> bool {
        matches!(self.range.as_str(), "1mo" | "3mo" | "6mo" | "1y")
            && self.symbol.len() <= 16
            && self
                .symbol
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && self
                .symbol
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-'))
    }
}

pub(crate) async fn history(
    State(state): State<BotExtensionsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Response> {
    if state.mode != Mode::Live
        || caller.session.principal.role != "owner"
        || caller.session.principal.kind != "human"
    {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, PATH).into_response());
    }
    if !is_application_json(&headers) {
        return Err(validation(
            PATH,
            "$body",
            "invalid_content_type",
            "Send a JSON request.",
        ));
    }
    let bytes = extract_strict_json_bytes(PATH, body, 512)?;
    let Some(request) = serde_json::from_slice::<ChartRequest>(&bytes)
        .ok()
        .filter(ChartRequest::valid)
    else {
        return Err(validation(
            PATH,
            "$body",
            "invalid_chart_request",
            "Choose a stock or ETF symbol and a supported period.",
        ));
    };
    let url = market_chart_url(&request.symbol, &request.range);
    let policy = BotEgressPolicy::allowlist(["query1.finance.yahoo.com"]);
    let unavailable = || ProblemDetails::unavailable(PATH).into_response();
    let (_, response) = fetch_market_chart(&url, &policy)
        .await
        .map_err(|_| unavailable())?;
    let history = parse_chart(&request, &response, std::time::SystemTime::now().into())
        .ok_or_else(unavailable)?;
    Ok(json_response(StatusCode::OK, history))
}

struct SessionBar {
    slot: usize,
    date: chrono::NaiveDate,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: Option<u64>,
}

struct DailyPrices {
    currency: String,
    precision: usize,
    sessions: Vec<SessionBar>,
    note: String,
}

// The feed contains other instruments and metadata. Select just the daily
// quote series, match its identity and never zip or shift unequal columns.
fn daily_prices(request: &ChartRequest, body: &str, fetched: DateTime<Utc>) -> Option<DailyPrices> {
    serde_json::from_str::<StrictNoDuplicateKeys>(body).ok()?;
    let data: Value = serde_json::from_str(body).ok()?;
    let chart = &data["chart"];
    let result = chart["result"].as_array()?;
    let [series] = result.as_slice() else {
        return None;
    };
    let meta = &series["meta"];
    let currency = meta["currency"].as_str()?;
    let offset = meta["gmtoffset"].as_i64()?;
    let precision = usize::try_from(meta["priceHint"].as_u64()?)
        .ok()?
        .clamp(2, 8);
    if !chart.get("error")?.is_null()
        || meta["symbol"] != request.symbol
        || meta["range"] != request.range
        || meta["dataGranularity"] != "1d"
        || !matches!(meta["instrumentType"].as_str()?, "EQUITY" | "ETF")
        || currency.len() != 3
        || !currency.bytes().all(|c| c.is_ascii_alphabetic())
        || !(-43200..=50400).contains(&offset)
    {
        return None;
    }
    let times = series["timestamp"].as_array()?;
    let quotes = &series["indicators"]["quote"][0];
    if !(1..=370).contains(&times.len())
        || ["open", "high", "low", "close", "volume"]
            .iter()
            .any(|&field| quotes[field].as_array().map(Vec::len) != Some(times.len()))
    {
        return None;
    }

    let price = |value: f64| format!("{value:.precision$}");
    let mut sessions = Vec::with_capacity(times.len());
    let mut previous_day = None;
    for (slot, timestamp) in times.iter().enumerate() {
        let seconds = timestamp.as_i64()?;
        if seconds < 0 || seconds > fetched.timestamp() {
            return None;
        }
        let date = DateTime::from_timestamp(seconds.checked_add(offset)?, 0)?.date_naive();
        if previous_day >= Some(date) {
            return None;
        }
        previous_day = Some(date);
        // A null close, including the current open session, isn't a trade at zero.
        let raw = ["open", "high", "low", "close"].map(|field| &quotes[field][slot]);
        if raw.iter().any(|value| value.is_null()) {
            continue;
        }
        let amount = |value: &Value| {
            let number = value.as_f64()?;
            if !(0.0..1e12).contains(&number) {
                return None;
            }
            // Use the same precision for direction, coordinates and tabular values.
            price(number)
                .parse::<f64>()
                .ok()
                .filter(|n| *n > 0.0 && *n < 1e12)
        };
        let [open, high, low, close] = raw;
        let (open, high, low, close) = (amount(open)?, amount(high)?, amount(low)?, amount(close)?);
        if high < open.max(close) || low > open.min(close) {
            return None;
        }
        let volume = &quotes["volume"][slot];
        let volume = if volume.is_null() {
            None
        } else {
            Some(volume.as_u64()?)
        };
        sessions.push(SessionBar {
            slot,
            date,
            open,
            high,
            low,
            close,
            volume,
        });
    }
    if sessions.is_empty() {
        return None;
    }
    let mut note =
        "Daily prices may be delayed. The latest session may still be trading.".to_owned();
    match times.len() - sessions.len() {
        0 => (),
        1 => note.push_str(" One session with incomplete prices was omitted."),
        count => note.push_str(&format!(
            " {count} sessions with incomplete prices were omitted."
        )),
    }
    Some(DailyPrices {
        currency: currency.to_owned(),
        precision,
        sessions,
        note,
    })
}

// Do a new lookup under the bot's own website rules. This path never reads
// the owner's chart, portfolio, browser state or private history endpoint.
pub(crate) async fn bot_price_history(
    arguments: &Value,
    policy: &BotEgressPolicy,
) -> Result<(String, String), EgressDenial> {
    let invalid = || {
        EgressDenial::new(
            "invalid_chart_request",
            "Choose a stock or ETF symbol and a period of 1mo, 3mo, 6mo or 1y.",
        )
    };
    let mut request: ChartRequest =
        serde_json::from_value(arguments.clone()).map_err(|_| invalid())?;
    request.symbol.make_ascii_uppercase();
    if !request.valid() {
        return Err(invalid());
    }
    let url = market_chart_url(&request.symbol, &request.range);
    let (source, response) = fetch_market_chart(&url, policy).await?;
    let fetched = std::time::SystemTime::now().into();
    let content = price_evidence(&request, &response, fetched).ok_or_else(|| {
        EgressDenial::new(
            "history_unavailable",
            "Could not verify two or more daily prices for this ticker and period.",
        )
    })?;
    Ok((source, content))
}

fn price_evidence(request: &ChartRequest, body: &str, fetched: DateTime<Utc>) -> Option<String> {
    let DailyPrices {
        currency,
        precision,
        sessions,
        note,
    } = daily_prices(request, body, fetched)?;
    let [first, .., latest] = sessions.as_slice() else {
        return None;
    };
    let dated = |bar: &SessionBar| format!("{} {:.precision$}", bar.date, bar.close);
    let comparison = |base: &SessionBar| {
        let delta = latest.close - base.close;
        let change = delta / base.close * 100.0;
        format!(
            "{} to {} ({change:+.2}%, {delta:+.precision$} {currency})",
            dated(base),
            dated(latest)
        )
    };
    let mut lines = vec![
        format!(
            "{} daily closes in {currency}, {} requested, {} observations. First to last available: {}.",
            request.symbol,
            request.range,
            sessions.len(),
            comparison(first)
        ),
        format!(
            "Retrieved {}. Price changes exclude dividends. {note}",
            fetched.to_rfc3339_opts(SecondsFormat::Secs, true)
        ),
    ];
    // Use original slots so an omitted session never shifts the comparison.
    for count in [5, 21] {
        if let Some(base) = sessions.iter().find(|bar| bar.slot + count == latest.slot) {
            lines.push(format!("{count} trading sessions: {}.", comparison(base)));
        }
    }
    lines.extend(sessions.iter().map(dated));
    Some(lines.join("\n"))
}

fn parse_chart(request: &ChartRequest, body: &str, fetched: DateTime<Utc>) -> Option<Value> {
    let DailyPrices {
        currency,
        precision,
        sessions,
        note,
    } = daily_prices(request, body, fetched)?;
    let price = |value: f64| format!("{value:.precision$}");
    let first = sessions.first()?;
    let top = sessions.iter().fold(first.high, |a, s| a.max(s.high));
    let bottom = sessions.iter().fold(first.low, |a, s| a.min(s.low));
    let peak = sessions
        .iter()
        .filter_map(|s| s.volume)
        .max()
        .unwrap_or(0)
        .max(1);
    let y = |p: f64| {
        if top == bottom {
            5000
        } else {
            ((top - p) / (top - bottom) * 10000.0).round() as u32
        }
    };
    let bars: Vec<_> = sessions.iter().map(|bar| {
        let direction = match bar.close.total_cmp(&bar.open) {
            std::cmp::Ordering::Greater => "up",
            std::cmp::Ordering::Less => "down",
            std::cmp::Ordering::Equal => "flat",
        };
        json!({
            "slot": bar.slot, "date": bar.date,
            "open": price(bar.open), "high": price(bar.high),
            "low": price(bar.low), "close": price(bar.close),
            "volume": bar.volume.map(terminalq_finance::valuation::format_with_commas).unwrap_or_else(|| "Unavailable".into()),
            "direction": direction,
            "open_y": y(bar.open), "high_y": y(bar.high),
            "low_y": y(bar.low), "close_y": y(bar.close),
            "volume_height": (bar.volume.unwrap_or(0) as f64 / peak as f64 * 10000.0).round() as u32,
        })
    }).collect();
    Some(json!({
        "symbol": request.symbol, "range": request.range, "currency": currency,
        "source": "Yahoo Finance", "fetched_at": fetched.to_rfc3339_opts(SecondsFormat::Secs, true),
        "scale": [price(top), price((top+bottom)/2.0), price(bottom)], "note": note, "bars": bars
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_chart_uses_ohlc_not_adjusted_closes_and_leaves_missing_sessions_blank() {
        let request = ChartRequest {
            symbol: "EXMP".into(),
            range: "1mo".into(),
        };
        let expected: Value = serde_json::from_str(include_str!(
            "../../../contracts/examples/market-history.json"
        ))
        .unwrap();
        let now = expected["fetched_at"]
            .as_str()
            .unwrap()
            .parse::<DateTime<Utc>>()
            .unwrap();
        let mut result = json!({
            "meta": {"symbol":"EXMP","currency":"USD","instrumentType":"EQUITY",
                     "gmtoffset":-18000,"priceHint":2,"range":"1mo","dataGranularity":"1d"},
            "timestamp":[1768401000,1768487400],
            "indicators":{"quote":[{"open":[21,23.5],"close":[23.0000002,22],"high":[24,23.5],
                "low":[20,21],"volume":[400,200]}], "adjclose":[{"adjclose":[19,18]}]}
        });
        let body = |series: &Value| json!({"chart":{"result":[series],"error":null}}).to_string();
        let project = |series: &Value| parse_chart(&request, &body(series), now);
        assert_eq!(project(&result).unwrap(), expected);
        let summary = price_evidence(&request, &body(&result), now).unwrap();
        assert!(summary.contains("2026-01-14 23.00 to 2026-01-15 22.00 (-4.35%, -1.00 USD)"));
        assert!(summary.contains("Price changes exclude dividends."));
        assert!(!summary.contains("19.00"));
        result["indicators"]["quote"][0]["close"][0] = Value::Null;
        assert!(price_evidence(&request, &body(&result), now).is_none());
        let partial = project(&result).unwrap();
        assert_eq!(partial["bars"][0]["slot"], 1);
        assert!(partial["note"].as_str().unwrap().contains("omitted"));
        result["indicators"]["quote"][0]["high"][1] = json!(19.1);
        assert!(project(&result).is_none());
        result["indicators"]["quote"][0]["high"][1] = json!(23.5);
        result["meta"]["symbol"] = json!("OTHER");
        assert!(project(&result).is_none());
        result["meta"]["symbol"] = json!("EXMP");
        result["timestamp"] = json!([1768487400, 1768487400]);
        assert!(project(&result).is_none());
        result["timestamp"] = json!([1768487400]);
        assert!(project(&result).is_none());
    }

    #[test]
    fn incomplete_daily_prices_never_shift_the_five_session_comparison() {
        let request = ChartRequest {
            symbol: "EXMP".into(),
            range: "3mo".into(),
        };
        let mut series = json!({
            "meta": {"symbol":"EXMP","currency":"USD","instrumentType":"ETF",
                     "gmtoffset":0,"priceHint":2,"range":"3mo","dataGranularity":"1d"},
            "timestamp":[86400,172800,259200,345600,432000,518400,604800],
            "indicators":{"quote":[{"open":vec![4; 7],"high":vec![8; 7],"low":vec![1; 7],
                "close":[1,4,5,null,5,5,6],"volume":vec![Value::Null; 7]}]}
        });
        let evidence = |series: &Value| {
            price_evidence(
                &request,
                &json!({"chart":{"result":[series],"error":null}}).to_string(),
                DateTime::from_timestamp(700000, 0).unwrap(),
            )
            .unwrap()
        };
        let prices = evidence(&series);
        assert!(prices.contains("One session with incomplete prices was omitted"));
        assert!(prices.contains(
            "5 trading sessions: 1970-01-03 4.00 to 1970-01-08 6.00 (+50.00%, +2.00 USD)"
        ));
        series["indicators"]["quote"][0]["close"][1] = Value::Null;
        assert!(!evidence(&series).contains("5 trading sessions"));
    }
}
