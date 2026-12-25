"""Runtime pytest probe used by the traceability gate.

The gate executes the exact mapped node IDs with this plugin. Evidence is
recorded only after every collection hook has finished and after setup, call,
and teardown reports are available. The fixtures load the exact primary
scenario and controlled rejection result supplied by the gate; assertion
execution is observed independently by the parent runner.
"""

from __future__ import annotations

import json
import os
import sys
import unittest
from pathlib import Path
from typing import Any, Callable

import pytest
import yaml
from _pytest.outcomes import OutcomeException
from _pytest.skipping import evaluate_skip_marks, evaluate_xfail_marks

_CONTROLLED_RESULTS_ENV = "TERMINALQ_PYTEST_CONTROLLED_RESULTS"
_TARGETS_ENV = "TERMINALQ_PYTEST_TARGET_NODEIDS"


def _build_unittest_load_tests_includes() -> Callable[[pytest.Item], bool]:
    testcase_type = unittest.TestCase
    test_suite_type = unittest.TestSuite
    load_from_module = unittest.defaultTestLoader.loadTestsFromModule
    modules = sys.modules

    def flatten_bound(suite: Any) -> set[str]:
        identifiers: set[str] = set()
        for test in suite:
            if isinstance(test, test_suite_type):
                identifiers.update(flatten_bound(test))
                continue
            identifier = getattr(test, "id", None)
            if callable(identifier):
                try:
                    identifiers.add(identifier())
                except Exception:
                    continue
        return identifiers

    def check(item: pytest.Item) -> bool:
        testcase = getattr(item, "_testcase", None)
        if not isinstance(testcase, testcase_type):
            return True
        module = modules.get(testcase.__class__.__module__)
        if module is None or not callable(getattr(module, "load_tests", None)):
            return True
        try:
            identifiers = flatten_bound(load_from_module(module))
        except Exception:
            return False
        return testcase.id() in identifiers

    return check


def _unittest_load_tests_includes(item: pytest.Item) -> bool:
    return _build_unittest_load_tests_includes()(item)


def _build_declared_ignored_by_conftest() -> Callable[[pytest.Config, pytest.Item], bool]:
    path_cls = Path
    path_like_cls = os.PathLike

    def check(config: pytest.Config, item: pytest.Item) -> bool:
        """Respect conftest ignore declarations even for an exact CLI node."""
        try:
            item_path = path_cls(str(item.path)).resolve()
        except (AttributeError, OSError, RuntimeError):
            return True
        plugins = getattr(config.pluginmanager, "_conftest_plugins", ())
        for plugin in plugins:
            source = getattr(plugin, "__file__", None)
            if not isinstance(source, str):
                continue
            try:
                base = path_cls(source).resolve().parent
                relative = item_path.relative_to(base).as_posix()
            except (OSError, RuntimeError, ValueError):
                continue
            ignored = getattr(plugin, "collect_ignore", ())
            if isinstance(ignored, (list, tuple)):
                for value in ignored:
                    if not isinstance(value, (str, path_like_cls)):
                        continue
                    try:
                        ignored_path = (base / value).resolve()
                        if ignored_path == item_path or ignored_path in item_path.parents:
                            return True
                    except (OSError, RuntimeError):
                        return True
            ignored_globs = getattr(plugin, "collect_ignore_glob", ())
            relative_path = path_cls(relative)
            relative_candidates = [relative_path, *relative_path.parents]
            if isinstance(ignored_globs, (list, tuple)) and any(
                isinstance(value, str)
                and any(candidate.match(value) for candidate in relative_candidates)
                for value in ignored_globs
            ):
                return True
        return False

    return check


def _declared_ignored_by_conftest(config: pytest.Config, item: pytest.Item) -> bool:
    return _build_declared_ignored_by_conftest()(config, item)


def _gate_fixture_provenance_valid(
    item: pytest.Item,
    gate_fixtures: dict[str, Any] | None = None,
) -> bool:
    """Require marker fixtures to resolve to the gate plugin's own providers.

    A closer conftest.py or test module fixture has higher precedence than the
    plugin fixture and could fabricate scenario data. Check the active fixture
    definition identity and ensure it carries no candidate-supplied parameters.
    """
    expected_fixtures = _GATE_FIXTURE_FUNCTIONS if gate_fixtures is None else gate_fixtures
    fixtureinfo = getattr(item, "_fixtureinfo", None)
    name2fixturedefs = getattr(fixtureinfo, "name2fixturedefs", None)
    manager = getattr(getattr(item, "config", None), "_fixturemanager", None)
    requested: set[str] = set()
    get_closest_marker = getattr(item, "get_closest_marker", None)
    if callable(get_closest_marker):
        for name in expected_fixtures:
            try:
                marker = get_closest_marker(name)
            except Exception:
                return False
            if marker is not None:
                requested.add(name)
    fixturenames = getattr(item, "fixturenames", ()) or ()
    if isinstance(fixturenames, (list, tuple, set, frozenset)):
        requested.update(name for name in expected_fixtures if name in fixturenames)
    for name in sorted(requested):
        definitions = None
        if isinstance(name2fixturedefs, dict):
            definitions = name2fixturedefs.get(name)
        if not definitions:
            lookup = getattr(manager, "getfixturedefs", None)
            if callable(lookup):
                try:
                    definitions = lookup(name, item)
                except Exception:
                    definitions = None
        if not definitions:
            return False
        active = definitions[-1]
        if getattr(active, "func", None) is not expected_fixtures[name]:
            return False
        if getattr(active, "params", None) is not None:
            return False
    return True


