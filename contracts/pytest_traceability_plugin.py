"""Runtime pytest probe used by the traceability gate.

The gate executes the exact mapped node IDs with this plugin.  Evidence is
recorded only after every collection hook has finished and after setup, call,
and teardown reports are available.  Two tracked fixtures bind tests to the
exact primary scenario and controlled rejection result supplied by the gate.
"""

from __future__ import annotations

import inspect
import json
import os
import sys
import unittest
from collections.abc import Iterator, Mapping
from pathlib import Path
from typing import Any

import pytest
import yaml
from _pytest.skipping import evaluate_skip_marks, evaluate_xfail_marks

_REPORT_ENV = "TERMINALQ_PYTEST_COLLECTION_REPORT"
_CONTROLLED_RESULTS_ENV = "TERMINALQ_PYTEST_CONTROLLED_RESULTS"
_TARGETS_ENV = "TERMINALQ_PYTEST_TARGET_NODEIDS"


class _TrackingState:
    __slots__ = ("accessed", "verified", "verification_lines")

    def __init__(self) -> None:
        self.accessed: set[str] = set()
        self.verified: set[str] = set()
        self.verification_lines: dict[str, set[int]] = {}


_TRACKING_STATES: dict[int, _TrackingState] = {}


def _tracking_state(owner: "_TrackedMapping") -> _TrackingState:
    state = _TRACKING_STATES.get(id(owner))
    if state is None:
        raise RuntimeError("traceability fixture state is unavailable")
    return state


class _TrackedValue:
    """Proxy a field value and record behavioral checks, not mere reads."""

    def __init__(self, owner: "_TrackedMapping", key: str, value: Any) -> None:
        self._owner = owner
        self._key = key
        self._value = value

    @staticmethod
    def _unwrap(value: Any) -> Any:
        return value._value if isinstance(value, _TrackedValue) else value

    def _verify(self, other: Any | None = None) -> None:
        if (
            isinstance(other, _TrackedValue)
            and other._owner is self._owner
            and other._key == self._key
        ):
            return
        frame = inspect.currentframe()
        caller = frame.f_back.f_back if frame is not None and frame.f_back is not None else None
        line = caller.f_lineno if caller is not None else -1
        state = _tracking_state(self._owner)
        state.verified.add(self._key)
        state.verification_lines.setdefault(self._key, set()).add(line)
        if isinstance(other, _TrackedValue):
            other_state = _tracking_state(other._owner)
            other_state.verified.add(other._key)
            other_state.verification_lines.setdefault(other._key, set()).add(line)

    def __bool__(self) -> bool:
        self._verify()
        return bool(self._value)

    def __eq__(self, other: object) -> bool:
        self._verify(other)
        return self._value == self._unwrap(other)

    def __ne__(self, other: object) -> bool:
        self._verify(other)
        return self._value != self._unwrap(other)

    def __lt__(self, other: object) -> bool:
        self._verify(other)
        return self._value < self._unwrap(other)

    def __le__(self, other: object) -> bool:
        self._verify(other)
        return self._value <= self._unwrap(other)

    def __gt__(self, other: object) -> bool:
        self._verify(other)
        return self._value > self._unwrap(other)

    def __ge__(self, other: object) -> bool:
        self._verify(other)
        return self._value >= self._unwrap(other)

    def __contains__(self, item: object) -> bool:
        self._verify(item)
        return self._unwrap(item) in self._value

    def __getitem__(self, key: Any) -> "_TrackedValue":
        return _TrackedValue(self._owner, self._key, self._value[key])

    def __len__(self) -> int:
        self._verify()
        return len(self._value)

    def __iter__(self) -> Iterator[Any]:
        return iter(self._value)

    def __repr__(self) -> str:
        return repr(self._value)


class _TrackedMapping(Mapping[str, Any]):
    __slots__ = ("_value",)

    def __init__(self, value: dict[str, Any]) -> None:
        self._value = value
        _TRACKING_STATES[id(self)] = _TrackingState()

    def __getitem__(self, key: str) -> _TrackedValue:
        _tracking_state(self).accessed.add(key)
        return _TrackedValue(self, key, self._value[key])

    def __iter__(self) -> Iterator[str]:
        return iter(self._value)

    def __len__(self) -> int:
        return len(self._value)


