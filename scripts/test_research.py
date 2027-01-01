#!/usr/bin/env -S python3 -B
"""Offline regressions for the local research operator. Never opens a socket."""
import json
from pathlib import Path
import runpy
import sqlite3
import subprocess
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from unittest.mock import patch

import research_data as data

SCRIPT = Path(__file__).with_name("research")
NOW = datetime(2026, 2, 1, tzinfo=timezone.utc)
STAMP = int(NOW.timestamp()) - 36000
ACCESSION = "0000000001-26-000001"


def source(form="10-Q"):
    recent = dict(form=[form], accessionNumber=[ACCESSION], acceptanceDateTime=["2026-01-27T12:00:00Z"],
                  primaryDocument=["report.htm"], reportDate=["2025-12-31"])
    return dict(cik=data.ISSUERS["NVDA"], tickers=["NVDA"], filings=dict(recent=recent), sic="3674")


def prices(symbol="NVDA", daily=True):
    times = dict(pre=dict(start=STAMP-1200, end=STAMP+300), regular=dict(start=STAMP, end=STAMP+23000))
    meta = dict(symbol=symbol, currency="USD", exchangeTimezoneName="America/New_York",
                regularMarketTime=STAMP+23000, chartPreviousClose=80, currentTradingPeriod=times,
                dataGranularity="1d" if daily else "5m")
    result = dict(meta=meta, timestamp=[STAMP], indicators=dict(quote=[dict(close=[100])]))
    return dict(chart=dict(result=[result], error=None))


def concept(tag):
    points = [dict(accn=ACCESSION, form="10-Q", start=f"{year}-04-01", end=f"{year}-12-31", val=amount)
              for year, amount in ((2024, 20), (2025, 40 if tag == data.PROFIT else 30))]
    return dict(cik=1045810, taxonomy="us-gaap", tag=tag, units=dict(USD=points))