def build_item_recorder() -> Callable[[pytest.Item], dict[str, Any]]:
    """Snapshot plugin helpers and fixture bindings before candidate code runs."""
    gate_fixtures = dict(_GATE_FIXTURE_FUNCTIONS)
    skip_marks = evaluate_skip_marks
    xfail_marks = evaluate_xfail_marks
    declared_ignored = _build_declared_ignored_by_conftest()
    unittest_loadable = _build_unittest_load_tests_includes()
    provenance_valid = _gate_fixture_provenance_valid
    outcome_exception = OutcomeException
    testcase_type = unittest.TestCase

    def record(item: pytest.Item) -> dict[str, Any]:
        try:
            skipped = skip_marks(item) is not None
            xfailed = xfail_marks(item) is not None
        except (KeyboardInterrupt, SystemExit):
            raise
        except outcome_exception:
            skipped = True
            xfailed = True
        testcase = getattr(item, "_testcase", None)
        test_object = getattr(item, "obj", None)
        unittest_objects = [test_object]
        if isinstance(testcase, testcase_type):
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
            "ignored_by_conftest": declared_ignored(item.config, item),
            "unittest_loadable": unittest_loadable(item),
            "fixture_provenance_valid": provenance_valid(
                item, gate_fixtures=gate_fixtures
            ),
        }

    return record


def _item_record(item: pytest.Item) -> dict[str, Any]:
    return build_item_recorder()(item)


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line(
        "markers", "traceability_scenario(reference): consume an exact primary scenario"
    )
    config.addinivalue_line(
        "markers", "traceability_rejection(reference): consume a gate-executed rejection result"
    )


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


def _build_gate_fixture_functions() -> tuple[
    Callable[[pytest.FixtureRequest], dict[str, Any]],
    Callable[[pytest.FixtureRequest], dict[str, Any]],
]:
    path_cls = Path
    json_loads = json.loads
    yaml_safe_load = yaml.safe_load
    yaml_error = yaml.YAMLError
    usage_error = pytest.UsageError
    environ = os.environ
    controlled_env = _CONTROLLED_RESULTS_ENV

    def load_scenario(reference: str) -> dict[str, Any]:
        path_text, separator, scenario_id = reference.partition("#")
        if not separator or not path_text or not scenario_id:
            raise usage_error("traceability scenario marker must use path#scenario-id")
        root = path_cls.cwd().resolve()
        path = (root / path_text.removeprefix("./")).resolve()
        try:
            path.relative_to(root)
        except ValueError as exc:
            raise usage_error("traceability scenario escapes repository root") from exc
        try:
            text = path.read_text(encoding="utf-8")
            if path.suffix == ".json":
                document = json_loads(text)
            elif path.suffix in {".yaml", ".yml"}:
                document = yaml_safe_load(text)
            else:
                raise usage_error("traceability scenario must be JSON or YAML")
        except usage_error:
            raise
        except (OSError, UnicodeError, ValueError, yaml_error) as exc:
            raise usage_error("traceability scenario cannot be loaded") from exc
        if isinstance(document, list):
            candidates = document
        elif isinstance(document, dict):
            listed = document.get("scenarios")
            candidates = listed if isinstance(listed, list) else [document]
        else:
            candidates = []
        if not isinstance(candidates, list):
            raise usage_error("traceability scenario document has no scenarios")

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
            raise usage_error(f"traceability scenario {reference!r} is not unique")
        return matches[0]

    def _gate_traceability_scenario(request: pytest.FixtureRequest) -> dict[str, Any]:
        marker = request.node.get_closest_marker("traceability_scenario")
        if marker is None or len(marker.args) != 1 or not isinstance(marker.args[0], str):
            raise usage_error("traceability_scenario fixture requires one marker reference")
        return load_scenario(marker.args[0])

    def _gate_traceability_rejection(request: pytest.FixtureRequest) -> dict[str, Any]:
        marker = request.node.get_closest_marker("traceability_rejection")
        if marker is None or len(marker.args) != 1 or not isinstance(marker.args[0], str):
            raise usage_error("traceability_rejection fixture requires one marker reference")
        reference = marker.args[0]
        try:
            results = json_loads(environ.get(controlled_env, "{}"))
        except ValueError as exc:
            raise usage_error("controlled rejection result map is invalid") from exc
        value = results.get(reference) if isinstance(results, dict) else None
        if not isinstance(value, dict):
            raise usage_error(f"no gate-executed result for {reference!r}")
        return value

    return _gate_traceability_scenario, _gate_traceability_rejection


_gate_traceability_scenario, _gate_traceability_rejection = _build_gate_fixture_functions()

_GATE_FIXTURE_FUNCTIONS: dict[str, Any] = {
    "traceability_scenario": _gate_traceability_scenario,
    "traceability_rejection": _gate_traceability_rejection,
}

traceability_scenario = pytest.fixture(name="traceability_scenario")(_gate_traceability_scenario)
traceability_rejection = pytest.fixture(name="traceability_rejection")(_gate_traceability_rejection)
