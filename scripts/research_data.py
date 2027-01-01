"""Public evidence for three operator-selected research questions. No portfolio access."""
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal, ROUND_HALF_UP
from functools import cache
import http.client
import json
import re
import time

SEC = "data.sec.gov"
MARKET = "query1.finance.yahoo.com"
ISSUERS = {"NVDA": "0001045810", "AMD": "0000002488"}
PROFIT = "NetIncomeLoss"
CASH = "NetCashProvidedByUsedInOperatingActivities"
UTC = timezone.utc


def require(test, reason):
    if not test:
        raise RuntimeError(reason)


def fetch(host, path, contact):
    # Only fixed public endpoints. Don't forward contact details across redirects.
    require(host in (SEC, MARKET), "Unknown provider")
    agent = "Mozilla/5.0 (compatible; TerminalQ-Quotes/0.1)"
    if host == SEC:
        time.sleep(.25)
        agent = "TerminalQ research " + contact
    client = http.client.HTTPSConnection(host, timeout=12)
    try:
        client.request("GET", path, headers={"User-Agent": agent, "Accept": "application/json"})
        response = client.getresponse()
        require(response.status == 200, f"{host} returned HTTP {response.status}")
        body = response.read(524289)
        require(len(body) <= 524288, f"{host} response too large")
        return json.loads(body, parse_float=Decimal)
    finally:
        client.close()


def issuer(symbol, data):
    require(data["cik"] == ISSUERS[symbol] and symbol in data["tickers"], "SEC issuer mismatch")
    return data


def filing(data, form, now):
    recent = data["filings"]["recent"]
    index = recent["form"].index(form)
    accession = recent["accessionNumber"][index]
    accepted = datetime.fromisoformat(recent["acceptanceDateTime"][index])
    document = recent["primaryDocument"][index]
    require(re.fullmatch(r"\d{10}-\d{2}-\d{6}", accession)
            and re.fullmatch(r"[A-Za-z0-9_-]+\.htm", document)
            and accepted.tzinfo == UTC and accepted <= now, "Invalid filing record")
    url = f"https://www.sec.gov/Archives/edgar/data/{int(data['cik'])}/{accession.replace('-', '')}/{document}"
    return accession, accepted, date.fromisoformat(recent["reportDate"][index]), url


def chart(symbol, payload, now):
    result, = payload["chart"]["result"]
    meta = result["meta"]
    require(payload["chart"]["error"] is None and meta["symbol"] == symbol
            and meta["currency"] == "USD" and meta["exchangeTimezoneName"] == "America/New_York",
            "Market data mismatch")
    stamps = result["timestamp"]
    prices = result["indicators"]["quote"][0]["close"]
    require(stamps and all(type(t) is int for t in stamps) and len(stamps) == len(prices) and stamps == sorted(set(stamps))
            and 0 <= now.timestamp() - stamps[-1] < 5 * 86400, "Missing or stale prices")
    return meta, dict(zip(stamps, prices, strict=True))


def price(value):
    require(type(value) in (Decimal, int) and 0 < value < 1_000_000, "Invalid price")
    return Decimal(value)


def morning(data, payload, now):
    meta, bars = chart("NVDA", payload, now)
    pre = meta["currentTradingPeriod"]["pre"]
    last = pre["end"] - 300
    require(pre["start"] <= last and 0 <= now.timestamp() - pre["end"] < 5 * 86400
            and meta["dataGranularity"] == "5m", "No completed premarket session")
    previous, before_open = price(meta["chartPreviousClose"]), price(bars.get(last))
    change = (before_open / previous - 1) * 100
    _, accepted, _, url = filing(data, "8-K", now)
    if accepted.timestamp() >= pre["end"]:
        timing = "at or after the bar closed, too late for the acceptance itself to cause the earlier move"
    elif accepted.timestamp() >= last:
        timing = "during the bar"
    else:
        timing = "before the bar"
    return (f"NVDA · Previous regular close ${previous:.2f}. Five-minute bar starting "
            f"{datetime.fromtimestamp(last, UTC):%Y-%m-%d %H:%M} UTC closed at ${before_open:.4f} "
            f"before the open ({change:+.2f}%).\n"
            f"Most recent SEC 8-K accepted {accepted:%Y-%m-%d %H:%M:%S} UTC, {timing}. "
            "The acceptance time does not date the underlying event. No filing text or news search was supplied.\n"
            f"{url}\nhttps://{MARKET}/v8/finance/chart/NVDA?interval=5m&range=1d&includePrePost=true")


