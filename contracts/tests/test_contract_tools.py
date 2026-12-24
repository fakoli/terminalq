#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "pyyaml>=6.0",
#   "jsonschema>=4.20",
#   "openapi-spec-validator>=0.7",
#   "referencing>=0.35",
#   "rfc3339-validator>=0.1.2",
# ]
# ///
"""Acceptance and rejection tests for the contract gate tools."""

from __future__ import annotations

import contextlib
import io
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

CONTRACTS_DIR = Path(__file__).resolve().parents[1]
REPOSITORY_ROOT = CONTRACTS_DIR.parent
sys.path.insert(0, str(CONTRACTS_DIR))

import check_traceability  # noqa: E402
import validate  # noqa: E402


class ContractValidatorTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.root = Path(self.temp_dir.name)
        contracts = self.root / "contracts"
        contracts.mkdir()
        for name in ("openapi.yaml", "events.yaml", "v1-baseline.json"):
            shutil.copyfile(CONTRACTS_DIR / name, contracts / name)

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def run_validator(self) -> tuple[int, str, str]:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            result = validate.main(["--root", str(self.root)])
        return result, stdout.getvalue(), stderr.getvalue()

    def write_health_example(self, payload: dict[str, object] | None = None) -> None:
        examples = self.root / "contracts" / "examples"
        examples.mkdir(exist_ok=True)
        valid = {
            "status": "ok",
            "mode": "synthetic",
            "app_version": "0.1.0",
            "schema_version": 1,
            "startup_stage": "ready",
            "synthetic": True,
            "live_configured": False,
            "remediation": [],
            "generated_at": "2026-12-24T12:00:00Z",
        }
        (examples / "health.json").write_text(
            json.dumps(valid if payload is None else payload) + "\n", encoding="utf-8"
        )

    def test_accepts_valid_contract_and_mapped_example(self) -> None:
        self.write_health_example()

        result, stdout, stderr = self.run_validator()

        self.assertEqual(0, result, stderr)
        self.assertIn("contracts valid", stdout)
        self.assertIn("examples=1", stdout)

    def test_rejects_invalid_openapi_and_names_discrepancy(self) -> None:
        openapi = self.root / "contracts" / "openapi.yaml"
        openapi.write_text(
            openapi.read_text(encoding="utf-8").replace("openapi: 3.1.0", "openapi: 3.0.3", 1),
            encoding="utf-8",
        )

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("openapi version must be 3.1.x", stderr)

    def test_rejects_unmapped_example_by_filename(self) -> None:
        examples = self.root / "contracts" / "examples"
        examples.mkdir()
        (examples / "unmapped.json").write_text("{}\n", encoding="utf-8")

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("examples/unmapped.json", stderr)
        self.assertIn("no schema mapping", stderr)

    def test_rejects_nonconforming_example_by_filename(self) -> None:
        self.write_health_example({"status": "ok"})

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("examples/health.json does not conform to Health", stderr)

    def test_rejects_example_file_the_validator_would_otherwise_ignore(self) -> None:
        examples = self.root / "contracts" / "examples"
        examples.mkdir()
        (examples / "unvalidated.yaml").write_text("status: ok\n", encoding="utf-8")

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("examples/unvalidated.yaml", stderr)
        self.assertIn("is not a recognized contract example", stderr)

    def test_rejects_symlinked_example_file_explicitly(self) -> None:
        examples = self.root / "contracts" / "examples"
        examples.mkdir()
        target = self.root / "health-target.json"
        target.write_text("{}\n", encoding="utf-8")
        (examples / "health.json").symlink_to(target)

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("examples/health.json", stderr)
        self.assertIn("symbolic link", stderr)

    def test_rejects_dangling_example_symlink_explicitly(self) -> None:
        examples = self.root / "contracts" / "examples"
        examples.mkdir()
        (examples / "dangling.json").symlink_to(self.root / "missing-target.json")

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("examples/dangling.json", stderr)
        self.assertIn("symbolic link", stderr)

    def test_rejects_example_directory_symlink_without_following_it(self) -> None:
        examples = self.root / "contracts" / "examples"
        examples.mkdir()
        target = self.root / "external-examples"
        target.mkdir()
        (target / "ignored.json").write_text("{}\n", encoding="utf-8")
        (examples / "nested").symlink_to(target, target_is_directory=True)

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("examples/nested", stderr)
        self.assertIn("symbolic link", stderr)
        self.assertNotIn("examples/nested/ignored.json", stderr)


class TraceabilityGateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.root = Path(self.temp_dir.name)
        contracts = self.root / "contracts"
        contracts.mkdir()
        shutil.copyfile(CONTRACTS_DIR / "openapi.yaml", contracts / "openapi.yaml")
        shutil.copyfile(CONTRACTS_DIR / "events.yaml", contracts / "events.yaml")
        prds = self.root / "prds"
        prds.mkdir()
        (prds / "demo.md").write_text(
            """# Demo PRD

## Requirements

- R001: The health contract is traceable.

## Features

### F001: Health contract

**Requirements:** R001

## Tasks

### T001: Demonstrate health

**Feature:** F001

**Acceptance criteria:**

- When health is requested, then a typed response is returned.
- When health is unavailable, then a typed problem is returned.
""",
            encoding="utf-8",
        )
        (prds / "draft.md").write_text(
            """# Draft PRD

## Requirements

- R001: A future capability that is not yet shipping.
""",
            encoding="utf-8",
        )
        scenarios = self.root / "scenarios"
        scenarios.mkdir()
        (scenarios / "health.json").write_text('{"scenario_id":"health-ok"}\n', encoding="utf-8")
        tests = self.root / "tests"
        tests.mkdir()
        (tests / "test_health.py").write_text(
            "def test_health_contract():\n    assert True\n", encoding="utf-8"
        )

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def run_checker(self) -> tuple[int, str, str]:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            result = check_traceability.main(["--root", str(self.root)])
        return result, stdout.getvalue(), stderr.getvalue()

    def write_matrix(self, rows: list[str]) -> None:
        header = """# Contract traceability

| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |
|---|---|---|---|---|---|
"""
        (self.root / "contracts" / "contract-matrix.md").write_text(
            header + "".join(f"{row}\n" for row in rows), encoding="utf-8"
        )

    def test_accepts_resolved_requirement_mapping(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, stdout, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)
        self.assertIn("traceability valid", stdout)
        self.assertIn("requirements=1", stdout)

    def test_rejects_missing_acceptance_criterion_mapping(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("shipping acceptance criterion demo:T001:2", stderr)
        self.assertIn("missing from contract-matrix.md", stderr)

    def test_rejects_non_owning_task_criterion(self) -> None:
        (self.root / "prds" / "demo.md").write_text(
            """# Demo PRD

## Requirements

- R001: The health contract is traceable.

## Features

### F001: Health contract

**Requirements:** R001

### F002: Unrelated contract

## Tasks

### T001: Demonstrate health

**Feature:** F001

**Acceptance criteria:**

- When health is requested, then a typed response is returned.

### T002: Demonstrate something else

**Feature:** F002

**Acceptance criteria:**

- When another contract is requested, then another response is returned.
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T002:1 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("demo:R001 is owned by F001", stderr)
        self.assertIn("demo:T002 belongs to F002", stderr)

    def test_rejects_missing_requirement_mapping_by_qualified_id(self) -> None:
        self.write_matrix([])

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("demo:R001", stderr)
        self.assertIn("missing from contract-matrix.md", stderr)

    def test_rejects_and_names_every_unresolved_reference(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:9 | operation:notAnOperation | "
                "scenarios/missing.json#case | tests/missing.py::test_missing |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("demo:T001:9", stderr)
        self.assertIn("operation:notAnOperation", stderr)
        self.assertIn("scenarios/missing.json#case", stderr)
        self.assertIn("tests/missing.py::test_missing", stderr)

    def test_rejects_markdown_token_as_executable_test(self) -> None:
        (self.root / "README.md").write_text("test_health_contract\n", encoding="utf-8")
        self.write_matrix(
            [
                "| R001 | demo | T001:1 | operation:healthGet | "
                "scenarios/health.json | README.md::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test README.md::test_health_contract", stderr)

    def test_rejects_comment_only_test_selector(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            "# def test_health_contract():\n#     assert True\n", encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1 | operation:healthGet | "
                "scenarios/health.json | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_unresolved_python_class_selector(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1 | operation:healthGet | "
                "scenarios/health.json | "
                "tests/test_health.py::MissingClass::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test "
            "tests/test_health.py::MissingClass::test_health_contract",
            stderr,
        )

    def test_accepts_event_and_documented_invariant_references(self) -> None:
        docs = self.root / "docs"
        docs.mkdir()
        (docs / "invariants.md").write_text("# Invariants\n\n## Local health binding\n", encoding="utf-8")
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | event:submission.filing; "
                "invariant:docs/invariants.md#local-health-binding | scenarios/health.json | "
                "tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