class PublicResearch(unittest.TestCase):
    def test_preview_and_no_opt_in(self):
        for flags, status in [([], 0), (["--live"], 2)]:
            result = subprocess.run([SCRIPT, "all", *flags], env={}, capture_output=True)
            self.assertEqual(result.returncode, status)
        with patch.object(data.http.client, "HTTPSConnection") as connection:
            with self.assertRaises(RuntimeError):
                data.fetch("other.invalid", "/", "research@example.test")
            connection.assert_not_called()

    def test_preopen_bar_and_timestamp(self):
        text = data.morning(source("8-K"), prices(daily=False), NOW)
        self.assertIn("+25.00%", text)
        self.assertIn("2026-01-27 12:00:00 UTC", text)

    def test_premarket_timing_distinguishes_acceptance_from_the_underlying_event(self):
        for offset, timing in [(-1, "before the bar"), (0, "during the bar"), (299, "during the bar"),
                               (300, "at or after the bar closed"), (301, "at or after the bar closed")]:
            filing = source("8-K")
            accepted = datetime.fromtimestamp(STAMP + offset, timezone.utc)
            filing["filings"]["recent"]["acceptanceDateTime"] = [accepted.isoformat()]
            with patch.object(data, "fetch", side_effect=[filing, prices(daily=False)]), \
                    patch.object(data, "datetime", wraps=datetime) as clock:
                clock.now.return_value = NOW
                case, = data.collect("brief", "research@example.test")
            self.assertIn(timing, case["evidence"])
            self.assertEqual("too late" in case["evidence"], offset >= 300)
            self.assertIn("underlying event", case["questions"][1][1])
            self.assertIn("cause open", case["questions"][2][1])

    def test_earnings_question_does_not_assume_growth(self):
        for income in (10, 20, 40):
            profit = concept(data.PROFIT)
            profit["units"]["USD"][1]["val"] = income
            with patch.object(data, "fetch", side_effect=[source(), profit, concept(data.CASH)]), \
                    patch.object(data, "datetime", wraps=datetime) as clock:
                clock.now.return_value = NOW
                case, = data.collect("earnings", "research@example.test")
            self.assertNotIn("higher", case["questions"][0][1])
            self.assertIn(f"Net income ${income:,},", case["evidence"])

    def test_reject_missing_and_stale_bars(self):
        for symbol, now in (("AMD", NOW), ("NVDA", NOW + timedelta(days=6)), ("NVDA", NOW)):
            payload = prices(symbol, daily=False)
            if symbol == "NVDA" and now == NOW:
                payload["chart"]["result"][0]["indicators"]["quote"][0]["close"] = [None]
            with self.assertRaises(RuntimeError):
                data.morning(source("8-K"), payload, now)

    def test_matching_cash_comparison_excludes_quarter(self):
        profits = concept(data.PROFIT)
        points = profits["units"]["USD"]
        points.append(dict(points[1], start="2025-10-01", val=18))
        self.assertIn("75.0%", data.earnings(source(), profits, concept(data.CASH), NOW))

    def test_reject_different_period_or_filing_and_conflicting_values(self):
        for change in [dict(accn="other"), dict(start="2025-04-02"), dict(val=0), dict(val=42)]:
            income = concept(data.PROFIT)
            points = income["units"]["USD"]
            if change == dict(val=42):
                points.append(dict(points[1], **change))
            else:
                points[1].update(change)
            with self.assertRaises(RuntimeError):
                data.earnings(source(), income, concept(data.CASH), NOW)

    def test_joint_shock_requires_matching_closes_and_industry(self):
        issuers = {s: source() for s in data.ISSUERS}
        charts = {s: prices(s) for s in data.ISSUERS}
        self.assertIn("Scenario loss $1,300.00 (1.30%)", data.risk(issuers, charts, NOW))
        issuers["AMD"]["sic"] = "0000"
        with self.assertRaises(RuntimeError):
            data.risk(issuers, charts, NOW)
        issuers["AMD"]["sic"] = "3674"
        charts["AMD"]["chart"]["result"][0]["meta"]["currentTradingPeriod"]["regular"]["end"] += 10
        with self.assertRaises(RuntimeError):
            data.risk(issuers, charts, NOW)
        # Yahoo Finance can leave the completed daily candle's close null while reporting
        # the verified session close in meta.regularMarketPrice at regularMarketTime == regular.end.
        charts_null = {s: prices(s) for s in data.ISSUERS}
        for sym in data.ISSUERS:
            entry = charts_null[sym]["chart"]["result"][0]
            entry["indicators"]["quote"][0]["close"] = [None]
            entry["meta"]["regularMarketPrice"] = 100
        self.assertIn("Scenario loss $1,300.00 (1.30%)", data.risk(issuers, charts_null, NOW))
        charts_null["AMD"]["chart"]["result"][0]["meta"].pop("regularMarketPrice")
        with self.assertRaises(RuntimeError):
            data.risk(issuers, charts_null, NOW)

    def test_verify_requires_matching_completed_live_run(self):
        verify = runpy.run_path(str(SCRIPT))["verify_results"]
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "live").mkdir()
            connection = sqlite3.connect(home / "live/store.sqlite3")
            self.addCleanup(connection.close)
            connection.executescript("""
                CREATE TABLE bot_runs(run_id,turn_id,room_id,bot_principal_id,status,completion_outcome,
                  tool_calls_used,execution_mode,actual_model_id,actual_harness_id);
                CREATE TABLE room_bot_runs(run_id,turn_id,room_id,bot_principal_id,status,contribution_id);
                CREATE TABLE room_messages(bot_run_id,turn_id,room_id,author_principal_id,status,contribution_id,body);
                INSERT INTO bot_runs VALUES(1,2,3,'prn_atlas_bot','completed','complete',0,'live','llm.primary','local_anvil');
                INSERT INTO room_bot_runs VALUES(1,2,3,'prn_atlas_bot','completed',4);
                INSERT INTO room_messages VALUES(1,2,3,'prn_atlas_bot','filed',4,'answer');
            """)
            reply = dict(analyst="Atlas", run=1, turn=2, contribution=4, reply="answer")
            scenarios = [dict(title="test", evidence="evidence", questions=[("atlas", "")])]
            def check(**updates):
                return verify(home, json.dumps(dict(title="test", evidence="evidence", room=3, replies=[dict(reply, **updates)]), ensure_ascii=False) + "\n", scenarios)
            self.assertEqual(check()[0]["mode"], "live")
            for separator in ("\u2028", "\u2029", "\x85"):
                value = "first" + separator + "second"
                connection.execute("UPDATE room_messages SET body=?", (value,))
                connection.commit()
                self.assertEqual(check(reply=value)[0]["replies"][0]["reply"], value)
            connection.execute("UPDATE room_messages SET body='answer'")
            connection.commit()
            for bad in [dict(reply="wrong"), dict(contribution=8), dict(analyst="Mara")]:
                with self.assertRaises(RuntimeError):
                    check(**bad)
            for field, value in (("execution_mode", "synthetic"), ("status", "failed"), ("actual_model_id", "other")):
                connection.execute(f"UPDATE bot_runs SET {field}=?", (value,))
                connection.commit()
                with self.assertRaises(RuntimeError):
                    check()
                connection.execute(f"UPDATE bot_runs SET {field}=?", (dict(execution_mode="live", status="completed", actual_model_id="llm.primary")[field],))
                connection.commit()


if __name__ == "__main__":
    unittest.main()