def _flatten_suite(suite: Any) -> set[str]:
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


def _declared_ignored_by_conftest(config: pytest.Config, item: pytest.Item) -> bool:
    """Respect conftest ignore declarations even for an exact CLI node."""
    try:
        item_path = Path(str(item.path)).resolve()
    except (AttributeError, OSError, RuntimeError):
        return True
    plugins = getattr(config.pluginmanager, "_conftest_plugins", ())
    for plugin in plugins:
        source = getattr(plugin, "__file__", None)
        if not isinstance(source, str):
            continue
        try:
            base = Path(source).resolve().parent
            relative = item_path.relative_to(base).as_posix()
        except (OSError, RuntimeError, ValueError):
            continue
        ignored = getattr(plugin, "collect_ignore", ())
        if isinstance(ignored, (list, tuple)):
            for value in ignored:
                if not isinstance(value, (str, os.PathLike)):
                    continue
                try:
                    if (base / value).resolve() == item_path:
                        return True
                except (OSError, RuntimeError):
                    return True
        ignored_globs = getattr(plugin, "collect_ignore_glob", ())
        if isinstance(ignored_globs, (list, tuple)) and any(
            isinstance(value, str) and Path(relative).match(value)
            for value in ignored_globs
        ):
            return True
    return False


def _item_record(item: pytest.Item) -> dict[str, Any]:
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
    return {
        "nodeid": item.nodeid,
        "skipped": skipped,
        "xfailed": xfailed,
        "ignored_by_conftest": _declared_ignored_by_conftest(item.config, item),
        "unittest_loadable": _unittest_load_tests_includes(item),
    }


def _scenario_from_reference(reference: str) -> dict[str, Any]:
    path_text, separator, scenario_id = reference.partition("#")
    if not separator or not path_text or not scenario_id:
        raise pytest.UsageError("traceability scenario marker must use path#scenario-id")
    root = Path.cwd().resolve()
    path = (root / path_text.removeprefix("./")).resolve()
    try:
        path.relative_to(root)
    except ValueError as exc:
        raise pytest.UsageError("traceability scenario escapes repository root") from exc
    try:
        text = path.read_text(encoding="utf-8")
        if path.suffix == ".json":
            document = json.loads(text)
        elif path.suffix in {".yaml", ".yml"}:
            document = yaml.safe_load(text)
        else:
            raise pytest.UsageError("traceability scenario must be JSON or YAML")
    except pytest.UsageError:
        raise
    except (OSError, UnicodeError, ValueError, yaml.YAMLError) as exc:
        raise pytest.UsageError("traceability scenario cannot be loaded") from exc
    if isinstance(document, list):
        candidates = document
    elif isinstance(document, dict):
        listed = document.get("scenarios")
        candidates = listed if isinstance(listed, list) else [document]
    else:
        candidates = []
    if not isinstance(candidates, list):
        raise pytest.UsageError("traceability scenario document has no scenarios")

    def identity(value: dict[str, Any]) -> str | None:
        for key in ("scenario_id", "id", "name"):
            candidate = value.get(key)
            if isinstance(candidate, str):
                return candidate
        return None

    matches = [
        value
        for value in candidates
        if isinstance(value, dict) and identity(value) == scenario_id
    ]
    if len(matches) != 1:
        raise pytest.UsageError(f"traceability scenario {reference!r} is not unique")
    return matches[0]


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line(
        "markers", "traceability_scenario(reference): consume an exact primary scenario"
    )
    config.addinivalue_line(
        "markers", "traceability_rejection(reference): consume a gate-executed rejection result"
    )
    config._terminalq_collection_records = []  # type: ignore[attr-defined]
    config._terminalq_runtime_reports = {}  # type: ignore[attr-defined]
    config._terminalq_scenario_evidence = {}  # type: ignore[attr-defined]
    config._terminalq_controlled_evidence = {}  # type: ignore[attr-defined]


