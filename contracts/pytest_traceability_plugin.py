"""Pytest collection probe used by the traceability gate.

The probe runs in an isolated pytest subprocess so repository conftest hooks,
collection ignores, skip/xfail evaluation, and unittest load_tests semantics
are applied before an exact selector is accepted as executable evidence.
"""

from __future__ import annotations

import json
import os
import sys
import unittest
from pathlib import Path
from typing import Any, Iterable

import pytest
from _pytest.skipping import evaluate_skip_marks, evaluate_xfail_marks

_REPORT_ENV = "TERMINALQ_PYTEST_COLLECTION_REPORT"


def _flatten_suite(suite: Iterable[Any]) -> set[str]:
    identifiers: set[str] = set()
    for test in suite:
        if isinstance(test, unittest.TestSuite):
            identifiers.update(_flatten_suite(test))
            continue
        identifier = getattr(test, "id", None)
        if callable(identifier):
            try:
                identifiers.add(identifier())
            except Exception:
                continue
    return identifiers


def _unittest_load_tests_includes(item: pytest.Item) -> bool:
    testcase = getattr(item, "_testcase", None)
    if not isinstance(testcase, unittest.TestCase):
        return True
    module = sys.modules.get(testcase.__class__.__module__)
    if module is None or not callable(getattr(module, "load_tests", None)):
        return True
    try:
        identifiers = _flatten_suite(unittest.defaultTestLoader.loadTestsFromModule(module))
    except Exception:
        return False
    return testcase.id() in identifiers


@pytest.hookimpl(trylast=True)
def pytest_collection_modifyitems(session: pytest.Session, items: list[pytest.Item]) -> None:
    records: list[dict[str, Any]] = []
    for item in items:
        try:
            skipped = evaluate_skip_marks(item) is not None
            xfailed = evaluate_xfail_marks(item) is not None
        except BaseException:
            skipped = True
            xfailed = True
        testcase = getattr(item, "_testcase", None)
        test_object = getattr(item, "obj", None)
        unittest_objects = [test_object]
        if isinstance(testcase, unittest.TestCase):
            unittest_objects.extend([testcase, testcase.__class__])
        skipped = skipped or any(
            bool(getattr(value, "__unittest_skip__", False))
            for value in unittest_objects
            if value is not None
        )
        xfailed = xfailed or any(
            bool(getattr(value, "__unittest_expecting_failure__", False))
            for value in unittest_objects
            if value is not None
        )
        records.append(
            {
                "nodeid": item.nodeid,
                "skipped": skipped,
                "xfailed": xfailed,
                "unittest_loadable": _unittest_load_tests_includes(item),
            }
        )
    session.config._terminalq_collection_records = records  # type: ignore[attr-defined]


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    report_text = os.environ.get(_REPORT_ENV)
    if not report_text:
        return
    report = Path(report_text)
    records = getattr(session.config, "_terminalq_collection_records", [])
    try:
        report.write_text(
            json.dumps({"exitstatus": exitstatus, "items": records}) + "\n",
            encoding="utf-8",
        )
    except OSError:
        pass