def earnings(data, profit, cash, now):
    accession, accepted, end, url = filing(data, "10-Q", now)
    require(timedelta(0) <= now - accepted < timedelta(days=155)
            and timedelta(0) <= accepted.date() - end <= timedelta(days=90), "Latest 10-Q is stale")

    def observations(concept, tag):
        require(concept["cik"] == int(data["cik"]) and concept["tag"] == tag
                and concept["taxonomy"] == "us-gaap", "Mismatched SEC concept")
        values = {}
        for row in concept["units"]["USD"]:
            if row["accn"] == accession and row["form"] == "10-Q":
                period = date.fromisoformat(row["start"]), date.fromisoformat(row["end"])
                require(type(row["val"]) is int and values.setdefault(period, row["val"]) == row["val"],
                        "Conflicting filing values")
        return values

    income = observations(profit, PROFIT)
    operating = observations(cash, CASH)
    # Cash flow statements are cumulative. Match both boundaries, including the comparative year.
    periods = sorted(operating, key=lambda p: p[1])
    require(len(periods) == 2 and periods[-1][1] == end and set(periods) <= income.keys()
            and all(350 <= (b - a).days <= 380 for a, b in zip(*periods))
            and all(75 <= (stop - start).days <= 290 for start, stop in periods), "No matched YTD comparison")
    lines = [f"NVDA · 10-Q filed {accepted:%Y-%m-%d} · Fiscal year to date, USD"]
    for period in periods:
        require(income[period] > 0, "Cash conversion requires positive earnings")
        ratio = Decimal(operating[period]) * 100 / income[period]
        lines.append(f"{period[0]} to {period[1]} · Net income ${income[period]:,}, operating cash flow "
                     f"${operating[period]:,}, cash from operations / net income {ratio:.1f}%.")
    return "\n".join(lines + [f"SEC XBRL · {PROFIT} and {CASH}", url])


def risk(issuers, charts, now):
    total = Decimal("100000")
    invested = Decimal(0)
    session = None
    rows = ["Model portfolio · $100,000 USD · Hypothetical 10% fall in both semiconductor stocks, cash unchanged."]
    for symbol, shares in (("NVDA", 100), ("AMD", 30)):
        require(issuers[symbol]["sic"] == "3674", "Shared SEC semiconductor classification unavailable")
        meta, bars = chart(symbol, charts[symbol], now)
        regular = meta["currentTradingPeriod"]["regular"]
        require(meta["dataGranularity"] == "1d" and regular["start"] == max(bars)
                and regular["end"] <= now.timestamp() and regular["end"] - 300 <= meta["regularMarketTime"] <= regular["end"] + 300
                and session in (None, regular["end"]), "Need matching completed sessions")
        session = regular["end"]
        raw_close = bars[regular["start"]]
        if raw_close is None:
            raw_close = meta.get("regularMarketPrice")
        close = price(raw_close).quantize(Decimal(".01"), ROUND_HALF_UP)
        value = shares * close
        invested += value
        rows.append(f"{symbol} · {shares} shares × ${close:.2f} = ${value:,.2f}. Hypothetical loss ${value/10:,.2f}.")
    require(invested <= total, "Model positions exceed the cash budget")
    rows.append(f"{datetime.fromtimestamp(session, UTC):%Y-%m-%d %H:%M} UTC close · SEC SIC 3674 exposure "
                f"${invested:,.2f} ({invested*100/total:.2f}%), cash ${total-invested:,.2f}. "
                f"Scenario loss ${invested/10:,.2f} ({invested*10/total:.2f}%). No prediction or trade.")
    for symbol, cik in ISSUERS.items():
        rows.extend([f"https://{SEC}/submissions/CIK{cik}.json",
                     f"https://{MARKET}/v8/finance/chart/{symbol}?interval=1d&range=5d"])
    return "\n".join(rows)


def collect(case, contact):
    @cache
    def submissions(symbol):
        return issuer(symbol, fetch(SEC, f"/submissions/CIK{ISSUERS[symbol]}.json", contact))

    def concept(tag):
        return fetch(SEC, f"/api/xbrl/companyconcept/CIK{ISSUERS['NVDA']}/us-gaap/{tag}.json", contact)

    def prices(symbol, query):
        return fetch(MARKET, f"/v8/finance/chart/{symbol}?{query}", contact)

    scenarios = []

    def add(title, evidence, lead, challenge, limit=""):
        questions = [lead, challenge, ("atlas", "Reconcile the two analysts. State the conclusion, a limit and the next check." + limit)]
        scenarios.append(dict(title=title, evidence=f"Public data retrieved {datetime.now(UTC):%Y-%m-%d %H:%M UTC}\n{evidence}",
                              questions=questions))

    try:
        if case in ("brief", "all"):
            add("Morning brief", morning(submissions("NVDA"), prices("NVDA", "interval=5m&range=1d&includePrePost=true"),
                                         datetime.now(UTC)),
                ("mara", "Quantify the NVDA premarket move. Leave its cause open."),
                ("ledger", "Compare the timestamps. Distinguish acceptance of the filing from the underlying event."),
                " Keep the cause open. Respect the sequence of events and do not imply anyone searched the news.")
        if case in ("earnings", "all"):
            add("Earnings quality", earnings(submissions("NVDA"), concept(PROFIT), concept(CASH), datetime.now(UTC)),
                ("quill", "How did NVDA’s year-to-date net income and operating cash flow change? Compare the ratios."),
                ("vigil", "Challenge the conclusion. What can the two reporting periods leave unexplained?"))
        if case in ("risk", "all"):
            add("Shared risk", risk({s: submissions(s) for s in ISSUERS},
                                    {s: prices(s, "interval=1d&range=5d") for s in ISSUERS}, datetime.now(UTC)),
                ("vigil", "In this model, what is the joint semiconductor exposure and hypothetical loss?"),
                ("mara", "What shared exposure matters and what cannot be inferred about their correlation?"))
    except (ValueError, ArithmeticError, KeyError, IndexError, TypeError, AttributeError, OSError, http.client.HTTPException):
        raise RuntimeError("Cannot validate the selected public sources. No room created.") from None
    return scenarios