@pytest.hookimpl(trylast=True)
def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    """Run only mapped nodes when the traceability gate supplies targets."""
    raw_target_text = os.environ.get(_TARGETS_ENV)
    if raw_target_text is None:
        return
    try:
        raw_targets = json.loads(raw_target_text)
    except ValueError:
        items.clear()
        return
    if not isinstance(raw_targets, list) or any(not isinstance(value, str) for value in raw_targets):
        items.clear()
        return
    targets = set(raw_targets)
    items[:] = [
        item
        for item in items
        if item.nodeid in targets or any(item.nodeid.startswith(f"{target}[") for target in targets)
    ]


def pytest_collection_finish(session: pytest.Session) -> None:
    # This hook runs after every pytest_collection_modifyitems hookwrapper has
    # resumed, so ``session.items`` is the authoritative final collection.
    session.config._terminalq_collection_records = [  # type: ignore[attr-defined]
        _item_record(item) for item in session.items
    ]



@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item: pytest.Item, call: pytest.CallInfo[Any]):
    outcome = yield
    report = outcome.get_result()
    reports = item.config._terminalq_runtime_reports.setdefault(item.nodeid, {})  # type: ignore[attr-defined]
    reports[report.when] = {
        "outcome": report.outcome,
        "passed": bool(report.passed),
        "skipped": bool(report.skipped),
        "failed": bool(report.failed),
        "wasxfail": bool(getattr(report, "wasxfail", False)),
    }


@pytest.fixture
def traceability_scenario(request: pytest.FixtureRequest) -> Iterator[_TrackedMapping]:
    marker = request.node.get_closest_marker("traceability_scenario")
    if marker is None or len(marker.args) != 1 or not isinstance(marker.args[0], str):
        raise pytest.UsageError("traceability_scenario fixture requires one marker reference")
    reference = marker.args[0]
    tracked = _TrackedMapping(_scenario_from_reference(reference))
    yield tracked
    state = _TRACKING_STATES.pop(id(tracked), _TrackingState())
    request.config._terminalq_scenario_evidence[request.node.nodeid] = {  # type: ignore[attr-defined]
        "reference": reference,
        "consumed_fields": sorted(state.accessed),
        "verified_fields": sorted(state.verified),
        "verified_lines": {
            key: sorted(lines) for key, lines in state.verification_lines.items()
        },
    }


@pytest.fixture
def traceability_rejection(request: pytest.FixtureRequest) -> Iterator[_TrackedMapping]:
    marker = request.node.get_closest_marker("traceability_rejection")
    if marker is None or len(marker.args) != 1 or not isinstance(marker.args[0], str):
        raise pytest.UsageError("traceability_rejection fixture requires one marker reference")
    reference = marker.args[0]
    try:
        results = json.loads(os.environ.get(_CONTROLLED_RESULTS_ENV, "{}"))
    except ValueError as exc:
        raise pytest.UsageError("controlled rejection result map is invalid") from exc
    value = results.get(reference) if isinstance(results, dict) else None
    if not isinstance(value, dict):
        raise pytest.UsageError(f"no gate-executed result for {reference!r}")
    tracked = _TrackedMapping(value)
    yield tracked
    state = _TRACKING_STATES.pop(id(tracked), _TrackingState())
    request.config._terminalq_controlled_evidence[request.node.nodeid] = {  # type: ignore[attr-defined]
        "reference": reference,
        "consumed_fields": sorted(state.accessed),
        "verified_fields": sorted(state.verified),
        "verified_lines": {
            key: sorted(lines) for key, lines in state.verification_lines.items()
        },
    }


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    report_text = os.environ.get(_REPORT_ENV)
    if not report_text:
        return
    report = Path(report_text)
    payload = {
        "exitstatus": exitstatus,
        "items": getattr(session.config, "_terminalq_collection_records", []),
        "reports": getattr(session.config, "_terminalq_runtime_reports", {}),
        "scenario_evidence": getattr(session.config, "_terminalq_scenario_evidence", {}),
        "controlled_evidence": getattr(session.config, "_terminalq_controlled_evidence", {}),
    }
    try:
        report.write_text(json.dumps(payload) + "\n", encoding="utf-8")
    except OSError:
        pass
