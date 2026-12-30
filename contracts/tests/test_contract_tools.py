#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "pyyaml>=6.0",
#   "pytest>=9.0",
#   "jsonschema>=4.20",
#   "openapi-spec-validator>=0.7",
#   "referencing>=0.35",
#   "rfc3339-validator>=0.1.2",
# ]
# ///
"""Acceptance and rejection tests for the contract gate tools."""

from __future__ import annotations

import ast
import contextlib
import concurrent.futures
import inspect
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import pytest
import yaml

CONTRACTS_DIR = Path(__file__).resolve().parents[1]
REPOSITORY_ROOT = CONTRACTS_DIR.parent
sys.path.insert(0, str(CONTRACTS_DIR))

import check_traceability  # noqa: E402
import validate  # noqa: E402


def load_controlled_invalid_fixture(reference: str) -> dict[str, object]:
    path_text, scenario_id = reference.split("#", 1)
    document = json.loads((REPOSITORY_ROOT / path_text).read_text(encoding="utf-8"))
    return next(
        scenario
        for scenario in document
        if isinstance(scenario, dict) and scenario.get("scenario_id") == scenario_id
    )


def test_contract_tool_script_pytest_sentinel() -> None:
    """The shell gate must execute module-level pytest tests, not only unittest classes."""
    assert os.environ.get("TERMINALQ_CONTRACT_TOOLS_PYTEST") == "1"


@pytest.mark.traceability_scenario(
    "scenarios/contract-gates-t518.json#t518-contract-validation"
)
def test_t518_contract_primary_scenario(traceability_scenario) -> None:
    assert traceability_scenario["acceptance_criteria"] == ["T518:1", "T518:3"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"


@pytest.mark.traceability_scenario(
    "scenarios/contract-gates-t518.json#t518-contract-validation"
)
@pytest.mark.traceability_rejection(
    "contracts/tests/fixtures/contract-gates-invalid.json#invalid-openapi-version"
)
def test_t518_contract_rejection_evidence(
    traceability_scenario, traceability_rejection
) -> None:
    assert traceability_scenario["acceptance_criteria"] == ["T518:1", "T518:3"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
    assert traceability_rejection["actual_exit"] != 0
    assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]


@pytest.mark.traceability_scenario(
    "scenarios/contract-gates-t518.json#t518-unvalidated-example"
)
@pytest.mark.traceability_rejection(
    "contracts/tests/fixtures/contract-gates-invalid.json#unvalidated-example"
)
def test_t518_unvalidated_example_rejection_evidence(
    traceability_scenario, traceability_rejection
) -> None:
    assert traceability_scenario["acceptance_criteria"] == ["T518:1", "T518:3"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
    assert traceability_rejection["actual_exit"] != 0
    assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]


@pytest.mark.traceability_scenario(
    "scenarios/contract-gates-t518.json#t518-traceability"
)
def test_t518_traceability_primary_scenario(traceability_scenario) -> None:
    assert traceability_scenario["acceptance_criteria"] == ["T518:2"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"


@pytest.mark.traceability_scenario(
    "scenarios/contract-gates-t518.json#t518-traceability"
)
@pytest.mark.traceability_rejection(
    "contracts/tests/fixtures/contract-gates-invalid.json#missing-contract-reference"
)
def test_t518_traceability_rejection_evidence(
    traceability_scenario, traceability_rejection
) -> None:
    assert traceability_scenario["acceptance_criteria"] == ["T518:2"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
    assert traceability_rejection["actual_exit"] != 0
    assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]


@pytest.mark.traceability_scenario(
    "scenarios/contract-gates-t518.json#t518-traceability-missing-prd"
)
@pytest.mark.traceability_rejection(
    "contracts/tests/fixtures/contract-gates-invalid.json#missing-prd-mapping"
)
def test_t518_missing_prd_rejection_evidence(
    traceability_scenario, traceability_rejection
) -> None:
    assert traceability_scenario["acceptance_criteria"] == ["T518:2"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
    assert traceability_rejection["actual_exit"] != 0
    assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]


@pytest.mark.traceability_scenario(
    "scenarios/contract-gates-t518.json#t518-traceability-missing-requirement"
)
@pytest.mark.traceability_rejection(
    "contracts/tests/fixtures/contract-gates-invalid.json#missing-shipping-requirement"
)
def test_t518_missing_requirement_rejection_evidence(
    traceability_scenario, traceability_rejection
) -> None:
    assert traceability_scenario["acceptance_criteria"] == ["T518:2"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
    assert traceability_rejection["actual_exit"] != 0
    assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]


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

    def run_baseline_writer(self) -> tuple[int, str, str]:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            result = validate.main(["--root", str(self.root), "--write-baseline"])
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

    def test_account_inputs_stay_write_only_and_out_of_responses_and_examples(self) -> None:
        doc = yaml.safe_load((self.root / "contracts" / "openapi.yaml").read_text(encoding="utf-8"))
        schemas = doc["components"]["schemas"]
        schemas["LoginRequest"]["properties"]["password"]["writeOnly"] = False
        schemas["EmailConfirm"]["properties"]["verification_code"]["writeOnly"] = False
        schemas["PasskeyAssertion"]["properties"]["signature"]["maxLength"] += 1
        schemas["AccountSecurity"]["properties"]["verification_code"] = {"type": "string"}
        schemas["ChangePasswordRequest"]["properties"]["new_password"].pop("maxLength")
        schemas["AccountCreateRequest"]["example"] = {}
        schemas["AccountUpdateRequest"]["properties"]["password"]["minLength"] = 0
        schemas["Account"]["properties"]["password_phc"] = {"type": "string"}
        doc["paths"]["/api/v1/session/login"]["post"]["requestBody"]["description"] = "Changed"
        errors: list[str] = []
        validate.validate_openapi_structure(doc, errors)
        for message in ("LoginRequest.password must be a bounded write-only input",
                        "EmailConfirm.verification_code must be a bounded write-only input",
                        "PasskeyAssertion.signature must be a bounded write-only input",
                        "exposes credential-like fields ['verification_code']",
                        "ChangePasswordRequest.new_password must be a bounded write-only input",
                        "AccountUpdateRequest.password must be a bounded write-only input",
                        "AccountCreateRequest must not contain sample credentials",
                        "sessionLogin requires only LoginRequest", "exposes credential-like fields ['password_phc']"):
            self.assertTrue(any(message in error for error in errors), message)

    def test_rejects_invalid_openapi_and_names_discrepancy(self) -> None:
        controlled_fixture = (
            "contracts/tests/fixtures/contract-gates-invalid.json#invalid-openapi-version"
        )
        fixture = load_controlled_invalid_fixture(controlled_fixture)
        replacement = fixture["replace"]
        self.assertIsInstance(replacement, dict)
        openapi = self.root / str(fixture["target"])
        openapi.write_text(
            openapi.read_text(encoding="utf-8").replace(
                str(replacement["from"]), str(replacement["to"]), 1
            ),
            encoding="utf-8",
        )

        result, _, stderr = self.run_validator()

        self.assertEqual(fixture["expected_exit"], result)
        self.assertNotEqual(0, result)
        self.assertIn(str(fixture["expected_diagnostic"]), stderr)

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
        controlled_reference = (
            "contracts/tests/fixtures/contract-gates-invalid.json#unvalidated-example"
        )
        fixture = load_controlled_invalid_fixture(controlled_reference)
        target = self.root / str(fixture["target"])
        target.parent.mkdir(parents=True)
        target.write_text(str(fixture["content"]), encoding="utf-8")

        result, _, stderr = self.run_validator()

        self.assertEqual(fixture["expected_exit"], result)
        self.assertIn(str(fixture["expected_diagnostic"]), stderr)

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

    def test_rejects_mapped_example_directory_without_crashing(self) -> None:
        examples = self.root / "contracts" / "examples"
        examples.mkdir()
        (examples / "health.json").mkdir()

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("examples/health.json", stderr)
        self.assertIn("regular file", stderr)

    def test_accepts_relative_contract_root_in_direct_example_validation(self) -> None:
        self.write_health_example()
        openapi = yaml.safe_load(
            (self.root / "contracts" / "openapi.yaml").read_text(encoding="utf-8")
        )
        errors: list[str] = []
        summary: dict[str, object] = {}

        with contextlib.chdir(self.root):
            validate.validate_examples(Path("contracts"), openapi, errors, summary)

        self.assertEqual([], errors)
        self.assertEqual(1, summary.get("examples"))

    def test_rejects_missing_examples_directory(self) -> None:
        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("contracts/examples", stderr)
        self.assertIn("missing required contract artifact", stderr)

    def test_rejects_examples_path_that_is_not_a_directory(self) -> None:
        (self.root / "contracts" / "examples").write_text("not a directory\n", encoding="utf-8")

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("contracts/examples", stderr)
        self.assertIn("must be a directory", stderr)

    def test_rejects_empty_examples_directory(self) -> None:
        (self.root / "contracts" / "examples").mkdir()

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("contracts/examples", stderr)
        self.assertIn("at least one recognized contract example", stderr)

    def test_sanitizes_examples_directory_enumeration_errors(self) -> None:
        self.write_health_example()
        examples = self.root / "contracts" / "examples"
        original_iterdir = Path.iterdir

        def guarded_iterdir(path: Path):
            if path == examples:
                raise PermissionError(f"private path {self.root}")
            return original_iterdir(path)

        with mock.patch.object(Path, "iterdir", guarded_iterdir):
            result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("contracts/examples: cannot enumerate directory: PermissionError", stderr)
        self.assertNotIn(str(self.root), stderr)

    def test_sanitizes_mapped_example_read_errors(self) -> None:
        self.write_health_example()
        example = self.root / "contracts" / "examples" / "health.json"
        original_read_text = Path.read_text

        def guarded_read_text(path: Path, *args: object, **kwargs: object) -> str:
            if path == example:
                raise OSError(f"private path {self.root}")
            return original_read_text(path, *args, **kwargs)

        with mock.patch.object(Path, "read_text", guarded_read_text):
            result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("examples/health.json: cannot read mapped example: OSError", stderr)
        self.assertNotIn(str(self.root), stderr)

    def test_sanitizes_transcript_read_errors(self) -> None:
        self.write_health_example()
        transcript = self.root / "contracts" / "examples" / "events.stream.txt"
        transcript.write_text(": heartbeat\n\n", encoding="utf-8")
        original_read_text = Path.read_text

        for exception in (OSError(f"private path {self.root}"), UnicodeError(f"private path {self.root}")):
            with self.subTest(exception=exception.__class__.__name__):
                def guarded_read_text(path: Path, *args: object, **kwargs: object) -> str:
                    if path == transcript:
                        raise exception
                    return original_read_text(path, *args, **kwargs)

                with mock.patch.object(Path, "read_text", guarded_read_text):
                    result, _, stderr = self.run_validator()

                self.assertEqual(1, result)
                self.assertIn(
                    f"events.stream.txt: cannot read transcript: {exception.__class__.__name__}",
                    stderr,
                )
                self.assertNotIn(str(self.root), stderr)

    def test_rejects_symlinked_contracts_directory(self) -> None:
        contracts = self.root / "contracts"
        target = self.root / "contract-target"
        contracts.replace(target)
        contracts.symlink_to(target, target_is_directory=True)

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("contracts", stderr)
        self.assertIn("symbolic link", stderr)

    def test_rejects_symlinked_core_contract_inputs(self) -> None:
        for name in ("openapi.yaml", "events.yaml", "v1-baseline.json"):
            path = self.root / "contracts" / name
            target = self.root / f"{name}.target"
            path.replace(target)
            path.symlink_to(target)
        (self.root / "contracts" / "examples").mkdir()

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        for name in ("openapi.yaml", "events.yaml"):
            self.assertIn(name, stderr)
        self.assertIn("symbolic link", stderr)

    def test_rejects_symlinked_baseline_input(self) -> None:
        self.write_health_example()
        baseline = self.root / "contracts" / "v1-baseline.json"
        target = self.root / "baseline-input.json"
        baseline.replace(target)
        baseline.symlink_to(target)

        result, _, stderr = self.run_validator()

        self.assertEqual(1, result)
        self.assertIn("v1-baseline.json", stderr)
        self.assertIn("symbolic link", stderr)

    def test_write_baseline_rejects_symlinked_output(self) -> None:
        baseline = self.root / "contracts" / "v1-baseline.json"
        target = self.root / "baseline-target.json"
        baseline.replace(target)
        baseline.symlink_to(target)

        result, _, stderr = self.run_baseline_writer()

        self.assertEqual(1, result)
        self.assertIn("v1-baseline.json", stderr)
        self.assertIn("symbolic link", stderr)


class RepositoryTraceabilityTests(unittest.TestCase):
    T518_INVARIANT = (
        "invariant:prds/terminalq-05-qualification.md#"
        "t518-author-contract-validation-and-traceability-gate-scripts"
    )

    @staticmethod
    def _t518_scenario(scenario_id: str) -> dict[str, object]:
        scenario_path = "scenarios/contract-gates-t518.json"
        document = json.loads((REPOSITORY_ROOT / scenario_path).read_text(encoding="utf-8"))
        return next(
            scenario
            for scenario in document
            if isinstance(scenario, dict) and scenario.get("scenario_id") == scenario_id
        )

    def test_matrix_lists_each_http_operation_and_event_once(self) -> None:
        spec = yaml.safe_load((CONTRACTS_DIR / "openapi.yaml").read_text(encoding="utf-8"))
        events = yaml.safe_load((CONTRACTS_DIR / "events.yaml").read_text(encoding="utf-8"))
        rows = (CONTRACTS_DIR / "contract-matrix.md").read_text(encoding="utf-8").splitlines()
        operations = [
            f"`{operation['operationId']}` (`{method.upper()} {path}`)"
            for path, item in spec["paths"].items()
            for method, operation in item.items()
            if isinstance(operation, dict) and "operationId" in operation
        ]
        frames = [event["name"] for event in events["events"]]
        frames.extend(("heartbeat", "reset", events["room_list_notifications"]["event"]))
        self.assertCountEqual(
            operations, [row.split("|")[2].strip() for row in rows if row.startswith("| OpenAPI operation |")]
        )
        self.assertCountEqual(
            frames, [row.split("|")[2].strip(" `") for row in rows if row.startswith("| SSE ")]
        )

    def test_t518_contract_validation_scenario(self) -> None:
        scenario = self._t518_scenario("t518-contract-validation")
        self.assertEqual(["T518:1", "T518:3"], scenario["acceptance_criteria"])
        self.assertEqual([self.T518_INVARIANT], scenario["contract_references"])
        verification = scenario["verification"]
        self.assertIsInstance(verification, dict)
        self.assertEqual("acceptance-and-rejection", verification["mode"])
        controlled = load_controlled_invalid_fixture(
            str(verification["controlled_invalid_fixture"])
        )
        self.assertEqual(
            verification["rejection_test"], controlled["executable_test"]
        )
        self.assertEqual(verification["expected_exit"], controlled["expected_exit"])
        self.assertEqual(
            verification["expected_diagnostic"], controlled["expected_diagnostic"]
        )

        stderr = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
            result = validate.main(["--root", str(REPOSITORY_ROOT)])
        self.assertEqual(0, result, stderr.getvalue())

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            contracts = root / "contracts"
            examples = contracts / "examples"
            examples.mkdir(parents=True)
            for name in ("openapi.yaml", "events.yaml", "v1-baseline.json"):
                shutil.copyfile(CONTRACTS_DIR / name, contracts / name)
            shutil.copyfile(CONTRACTS_DIR / "examples" / "health.json", examples / "health.json")
            openapi = root / str(controlled["target"])
            replacement = controlled["replace"]
            self.assertIsInstance(replacement, dict)
            openapi.write_text(
                openapi.read_text(encoding="utf-8").replace(
                    str(replacement["from"]), str(replacement["to"]), 1
                ),
                encoding="utf-8",
            )
            stderr = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
                result = validate.main(["--root", str(root)])

        self.assertEqual(verification["expected_exit"], result)
        self.assertNotEqual(0, result)
        self.assertIn(str(verification["expected_diagnostic"]), stderr.getvalue())

    def test_t518_traceability_scenario(self) -> None:
        scenario = self._t518_scenario("t518-traceability")
        self.assertEqual(["T518:2"], scenario["acceptance_criteria"])
        self.assertEqual([self.T518_INVARIANT], scenario["contract_references"])
        verification = scenario["verification"]
        self.assertIsInstance(verification, dict)
        self.assertEqual("acceptance-and-rejection", verification["mode"])
        controlled_reference = str(verification["controlled_invalid_fixture"])
        controlled = load_controlled_invalid_fixture(controlled_reference)
        self.assertEqual(verification["rejection_test"], controlled["executable_test"])
        self.assertEqual(verification["expected_exit"], controlled["expected_exit"])
        self.assertEqual(
            verification["expected_diagnostic"], controlled["expected_diagnostic"]
        )

        errors, summary = check_traceability.check_traceability(REPOSITORY_ROOT)
        self.assertEqual([], errors)
        self.assertEqual(3, summary["criteria"])

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            contracts = root / "contracts"
            contracts.mkdir()
            shutil.copyfile(CONTRACTS_DIR / "openapi.yaml", contracts / "openapi.yaml")
            shutil.copyfile(CONTRACTS_DIR / "events.yaml", contracts / "events.yaml")
            (contracts / "traceability-scope.yaml").write_text(
                json.dumps(
                    {
                        "version": 1,
                        "candidate": "controlled-invalid",
                        "scope": [{"prd": "demo", "tasks": ["T001"]}],
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            prds = root / "prds"
            prds.mkdir()
            (prds / "demo.md").write_text(
                """# Demo

## Requirements

- R001: Traceability is complete.

## Features

### F001: Contract evidence

**Requirements:** R001

## Tasks

### T001: Prove rejection

**Feature:** F001
**Requirements:** R001

**Acceptance criteria:**

- Invalid references are rejected.
""",
                encoding="utf-8",
            )
            (contracts / "contract-matrix.md").write_text(
                """# Matrix

| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |
|---|---|---|---|---|---|
{matrix_row}
""".format(matrix_row=controlled["matrix_row"]),
                encoding="utf-8",
            )
            stderr = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
                result = check_traceability.main(["--root", str(root)])

        self.assertEqual(verification["expected_exit"], result)
        self.assertNotEqual(0, result)
        self.assertIn(str(verification["expected_diagnostic"]), stderr.getvalue())

    def test_t518_required_rejection_branches_are_pinned(self) -> None:
        expected = {
            "t518-unvalidated-example": (
                "contracts/tests/fixtures/contract-gates-invalid.json#unvalidated-example",
                "contracts/tests/test_contract_tools.py::test_t518_unvalidated_example_rejection_evidence",
                "contracts/tests/test_contract_tools.py::ContractValidatorTests::test_rejects_example_file_the_validator_would_otherwise_ignore",
            ),
            "t518-traceability-missing-prd": (
                "contracts/tests/fixtures/contract-gates-invalid.json#missing-prd-mapping",
                "contracts/tests/test_contract_tools.py::test_t518_missing_prd_rejection_evidence",
                "contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_rejects_unknown_prd_mapping_by_qualified_id",
            ),
            "t518-traceability-missing-requirement": (
                "contracts/tests/fixtures/contract-gates-invalid.json#missing-shipping-requirement",
                "contracts/tests/test_contract_tools.py::test_t518_missing_requirement_rejection_evidence",
                "contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_rejects_missing_requirement_mapping_by_qualified_id",
            ),
        }
        matrix = (CONTRACTS_DIR / "contract-matrix.md").read_text(encoding="utf-8")
        for scenario_id, (controlled_reference, rejection_test, branch_test) in expected.items():
            with self.subTest(scenario_id=scenario_id):
                scenario = self._t518_scenario(scenario_id)
                verification = scenario["verification"]
                self.assertIsInstance(verification, dict)
                self.assertEqual(controlled_reference, verification["controlled_invalid_fixture"])
                self.assertEqual(rejection_test, verification["rejection_test"])
                self.assertIn(rejection_test, scenario["executable_tests"])
                self.assertIn(branch_test, scenario["executable_tests"])
                self.assertIn(f"scenarios/contract-gates-t518.json#{scenario_id}", matrix)
                self.assertIn(rejection_test, matrix)
                self.assertIn(branch_test, matrix)

    def test_default_candidate_scope_has_resolvable_evidence(self) -> None:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            result = check_traceability.main(["--root", str(REPOSITORY_ROOT)])

        self.assertEqual(0, result, stderr.getvalue())
        self.assertIn("requirements=2 criteria=3 rows=5", stdout.getvalue())


class PytestTraceabilityPluginTests(unittest.TestCase):
    def test_item_record_propagates_keyboard_interrupt_from_mark_evaluation(self) -> None:
        import pytest_traceability_plugin

        item = mock.Mock()
        with (
            mock.patch.object(
                pytest_traceability_plugin,
                "evaluate_skip_marks",
                side_effect=KeyboardInterrupt,
            ),
            self.assertRaises(KeyboardInterrupt),
        ):
            pytest_traceability_plugin._item_record(item)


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

**Requirements:** R001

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
        (prds / "planned.md").write_text(
            """# Planned PRD

## Requirements

- R001: A planned capability that is not in this candidate.

## Features

### F001: Planned contract

**Requirements:** R001

## Tasks

### T001: Plan a future contract

**Feature:** F001

**Acceptance criteria:**

- When a future candidate ships, then the planned contract is included.
""",
            encoding="utf-8",
        )
        self.write_scope(["T001"])
        scenarios = self.root / "scenarios"
        scenarios.mkdir()
        (scenarios / "health.json").write_text('{"scenario_id":"health-ok"}\n', encoding="utf-8")
        (scenarios / "controlled-invalid.json").write_text(
            json.dumps(
                {
                    "scenario_id": "health-contract-invalid",
                    "expected_exit": 1,
                    "expected_diagnostic": (
                        "unresolved contract reference operation:notAnOperation"
                    ),
                    "executable_test": (
                        "tests/test_rejection_evidence.py::test_controlled_rejection"
                    ),
                    "protocol": {
                        "type": "traceability-matrix-row",
                        "matrix_row": (
                            "| R001 | demo | T001:1 | operation:notAnOperation | "
                            "scenarios/missing.json#case | tests/missing.py::test_missing |"
                        ),
                    },
                }
            )
            + "\n",
            encoding="utf-8",
        )
        tests = self.root / "tests"
        tests.mkdir()
        (tests / "test_health.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
def test_health_contract(traceability_scenario):
    assert traceability_scenario["acceptance_criteria"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
""",
            encoding="utf-8",
        )
        (tests / "test_rejection_evidence.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
@pytest.mark.traceability_rejection("scenarios/controlled-invalid.json#health-contract-invalid")
def test_controlled_rejection(traceability_scenario, traceability_rejection):
    assert traceability_scenario["acceptance_criteria"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
    assert traceability_rejection["actual_exit"] != 0
    assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]
""",
            encoding="utf-8",
        )

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def run_checker(self) -> tuple[int, str, str]:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            result = check_traceability.main(["--root", str(self.root)])
        return result, stdout.getvalue(), stderr.getvalue()

    def write_scope(self, tasks: list[str]) -> None:
        scope = {
            "version": 1,
            "candidate": "demo-v1",
            "scope": [
                {
                    "prd": "demo",
                    "tasks": tasks,
                }
            ],
        }
        (self.root / "contracts" / "traceability-scope.yaml").write_text(
            json.dumps(scope, indent=2) + "\n", encoding="utf-8"
        )

    def write_rust_test_target(self) -> None:
        (self.root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/demo"]\nresolver = "2"\n', encoding="utf-8"
        )
        (self.root / "Cargo.lock").write_text(
            'version = 3\n\n[[package]]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8"
        )
        crate = self.root / "crates" / "demo"
        (crate / "src").mkdir(parents=True)
        (crate / "tests").mkdir()
        (crate / "Cargo.toml").write_text(
            '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n', encoding="utf-8"
        )
        (crate / "src" / "lib.rs").write_text("pub fn ready() -> bool { true }\n", encoding="utf-8")
        (crate / "tests" / "health_tdd.rs").write_text(
            "#[test]\nfn health_contract() {\n    assert!(demo::ready());\n}\n", encoding="utf-8"
        )

    def write_rust_fixture_evidence_target(self) -> str:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let primary_reference = "scenarios/health.json#health-ok";
    let primary_path = repository.join(primary_reference.split('#').next().unwrap());
    let primary = std::fs::read_to_string(primary_path).unwrap();
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));

    let controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let controlled_path = repository.join(controlled_reference.split('#').next().unwrap());
    let controlled = std::fs::read_to_string(controlled_path).unwrap();
    assert!(controlled.contains("health-contract-invalid"));
    assert!(controlled.contains("expected_exit"));
    assert!(controlled.contains("expected_diagnostic"));
    let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        return reference

    def install_typescript_runner(
        self, app: Path, module: str, *, status: str = "passed"
    ) -> None:
        package_name = {"vitest": "vitest", "@jest/globals": "jest"}[module]
        installed = app / "node_modules" / package_name
        installed.mkdir(parents=True, exist_ok=True)
        (installed / "package.json").write_text(
            json.dumps(
                {
                    "name": package_name,
                    "version": "0.0.0",
                    "bin": {package_name: f"{package_name}.mjs"},
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (installed / f"{package_name}.mjs").write_text(
            f"""import fs from "node:fs";
import path from "node:path";
const args = process.argv.slice(2);
let outputFile = null;
let pattern = null;
let fileArg = null;
for (let index = 0; index < args.length; index += 1) {{
  const arg = args[index];
  if (arg.startsWith("--outputFile=")) {{
    outputFile = arg.slice("--outputFile=".length);
  }} else if (arg === "--outputFile" && index + 1 < args.length) {{
    outputFile = args[++index];
  }} else if (
    (arg === "-t" || arg === "--testNamePattern" || arg === "--test-name-pattern") &&
    index + 1 < args.length
  ) {{
    pattern = args[++index];
  }} else if (!arg.startsWith("-")) {{
    if (arg === "run" || arg === "--run") continue;
    if (!fileArg) fileArg = arg;
  }}
}}
if (!outputFile || !fileArg) {{
  process.stderr.write("controlled runner arguments invalid\\n");
  process.exit(2);
}}
const prefix = "(?:^| )";
let title = pattern || "";
if (title.startsWith(prefix)) title = title.slice(prefix.length);
if (title.endsWith("$")) title = title.slice(0, -1);
title = title.replace(/\\\\(.)/g, "$1");
const source = path.resolve(process.cwd(), fileArg);
const status = {json.dumps(status)};
const passed = status === "passed";
const report = {{
  success: passed,
  numTotalTests: 1,
  numPassedTests: passed ? 1 : 0,
  numFailedTests: passed ? 0 : 1,
  numPendingTests: 0,
  testResults: [
    {{
      name: source,
      status,
      message: passed ? "" : "controlled failure",
      assertionResults: [
        {{
          title,
          fullName: title,
          status,
          failureMessages: passed ? [] : ["controlled failure"],
        }},
      ],
    }},
  ],
}};
fs.writeFileSync(outputFile, JSON.stringify(report));
process.exitCode = passed ? 0 : 1;
""",
            encoding="utf-8",
        )

    def write_typescript_test_target(self) -> None:
        app = self.root / "apps" / "web"
        (app / "tests").mkdir(parents=True)
        (app / "package.json").write_text(
            json.dumps(
                {
                    "scripts": {"test": "vitest run"},
                    "devDependencies": {"vitest": "0.0.0"},
                }
            )
            + "\n",
            encoding="utf-8",
        )
        self.install_typescript_runner(app, "vitest")
        (app / "tests" / "health.test.ts").write_text(
            'import { test } from "vitest";\n\n'
            'test("health contract", () => {\n  // acceptance evidence\n});\n',
            encoding="utf-8",
        )

    def write_matrix(self, rows: list[str]) -> None:
        header = """# Contract traceability

| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |
|---|---|---|---|---|---|
"""
        rejection_test = "tests/test_rejection_evidence.py::test_controlled_rejection"
        normalized_rows: list[str] = []
        for row in rows:
            columns = [column.strip() for column in row.strip().strip("|").split("|")]
            if (
                len(columns) == 6
                and "scenarios/health.json#health-ok" in columns[4]
                and rejection_test
                not in [item.strip() for item in columns[5].split(";")]
            ):
                columns[5] = f"{columns[5]}; {rejection_test}"
                row = "| " + " | ".join(columns) + " |"
            normalized_rows.append(row)
        (self.root / "contracts" / "contract-matrix.md").write_text(
            header + "".join(f"{row}\n" for row in normalized_rows), encoding="utf-8"
        )
        acceptance: set[str] = set()
        contracts: set[str] = set()
        tests: set[str] = set()
        for row in normalized_rows:
            columns = [column.strip() for column in row.strip().strip("|").split("|")]
            if len(columns) != 6 or "scenarios/health.json#health-ok" not in columns[4]:
                continue
            acceptance.update(item.strip() for item in columns[2].split(";") if item.strip())
            contracts.update(item.strip() for item in columns[3].split(";") if item.strip())
            tests.update(item.strip() for item in columns[5].split(";") if item.strip())
        fixture = self.root / "scenarios" / "health.json"
        if acceptance and fixture.is_file() and not fixture.is_symlink():
            fixture.write_text(
                json.dumps(
                    {
                        "scenario_id": "health-ok",
                        "acceptance_criteria": sorted(acceptance),
                        "contract_references": sorted(contracts),
                        "executable_tests": sorted(tests),
                        "verification": {
                            "mode": "acceptance-and-rejection",
                            "controlled_invalid_fixture": (
                                "scenarios/controlled-invalid.json#health-contract-invalid"
                            ),
                            "rejection_test": (
                                "tests/test_rejection_evidence.py::test_controlled_rejection"
                            ),
                            "expected_exit": 1,
                            "expected_diagnostic": (
                                "unresolved contract reference operation:notAnOperation"
                            ),
                        },
                    }
                )
                + "\n",
                encoding="utf-8",
            )

    def use_runner_only_evidence(self, reference: str) -> None:
        matrix = self.root / "contracts" / "contract-matrix.md"
        matrix.write_text(
            matrix.read_text(encoding="utf-8").replace(
                f"{reference}; tests/test_rejection_evidence.py::test_controlled_rejection",
                reference,
            ),
            encoding="utf-8",
        )
        primary_path = self.root / "scenarios" / "health.json"
        primary = json.loads(primary_path.read_text(encoding="utf-8"))
        primary["executable_tests"] = [reference]
        primary["verification"]["rejection_test"] = reference
        primary_path.write_text(json.dumps(primary) + "\n", encoding="utf-8")
        controlled_path = self.root / "scenarios" / "controlled-invalid.json"
        controlled = json.loads(controlled_path.read_text(encoding="utf-8"))
        controlled["executable_test"] = reference
        controlled_path.write_text(json.dumps(controlled) + "\n", encoding="utf-8")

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

    def test_accepts_explicitly_scoped_task_without_planned_or_draft_work(self) -> None:
        self.write_scope(["T001"])
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, stdout, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)
        self.assertIn("requirements=1 criteria=2", stdout)
        self.assertNotIn("planned", stderr)
        self.assertNotIn("draft", stderr)

    def test_rejects_missing_candidate_scope_declaration(self) -> None:
        (self.root / "contracts" / "traceability-scope.yaml").unlink()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("traceability-scope.yaml", stderr)
        self.assertIn("missing required contract artifact", stderr)

    def test_rejects_empty_scope_mapping(self) -> None:
        (self.root / "contracts" / "traceability-scope.yaml").write_text("{}\n", encoding="utf-8")
        self.write_matrix([])

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("traceability-scope.yaml", stderr)
        self.assertIn("must declare version, candidate, and scope", stderr)

    def test_reports_unreadable_utf8_traceability_inputs(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        inputs = (
            self.root / "contracts" / "traceability-scope.yaml",
            self.root / "contracts" / "contract-matrix.md",
            self.root / "prds" / "demo.md",
        )
        for path in inputs:
            with self.subTest(path=path.relative_to(self.root)):
                original = path.read_bytes()
                path.write_bytes(b"\xff\xfe")
                try:
                    result, _, stderr = self.run_checker()
                finally:
                    path.write_bytes(original)
                self.assertEqual(1, result)
                self.assertIn("cannot read UTF-8 text", stderr)

    def test_rejects_duplicate_top_level_scope_key(self) -> None:
        (self.root / "contracts" / "traceability-scope.yaml").write_text(
            """version: 1
candidate: demo-v1
candidate: shadow-v1
scope:
  - prd: demo
    requirement: R001
    acceptance_criteria: [T001:1, T001:2]
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("duplicate mapping key 'candidate'", stderr)

    def test_rejects_duplicate_scope_entry_key(self) -> None:
        (self.root / "contracts" / "traceability-scope.yaml").write_text(
            """version: 1
candidate: demo-v1
scope:
  - prd: demo
    tasks: [T001]
    tasks: [T999]
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("duplicate mapping key 'tasks'", stderr)

    def test_rejects_criterion_level_scope_narrowing(self) -> None:
        (self.root / "contracts" / "traceability-scope.yaml").write_text(
            """version: 1
candidate: demo-v1
scope:
  - prd: demo
    requirement: R001
    acceptance_criteria: [T001:1]
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("expected exactly these keys: prd, tasks", stderr)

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

    def test_acceptance_criteria_stop_at_h2_bullet_section(self) -> None:
        prd = self.root / "prds" / "demo.md"
        prd.write_text(
            prd.read_text(encoding="utf-8")
            + "\n## Risks\n\n- This bullet is not an acceptance criterion.\n",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_acceptance_criteria_stop_at_h4_bullet_section(self) -> None:
        prd = self.root / "prds" / "demo.md"
        prd.write_text(
            prd.read_text(encoding="utf-8")
            + "\n#### Implementation notes\n\n- This bullet is not an acceptance criterion.\n",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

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

**Requirements:** R001

**Acceptance criteria:**

- When health is requested, then a typed response is returned.

### T002: Demonstrate something else

**Feature:** F002

**Requirements:** R001

**Acceptance criteria:**

- When another contract is requested, then another response is returned.
""",
            encoding="utf-8",
        )
        self.write_scope(["T002"])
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
        controlled_reference = (
            "contracts/tests/fixtures/contract-gates-invalid.json#missing-shipping-requirement"
        )
        fixture = load_controlled_invalid_fixture(controlled_reference)
        self.write_matrix([str(fixture["matrix_row"])])

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("demo:R001", stderr)
        self.assertIn("missing from contract-matrix.md", stderr)

    def test_rejects_unknown_prd_mapping_by_qualified_id(self) -> None:
        controlled_reference = (
            "contracts/tests/fixtures/contract-gates-invalid.json#missing-prd-mapping"
        )
        fixture = load_controlled_invalid_fixture(controlled_reference)
        self.write_matrix([str(fixture["matrix_row"])])

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved PRD 'missing-prd'", stderr)

    def test_rejects_and_names_every_unresolved_reference(self) -> None:
        controlled_fixture = (
            "contracts/tests/fixtures/contract-gates-invalid.json#missing-contract-reference"
        )
        fixture = load_controlled_invalid_fixture(controlled_fixture)
        self.write_matrix([str(fixture["matrix_row"])])

        result, _, stderr = self.run_checker()

        self.assertEqual(fixture["expected_exit"], result)
        self.assertNotEqual(0, result)
        self.assertIn(str(fixture["expected_diagnostic"]), stderr)
        self.assertIn("demo:T001:9", stderr)
        self.assertIn("scenarios/missing.json#case", stderr)
        self.assertIn("tests/missing.py::test_missing", stderr)

    def test_rejects_duplicate_keys_in_referenced_json_fixture_without_fragment(self) -> None:
        duplicate = self.root / "scenarios" / "duplicate.json"
        duplicate.write_text(
            '{"scenario_id":"health-ok","scenario_id":"shadow"}\n', encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/duplicate.json | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("duplicate JSON key 'scenario_id'", stderr)

    def test_rejects_duplicate_keys_in_referenced_yaml_fixture(self) -> None:
        duplicate = self.root / "scenarios" / "duplicate.yaml"
        duplicate.write_text(
            "scenario_id: health-ok\nscenario_id: shadow\n", encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/duplicate.yaml#shadow | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("duplicate mapping key 'scenario_id'", stderr)

    def test_runtime_loader_accepts_yaml_scenarios_with_id_or_name_identity(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        original_scenario = json.loads(
            (self.root / "scenarios" / "health.json").read_text(encoding="utf-8")
        )
        original_test = (self.root / "tests" / "test_health.py").read_text(encoding="utf-8")
        original_rejection = (self.root / "tests" / "test_rejection_evidence.py").read_text(
            encoding="utf-8"
        )
        original_matrix = (self.root / "contracts" / "contract-matrix.md").read_text(
            encoding="utf-8"
        )

        for identity_key in ("id", "name"):
            with self.subTest(identity_key=identity_key):
                scenario = dict(original_scenario)
                scenario.pop("scenario_id")
                scenario[identity_key] = "health-yaml"
                (self.root / "scenarios" / "health.yaml").write_text(
                    yaml.safe_dump({"scenarios": [scenario]}, sort_keys=False), encoding="utf-8"
                )
                yaml_reference = "scenarios/health.yaml#health-yaml"
                (self.root / "contracts" / "contract-matrix.md").write_text(
                    original_matrix.replace("scenarios/health.json#health-ok", yaml_reference),
                    encoding="utf-8",
                )
                (self.root / "tests" / "test_health.py").write_text(
                    original_test.replace("scenarios/health.json#health-ok", yaml_reference),
                    encoding="utf-8",
                )
                (self.root / "tests" / "test_rejection_evidence.py").write_text(
                    original_rejection.replace("scenarios/health.json#health-ok", yaml_reference),
                    encoding="utf-8",
                )

                result, _, stderr = self.run_checker()

                self.assertEqual(0, result, stderr)

    def test_rejects_nested_payload_id_as_scenario_identity(self) -> None:
        fixture = self.root / "scenarios" / "nested.json"
        fixture.write_text(
            json.dumps(
                {
                    "scenario_id": "health-ok",
                    "input": {"id": "nested-payload-id"},
                    "acceptance_criteria": ["T001:1", "T001:2"],
                    "contract_references": ["operation:healthGet"],
                    "executable_tests": ["tests/test_health.py::test_health_contract"],
                    "verification": {
                        "mode": "acceptance-and-rejection",
                        "controlled_invalid_fixture": "health-contract-invalid",
                        "expected_exit": 1,
                        "expected_diagnostic": "controlled invalid fixture rejected",
                    },
                }
            )
            + "\n",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/nested.json#nested-payload-id | "
                "tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved fixture scenario scenarios/nested.json#nested-payload-id", stderr)

    def test_rejects_symlinked_traceability_matrix(self) -> None:
        target = self.root / "contracts" / "matrix-target.md"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        matrix = self.root / "contracts" / "contract-matrix.md"
        matrix.replace(target)
        matrix.symlink_to(target)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("contract-matrix.md", stderr)
        self.assertIn("symbolic link", stderr)

    def test_rejects_symlinked_openapi_and_events_contracts(self) -> None:
        for name in ("openapi.yaml", "events.yaml"):
            path = self.root / "contracts" / name
            target = self.root / "contracts" / f"{name}.target"
            path.replace(target)
            path.symlink_to(target)
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("openapi.yaml", stderr)
        self.assertIn("events.yaml", stderr)
        self.assertIn("symbolic link", stderr)

    def test_rejects_symlinked_fixture_and_test_files(self) -> None:
        fixture = self.root / "scenarios" / "health.json"
        fixture_target = self.root / "scenarios" / "health-target.json"
        fixture.replace(fixture_target)
        fixture.symlink_to(fixture_target)
        test = self.root / "tests" / "test_health.py"
        test_target = self.root / "tests" / "test_health_target.py"
        test.replace(test_target)
        test.symlink_to(test_target)
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("scenarios/health.json", stderr)
        self.assertIn("tests/test_health.py::test_health_contract", stderr)
        self.assertIn("symbolic link", stderr)

    def test_rejects_symlinked_fixture_path_component(self) -> None:
        fixture_dir = self.root / "scenarios"
        target_dir = self.root / "scenario-targets"
        fixture_dir.replace(target_dir)
        fixture_dir.symlink_to(target_dir, target_is_directory=True)
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("scenarios/health.json", stderr)
        self.assertIn("symbolic link", stderr)

    def test_rejects_parent_traversal_that_hides_symlink_component(self) -> None:
        target_dir = self.root / "fixture-targets"
        target_dir.mkdir()
        fixture_link = self.root / "fixture-link"
        fixture_link.symlink_to(target_dir, target_is_directory=True)
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "fixture-link/../scenarios/health.json#health-ok | "
                "tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("fixture-link/../scenarios/health.json", stderr)
        self.assertIn("parent traversal", stderr)

    def test_rejects_markdown_token_as_executable_test(self) -> None:
        (self.root / "README.md").write_text("test_health_contract\n", encoding="utf-8")
        self.write_matrix(
            [
                "| R001 | demo | T001:1 | operation:healthGet | "
                "scenarios/health.json#health-ok | README.md::test_health_contract |"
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
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_unresolved_python_class_selector(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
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

    def test_rejects_pytest_skip_decorator(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

@pytest.mark.skip(reason="disabled")
def test_health_contract():
    assert True
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_unittest_skip_decorator_on_test_class(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import unittest

@unittest.skip("disabled")
class TestHealth(unittest.TestCase):
    def test_health_contract(self):
        self.assertTrue(True)
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "tests/test_health.py::TestHealth::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test tests/test_health.py::TestHealth::test_health_contract",
            stderr,
        )

    def test_rejects_module_level_pytest_skip_state(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

pytestmark = pytest.mark.skip(reason="disabled module")

def test_health_contract():
    assert True
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_aliased_pytest_skip_decorator(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """from pytest import mark as disabled

@disabled.skip(reason="disabled")
def test_health_contract():
    assert True
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_autouse_fixture_that_skips(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

@pytest.fixture(autouse=True)
def disabled_for_every_test():
    pytest.skip("disabled")

def test_health_contract():
    assert True
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_pytest_xfail_decorators(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

@pytest.mark.xfail

def test_health_contract():
    assert True

@pytest.mark.xfail(run=False)
def test_health_never_runs():
    assert True
""",
            encoding="utf-8",
        )
        references = (
            "tests/test_health.py::test_health_contract; "
            "tests/test_health.py::test_health_never_runs"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {references} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        for reference in references.split("; "):
            self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_runtime_pytest_xfail(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """from pytest import xfail as stop_expected

def test_health_contract():
    stop_expected("not implemented")
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_unittest_expected_failure(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import unittest

class TestHealth(unittest.TestCase):
    @unittest.expectedFailure
    def test_health_contract(self):
        self.assertTrue(True)
""",
            encoding="utf-8",
        )
        reference = "tests/test_health.py::TestHealth::test_health_contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_accepts_isolated_asyncio_test_method(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import unittest

class TestHealth(unittest.IsolatedAsyncioTestCase):
    async def test_health_contract(self):
        self.assertTrue(True)
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "tests/test_health.py::TestHealth::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_accepts_diamond_inherited_pytest_class(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """class SharedMixin:
    pass

class LeftMixin(SharedMixin):
    pass

class RightMixin(SharedMixin):
    pass

class TestHealth(LeftMixin, RightMixin):
    def test_health_contract(self):
        assert True
""",
            encoding="utf-8",
        )
        reference = "tests/test_health.py::TestHealth::test_health_contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_accepts_dot_prefixed_python_test_reference(self) -> None:
        reference = "./tests/test_health.py::test_health_contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_unittest_skip_inherited_from_base_class(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import unittest

@unittest.skip("disabled base")
class DisabledHealth(unittest.TestCase):
    pass

class TestHealth(DisabledHealth):
    def test_health_contract(self):
        self.assertTrue(True)
""",
            encoding="utf-8",
        )
        reference = "tests/test_health.py::TestHealth::test_health_contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_pytest_class_with_init_constructor(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """class TestHealth:
    def __init__(self):
        self.ready = True

    def test_health_contract(self):
        assert self.ready
""",
            encoding="utf-8",
        )
        reference = "tests/test_health.py::TestHealth::test_health_contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_unittest_skip_flag_on_test_class(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import unittest

class TestHealth(unittest.TestCase):
    __unittest_skip__ = True

    def test_health_contract(self):
        self.assertTrue(True)
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "tests/test_health.py::TestHealth::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test tests/test_health.py::TestHealth::test_health_contract",
            stderr,
        )

    def test_rejects_module_test_collection_disabled(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """__test__ = False

def test_health_contract():
    assert True
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_runtime_pytest_skip_alias(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """from pytest import skip as stop

def test_health_contract():
    stop("disabled")
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_runtime_unittest_skiptest_alias(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """from unittest import SkipTest

def test_health_contract():
    raise SkipTest("disabled")
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_runtime_unittest_self_skiptest(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import unittest

class TestHealth(unittest.TestCase):
    def test_health_contract(self):
        self.skipTest("disabled")
""",
            encoding="utf-8",
        )
        reference = "tests/test_health.py::TestHealth::test_health_contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_aliased_unittest_skip_decorator_via_runner_collection(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import unittest

disabled = unittest.skip("disabled")

@disabled
def test_health_contract():
    assert True
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_rejects_unittest_selector_removed_by_load_tests(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """import unittest

class TestHealth(unittest.TestCase):
    def test_health_contract(self):
        assert True

def load_tests(loader, tests, pattern):
    return unittest.TestSuite()
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "tests/test_health.py::TestHealth::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_python_evidence_ignores_unmapped_sibling_modules(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        (self.root / "tests" / "test_unrelated_broken.py").write_text(
            "def test_broken(:\n", encoding="utf-8"
        )
        sentinel = self.root / "unmapped-side-effect.txt"
        (self.root / "tests" / "test_unrelated_side_effect.py").write_text(
            """import os
from pathlib import Path

Path(os.environ["TERMINALQ_UNMAPPED_SENTINEL"]).write_text("executed", encoding="utf-8")

def test_unrelated():
    assert True
""",
            encoding="utf-8",
        )

        with mock.patch.dict(
            os.environ, {"TERMINALQ_UNMAPPED_SENTINEL": str(sentinel)}
        ):
            result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)
        self.assertFalse(sentinel.exists())

    def test_rejects_python_selector_ignored_by_conftest_collection(self) -> None:
        (self.root / "conftest.py").write_text(
            'collect_ignore = ["tests/test_health.py"]\n', encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_rejects_python_selector_deselected_by_conftest(self) -> None:
        (self.root / "conftest.py").write_text(
            "def pytest_collection_modifyitems(items):\n    items.clear()\n",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_rejects_python_selector_deselected_by_post_hookwrapper(self) -> None:
        (self.root / "conftest.py").write_text(
            """import pytest

@pytest.hookimpl(hookwrapper=True, trylast=True)
def pytest_collection_modifyitems(items):
    yield
    items.clear()
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_rejects_runtime_skip_from_conftest_autouse_fixture(self) -> None:
        (self.root / "conftest.py").write_text(
            """import pytest

@pytest.fixture(autouse=True)
def disabled_during_setup():
    pytest.skip("disabled by repository fixture")
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_python_evidence_rechecks_caller_environment_each_invocation(self) -> None:
        (self.root / "conftest.py").write_text(
            """import os

def pytest_collection_modifyitems(items):
    if os.environ.get("TERMINALQ_DISABLE_HEALTH") == "1":
        items.clear()
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        with mock.patch.dict(os.environ, {"TERMINALQ_DISABLE_HEALTH": "0"}):
            first, _, first_stderr = self.run_checker()
        with mock.patch.dict(os.environ, {"TERMINALQ_DISABLE_HEALTH": "1"}):
            second, _, second_stderr = self.run_checker()

        self.assertEqual(0, first, first_stderr)
        self.assertEqual(1, second)
        self.assertIn("unresolved executable test", second_stderr)

    def test_rejects_generic_executable_script_as_acceptance_evidence(self) -> None:
        scripts = self.root / "scripts"
        scripts.mkdir()
        wrapper = scripts / "validate-contracts"
        wrapper.write_text("#!/usr/bin/env bash\nexit 0\n", encoding="utf-8")
        wrapper.chmod(0o755)
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | ./scripts/validate-contracts |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test ./scripts/validate-contracts", stderr)

    def test_accepts_resolved_rust_selector_and_exact_cargo_target(self) -> None:
        self.write_rust_test_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "crates/demo/tests/health_tdd.rs::health_contract; "
                "cargo test --locked -p demo --test health_tdd |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_failing_rust_selector_and_exact_cargo_target(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            "#[test]\nfn health_contract() {\n    assert!(false);\n}\n",
            encoding="utf-8",
        )
        command = "cargo test --locked -p demo --test health_tdd"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference}; {command} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("Rust test did not pass under libtest runner", stderr)
        self.assertIn(f"unresolved executable test {reference}", stderr)
        self.assertIn(f"unresolved executable test {command}", stderr)

    def test_accepts_rust_runner_consuming_fixture_evidence(self) -> None:
        reference = self.write_rust_fixture_evidence_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rust_runner_ignores_symlinked_default_target_directory(self) -> None:
        reference = self.write_rust_fixture_evidence_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)
        with tempfile.TemporaryDirectory() as outside_directory:
            outside = Path(outside_directory)
            (self.root / "target").symlink_to(outside, target_is_directory=True)

            result, _, stderr = self.run_checker()

            self.assertEqual(0, result, stderr)
            self.assertEqual([], list(outside.iterdir()))

    def test_rust_runner_ignores_inherited_external_target_directory(self) -> None:
        reference = self.write_rust_fixture_evidence_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)
        with tempfile.TemporaryDirectory() as outside_directory:
            outside = Path(outside_directory)
            with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": str(outside)}):
                result, _, stderr = self.run_checker()

            self.assertEqual(0, result, stderr)
            self.assertEqual([], list(outside.iterdir()))

    def test_rejects_rust_fixture_literals_in_comments_and_panicking_test(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """/*
"scenarios/health.json#health-ok"
"scenarios/controlled-invalid.json#health-contract-invalid"
"acceptance_criteria" "contract_references" "executable_tests" "verification"
"actual_exit" "actual_diagnostic" "expected_exit" "expected_diagnostic"
*/
#[test]
fn health_contract() {
    panic!("this test never proves fixture evidence");
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_rust_unused_fixture_array_and_tautological_test(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let unused = [
        "scenarios/health.json#health-ok",
        "scenarios/controlled-invalid.json#health-contract-invalid",
        "acceptance_criteria",
        "contract_references",
        "executable_tests",
        "verification",
        "actual_exit",
        "actual_diagnostic",
        "expected_exit",
        "expected_diagnostic",
    ];
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let primary = std::fs::read_to_string(repository.join("scenarios/health.json")).unwrap();
    let controlled = std::fs::read_to_string(
        repository.join("scenarios/controlled-invalid.json")
    ).unwrap();
    let _ = (unused, primary, controlled);
    assert!(true);
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_rust_fixture_assertions_loaded_from_decoy_source(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "health-contract-invalid",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                        "expected_exit",
                        "expected_diagnostic",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let _primary_reference = "scenarios/health.json#health-ok";
    let _controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let decoy = std::fs::read_to_string(repository.join("scenarios/decoy.json")).unwrap();
    assert!(decoy.contains("health-ok"));
    assert!(decoy.contains("health-contract-invalid"));
    assert!(decoy.contains("acceptance_criteria"));
    assert!(decoy.contains("contract_references"));
    assert!(decoy.contains("executable_tests"));
    assert!(decoy.contains("verification"));
    assert!(decoy.contains("expected_exit"));
    assert!(decoy.contains("expected_diagnostic"));
    let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_accepts_rust_test_after_lifetime_tokens(self) -> None:
        self.write_rust_test_target()
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """const LABEL: &'static str = "health";

#[test]
fn health_contract() {
    assert_eq!(LABEL, "health");
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "crates/demo/tests/health_tdd.rs::health_contract; "
                "cargo test --locked -p demo --test health_tdd health_contract -- --exact |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_commented_rust_test_after_lifetime_token(self) -> None:
        self.write_rust_test_target()
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """const LABEL: &'static str = "health";

/*
#[test]
fn health_contract() {
    assert_eq!(LABEL, "health");
}
*/
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "crates/demo/tests/health_tdd.rs::health_contract; "
                "cargo test --locked -p demo --test health_tdd health_contract -- --exact |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test crates/demo/tests/health_tdd.rs::health_contract", stderr)

    def test_accepts_full_rust_selector_and_exact_cargo_filter(self) -> None:
        self.write_rust_test_target()
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """mod nested {
    #[test]
    fn health_contract() {
        assert!(demo::ready());
    }
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "crates/demo/tests/health_tdd.rs::nested::health_contract; "
                "cargo test --locked -p demo --test health_tdd "
                "nested::health_contract -- --exact |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_custom_harness_rust_target_with_fabricated_output(self) -> None:
        self.write_rust_test_target()
        crate = self.root / "crates" / "demo"
        (crate / "Cargo.toml").write_text(
            """[package]
name = "demo"
version = "0.1.0"
edition = "2021"

[[test]]
name = "health_tdd"
path = "tests/health_tdd.rs"
harness = false
""",
            encoding="utf-8",
        )
        (crate / "tests" / "health_tdd.rs").write_text(
            """fn health_contract() {}
fn main() {
    if std::env::args().any(|argument| argument == "--list") {
        println!("health_contract: test");
    } else {
        println!("test result: ok. 1 passed; 0 failed; 0 ignored");
    }
}
""",
            encoding="utf-8",
        )
        command = (
            "cargo test --locked -p demo --test health_tdd "
            "health_contract -- --exact"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                f"crates/demo/tests/health_tdd.rs::health_contract; {command} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test crates/demo/tests/health_tdd.rs::health_contract",
            stderr,
        )
        self.assertIn(f"unresolved executable test {command}", stderr)

    def test_rejects_ignored_rust_selector_and_exact_cargo_filter(self) -> None:
        self.write_rust_test_target()
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            "#[test]\n#[ignore]\nfn health_contract() { assert!(demo::ready()); }\n", encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "crates/demo/tests/health_tdd.rs::health_contract; "
                "cargo test --locked -p demo --test health_tdd health_contract -- --exact |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test crates/demo/tests/health_tdd.rs::health_contract", stderr)
        self.assertIn(
            "unresolved executable test cargo test --locked -p demo --test health_tdd "
            "health_contract -- --exact",
            stderr,
        )

    def test_cargo_listing_rechecks_source_changes_in_same_process(self) -> None:
        self.write_rust_test_target()
        source = self.root / "crates" / "demo" / "tests" / "health_tdd.rs"

        self.assertTrue(
            check_traceability._rust_test_selector_exists(
                self.root, source, "health_contract"
            )
        )
        source.write_text(
            "#[test]\n#[ignore]\nfn health_contract() { assert!(demo::ready()); }\n",
            encoding="utf-8",
        )

        self.assertFalse(
            check_traceability._rust_test_selector_exists(
                self.root, source, "health_contract"
            )
        )

    def test_cargo_listing_timeout_is_configurable_and_reported(self) -> None:
        with (
            mock.patch.dict(os.environ, {"TERMINALQ_CARGO_LIST_TIMEOUT_SECONDS": "75"}),
            mock.patch.object(
                subprocess,
                "run",
                side_effect=subprocess.TimeoutExpired(["cargo", "test"], 75),
            ),
        ):
            tests, error = check_traceability._cargo_listed_tests(
                str(self.root), "demo", "health_tdd", False
            )

        self.assertIsNone(tests)
        self.assertIn("timed out after 75 seconds", error)
        self.assertNotIn(str(self.root), error)

    def test_cargo_listing_ignores_inherited_shared_target_directory(self) -> None:
        completed = subprocess.CompletedProcess(
            ["cargo", "test"], 0, stdout="health_contract: test\n", stderr=""
        )
        with (
            mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/shared/stale-target"}),
            mock.patch.object(subprocess, "run", return_value=completed) as run,
        ):
            tests, error = check_traceability._cargo_listed_tests(
                str(self.root), "demo", "health_tdd", False
            )

        self.assertEqual(frozenset({"health_contract"}), tests)
        self.assertIsNone(error)
        observed_target = Path(run.call_args.kwargs["env"]["CARGO_TARGET_DIR"])
        self.assertEqual(self.root, observed_target.parent)
        self.assertTrue(observed_target.name.startswith(".terminalq-cargo-target-"))
        self.assertNotEqual(Path("/shared/stale-target"), observed_target)

    def test_rejects_zero_test_exact_cargo_filter(self) -> None:
        self.write_rust_test_target()
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """mod nested {
    #[test]
    fn health_contract() {
        assert!(demo::ready());
    }
}
""",
            encoding="utf-8",
        )
        command = (
            "cargo test --locked -p demo --test health_tdd "
            "nonexistent::health_contract -- --exact"
        )
        self.write_matrix(
            [
                f"| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {command} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {command}", stderr)

    def test_rejects_comment_only_rust_selector(self) -> None:
        self.write_rust_test_target()
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            "/*\n#[test]\nfn health_contract() { assert!(true); }\n*/\n", encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | crates/demo/tests/health_tdd.rs::health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test crates/demo/tests/health_tdd.rs::health_contract", stderr)

    def test_rejects_generic_cargo_workspace_command(self) -> None:
        self.write_rust_test_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | cargo test --workspace |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test cargo test --workspace", stderr)

    def test_accepts_resolved_typescript_selector_and_exact_npm_target(self) -> None:
        self.write_typescript_test_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract; "
                "npm --prefix apps/web test -- tests/health.test.ts |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_failing_vitest_test_without_vitest_dependency(self) -> None:
        self.write_typescript_test_target()
        app = self.root / "apps" / "web"
        reference = "apps/web/tests/health.test.ts::health contract"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "vitest run"}}) + "\n", encoding="utf-8"
        )
        shutil.rmtree(app / "node_modules")
        (app / "tests" / "health.test.ts").write_text(
            'import { expect, test } from "vitest";\n\n'
            'test("health contract", () => {\n  expect(false).toBe(true);\n});\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("TypeScript runner vitest is not declared", stderr)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_failing_vitest_test_under_installed_runner(self) -> None:
        self.write_typescript_test_target()
        app = self.root / "apps" / "web"
        reference = "apps/web/tests/health.test.ts::health contract"
        (app / "tests" / "health.test.ts").write_text(
            'import { expect, test } from "vitest";\n\n'
            'test("health contract", () => {\n  expect(false).toBe(true);\n});\n',
            encoding="utf-8",
        )
        self.install_typescript_runner(app, "vitest", status="failed")
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("TypeScript test did not pass under package runner", stderr)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_accepts_jest_test_under_installed_runner(self) -> None:
        app = self.root / "apps" / "web"
        (app / "tests").mkdir(parents=True)
        (app / "package.json").write_text(
            json.dumps(
                {
                    "scripts": {"test": "jest"},
                    "devDependencies": {"jest": "0.0.0"},
                }
            )
            + "\n",
            encoding="utf-8",
        )
        self.install_typescript_runner(app, "@jest/globals")
        (app / "tests" / "health.test.ts").write_text(
            'import { test } from "@jest/globals";\n\n'
            'test("health contract", () => {});\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_failing_jest_test_without_jest_dependency(self) -> None:
        app = self.root / "apps" / "web"
        (app / "tests").mkdir(parents=True)
        reference = "apps/web/tests/health.test.ts::health contract"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "jest"}}) + "\n", encoding="utf-8"
        )
        (app / "tests" / "health.test.ts").write_text(
            'import { expect, test } from "@jest/globals";\n\n'
            'test("health contract", () => {\n  expect(false).toBe(true);\n});\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("TypeScript runner jest is not declared", stderr)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_accepts_typescript_runner_consuming_fixture_evidence(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        (self.root / "apps" / "web" / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n", encoding="utf-8"
        )
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

test("health contract", () => {
  const primaryReference = "scenarios/health.json#health-ok";
  const primary = readFileSync(primaryReference.split("#")[0], "utf8");
  assert.ok(primary.includes("health-ok"));
  assert.ok(primary.includes("acceptance_criteria"));
  assert.ok(primary.includes("contract_references"));
  assert.ok(primary.includes("executable_tests"));
  assert.ok(primary.includes("verification"));

  const controlledReference = "scenarios/controlled-invalid.json#health-contract-invalid";
  const controlled = readFileSync(controlledReference.split("#")[0], "utf8");
  assert.ok(controlled.includes("health-contract-invalid"));
  assert.ok(controlled.includes("expected_exit"));
  assert.ok(controlled.includes("expected_diagnostic"));
  const actual = process.env.TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS ?? "";
  assert.ok(actual.includes("actual_exit"));
  assert.ok(actual.includes("actual_diagnostic"));
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_typescript_unused_fixture_array_and_tautological_test(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        (self.root / "apps" / "web" / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n", encoding="utf-8"
        )
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

test("health contract", () => {
  const unused = [
    "scenarios/health.json#health-ok",
    "scenarios/controlled-invalid.json#health-contract-invalid",
    "acceptance_criteria",
    "contract_references",
    "executable_tests",
    "verification",
    "actual_exit",
    "actual_diagnostic",
    "expected_exit",
    "expected_diagnostic",
  ];
  const primary = readFileSync("scenarios/health.json", "utf8");
  const controlled = readFileSync("scenarios/controlled-invalid.json", "utf8");
  void unused;
  void primary;
  void controlled;
  assert.ok(true);
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_typescript_fixture_assertions_loaded_from_decoy_source(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        (self.root / "apps" / "web" / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n", encoding="utf-8"
        )
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "health-contract-invalid",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                        "expected_exit",
                        "expected_diagnostic",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

test("health contract", () => {
  const primaryReference = "scenarios/health.json#health-ok";
  const controlledReference = "scenarios/controlled-invalid.json#health-contract-invalid";
  const decoy = readFileSync("scenarios/decoy.json", "utf8");
  void primaryReference;
  void controlledReference;
  assert.ok(decoy.includes("health-ok"));
  assert.ok(decoy.includes("health-contract-invalid"));
  assert.ok(decoy.includes("acceptance_criteria"));
  assert.ok(decoy.includes("contract_references"));
  assert.ok(decoy.includes("executable_tests"));
  assert.ok(decoy.includes("verification"));
  assert.ok(decoy.includes("expected_exit"));
  assert.ok(decoy.includes("expected_diagnostic"));
  const actual = process.env.TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS ?? "";
  assert.ok(actual.includes("actual_exit"));
  assert.ok(actual.includes("actual_diagnostic"));
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_accepts_typescript_without_deno_when_node_parser_is_available(self) -> None:
        self.write_typescript_test_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )
        node = shutil.which("node")
        self.assertIsNotNone(node)

        with mock.patch.object(
            check_traceability.shutil,
            "which",
            side_effect=lambda executable: node if executable == "node" else None,
        ):
            result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_broken_deno_shim_does_not_crash_node_typescript_validation(self) -> None:
        self.write_typescript_test_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )
        node = shutil.which("node")
        self.assertIsNotNone(node)

        with mock.patch.object(
            check_traceability.shutil,
            "which",
            side_effect=(
                lambda executable: node
                if executable == "node"
                else "/missing/broken-deno-shim"
                if executable == "deno"
                else None
            ),
        ):
            result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_typescript_parser_unavailable_is_a_structured_discrepancy(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        with mock.patch.object(check_traceability.shutil, "which", return_value=None):
            result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("TypeScript parser unavailable", stderr)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_accepts_typescript_test_after_division_expression(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

const ratio = 10 / 2;
void ratio;
test("health contract", () => {});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_accepts_tsx_test_after_self_closing_element(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        source.unlink()
        (source.parent / "health.test.tsx").write_text(
            """import { test } from "vitest";

const element = <div />;
void element;
test("health contract", () => {});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.tsx::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_skipped_and_todo_typescript_tests(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

test.skip("health contract", () => {});
test.todo("future contract");
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract; "
                "apps/web/tests/health.test.ts::future contract; "
                "npm --prefix apps/web test -- tests/health.test.ts |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::future contract", stderr
        )
        self.assertIn(
            "unresolved executable test npm --prefix apps/web test -- tests/health.test.ts", stderr
        )

    def test_rejects_typescript_test_nested_under_skipped_suite(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { describe, test } from "vitest";

describe.skip("disabled suite", () => {
  test("health contract", () => {});
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract; "
                "npm --prefix apps/web test -- tests/health.test.ts |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )

    def test_rejects_typescript_test_nested_under_chained_skipped_suite(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        expressions = (
            'describe.skip.each([[1]])("disabled suite", () => {',
            'describe.each([[1]]).skip("disabled suite", () => {',
            'describe.concurrent.skip("disabled suite", () => {',
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        for expression in expressions:
            with self.subTest(expression=expression):
                source.write_text(
                    'import { describe, test } from "vitest";\n\n'
                    f"{expression}\n"
                    '  test("health contract", () => {});\n'
                    "});\n",
                    encoding="utf-8",
                )
                self.write_matrix(
                    [
                        "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                        f"scenarios/health.json#health-ok | {reference} |"
                    ]
                )

                result, _, stderr = self.run_checker()

                self.assertEqual(1, result)
                self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_typescript_test_nested_under_skip_if_suite(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { describe, test } from "vitest";

describe.skipIf(true)("disabled suite", () => {
  test("health contract", () => {});
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )

    def test_rejects_shadowed_typescript_test_identifier(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

function declareDecoy(test: (name: string, body: () => void) => void) {
  test("health contract", () => {});
}
void declareDecoy;
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract; "
                "npm --prefix apps/web test -- tests/health.test.ts |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )

    def test_rejects_block_scoped_destructured_typescript_test_decoy(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

{
  const { test } = {
    test: (_name: string, _body: () => void) => undefined,
  };
  test("health contract", () => {});
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_multi_declarator_typescript_test_shadowing(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

{
  const harmless = 1, test = (name, callback) => callback();
  test("health contract", () => harmless);
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_top_level_throw_before_typescript_test_registration(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

throw new Error("collection aborts");
test("health contract", () => {});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)
        self.assertIn("TypeScript collection-time throw is unsupported", stderr)

    def test_rejects_unsupported_typescript_collection_control(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        reference = "apps/web/tests/health.test.ts::health contract"
        controls = (
            "await Promise.resolve();",
            "export const collectionMarker = true;",
        )
        for control in controls:
            with self.subTest(control=control):
                source.write_text(
                    'import { test } from "vitest";\n\n'
                    f"{control}\n"
                    'test("health contract", () => {});\n',
                    encoding="utf-8",
                )
                self.write_matrix(
                    [
                        "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                        f"scenarios/health.json#health-ok | {reference} |"
                    ]
                )

                result, _, stderr = self.run_checker()

                self.assertEqual(1, result)
                self.assertIn(f"unresolved executable test {reference}", stderr)
                self.assertIn("TypeScript collection-time", stderr)

    def test_rejects_short_circuit_ternary_and_process_exit_registration(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        reference = "apps/web/tests/health.test.ts::health contract"
        registrations = (
            'false && test("health contract", () => {});',
            'true || test("health contract", () => {});',
            'true ? test("health contract", () => {}) : undefined;',
            'process.exit(0);\ntest("health contract", () => {});',
            'registerUnknownSideEffect();\ntest("health contract", () => {});',
        )
        for registration in registrations:
            with self.subTest(registration=registration):
                source.write_text(
                    'import { test } from "vitest";\n\n'
                    f"{registration}\n",
                    encoding="utf-8",
                )
                self.write_matrix(
                    [
                        "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                        f"scenarios/health.json#health-ok | {reference} |"
                    ]
                )

                result, _, stderr = self.run_checker()

                self.assertEqual(1, result)
                self.assertIn(f"unresolved executable test {reference}", stderr)
                self.assertIn("TypeScript collection-time", stderr)

    def test_rejects_vitest_registration_inside_uninvoked_function(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

function registerContractTests() {
  test("health contract", () => {});
}
void registerContractTests;
""",
            encoding="utf-8",
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_uninvoked_concise_arrow_registration(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

const registerContractTests = () => test("health contract", () => {});
void registerContractTests;
""",
            encoding="utf-8",
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_accepts_vitest_registration_inside_active_suite_callback(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { describe, test } from "vitest";

describe("contract suite", () => {
  test("health contract", () => {});
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_uninvoked_registration_function_nested_in_suite(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { describe, test } from "vitest";

describe("contract suite", () => {
  function registerContractTests() {
    test("health contract", () => {});
  }
  void registerContractTests;
});
""",
            encoding="utf-8",
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_typescript_empty_assignment_expression(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

test("health contract", () => {});
const broken = ;
""",
            encoding="utf-8",
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_syntactically_incomplete_typescript(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

test("health contract", () => {});
const unfinished = {
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )

    def test_rejects_typescript_invalid_import_via_parser(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            'import { test }\nconst source = from "vitest";\n'
            'test("health contract", () => {});\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_accepts_typescript_test_with_runtime_if_in_test_body(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            'import { test } from "vitest";\n'
            'test("health contract", () => {\n'
            '  if (Date.now() < 0) { throw new Error("runtime branch"); }\n'
            '});\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_accepts_semicolonless_concise_arrow_before_braceless_registration(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            'import { test } from "vitest"\n'
            'const normalize = (value: number) => value / 2\n'
            'if (true)\n'
            '  normalize(2)\n'
            'test("health contract", () => {})\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_tests_in_unresolved_top_level_dead_control_flow(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        reference = "apps/web/tests/health.test.ts::health contract"
        declarations = (
            'while (false) { test("health contract", () => {}) }',
            'for (; false;) { test("health contract", () => {}) }',
            'switch ("actual") { case "other": test("health contract", () => {}) }',
        )
        for declaration in declarations:
            with self.subTest(declaration=declaration):
                source.write_text(
                    'import { test } from "vitest";\n' + declaration + "\n",
                    encoding="utf-8",
                )
                self.write_matrix(
                    [
                        "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                        f"scenarios/health.json#health-ok | {reference} |"
                    ]
                )

                result, _, stderr = self.run_checker()

                self.assertEqual(1, result)
                self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_typescript_sibling_masked_by_only(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            'import { test } from "vitest";\n'
            'test.only("focused contract", () => {});\n'
            'test("health contract", () => {});\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_rejects_arrow_parameter_test_decoy(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

const declareDecoy = (test: (name: string, body: () => void) => void) => {
  test("health contract", () => {});
};
void declareDecoy;
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )

    def test_rejects_concise_arrow_parameter_test_decoy(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

const declareDecoy = (test: (name: string, body: () => void) => void) =>
  test("health contract", () => {});
void declareDecoy;
""",
            encoding="utf-8",
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_shadowed_suite_runner_decoy(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { describe, test } from "vitest";

const declareDecoy = (describe: (name: string, body: () => void) => void) => {
  describe("fake suite", () => {
    test("health contract", () => {});
  });
};
void declareDecoy;
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )

    def test_rejects_typescript_test_nested_under_run_if_false_suite(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { describe, test } from "vitest";

describe.runIf(false)("disabled suite", () => {
  test("health contract", () => {});
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )

    def test_rejects_typescript_test_under_false_branch(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

if (false) {
  test("health contract", () => {});
}
""",
            encoding="utf-8",
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_accepts_typescript_test_under_true_branch(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

if (true) {
  test("health contract", () => {});
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_accepts_typescript_test_under_braceless_else_if_true_branch(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

if (false)
  test("dead contract", () => {})
else if (true)
  test("health contract", () => {})
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_typescript_test_under_braceless_false_branch(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";

if (false)
  test("health contract", () => {});
""",
            encoding="utf-8",
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_typescript_test_declaration_inside_string_literal(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """const lexicalDecoy = 'test("health contract", () => {})';
void lexicalDecoy;
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract; "
                "npm --prefix apps/web test -- tests/health.test.ts |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )
        self.assertIn(
            "unresolved executable test npm --prefix apps/web test -- tests/health.test.ts", stderr
        )

    def test_rejects_comment_only_typescript_selector(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            '// test("health contract", () => {});\n', encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test apps/web/tests/health.test.ts::health contract", stderr)

    def test_rejects_npm_target_when_test_script_is_not_a_test_runner(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "package.json").write_text(
            json.dumps({"scripts": {"test": "echo not-a-test-runner"}}) + "\n", encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | npm --prefix apps/web test -- tests/health.test.ts |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test npm --prefix apps/web test -- tests/health.test.ts", stderr
        )

    def test_rejects_generic_npm_test_command(self) -> None:
        self.write_typescript_test_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | npm --prefix apps/web test |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test npm --prefix apps/web test", stderr)

    def test_rejects_class_level_pytestmark(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """from pytest import mark as disabled

class TestHealth:
    pytestmark = disabled.skip(reason="disabled class")

    def test_health_contract(self):
        assert True
""",
            encoding="utf-8",
        )
        reference = "tests/test_health.py::TestHealth::test_health_contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_uncollectable_python_function_flag(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """def test_health_contract():
    assert True

test_health_contract.__test__ = False
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_rejects_module_unittest_skip_flag(self) -> None:
        (self.root / "tests" / "test_health.py").write_text(
            """__unittest_skip__ = True

def test_health_contract():
    assert True
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test tests/test_health.py::test_health_contract", stderr)

    def test_accepts_semicolonless_typescript_runner_import(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            'import { test } from "vitest"\n\ntest("health contract", () => {})\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract; "
                "npm --prefix apps/web test -- tests/health.test.ts |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_method_parameter_runner_decoy(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest"

class Decoy {
  register(test: (name: string, body: () => void) => void) {
    test("health contract", () => {})
  }
}
void Decoy
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test apps/web/tests/health.test.ts::health contract", stderr
        )

    def test_accepts_custom_cargo_test_path(self) -> None:
        self.write_rust_test_target()
        crate = self.root / "crates" / "demo"
        (crate / "Cargo.toml").write_text(
            (crate / "Cargo.toml").read_text(encoding="utf-8")
            + '\n[[test]]\nname = "contract_target"\npath = "acceptance/contract_case.rs"\n',
            encoding="utf-8",
        )
        source = crate / "acceptance" / "contract_case.rs"
        source.parent.mkdir()
        source.write_text(
            "#[test]\nfn health_contract() { assert!(demo::ready()); }\n", encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "crates/demo/acceptance/contract_case.rs::health_contract; "
                "cargo test --locked -p demo --test contract_target health_contract -- --exact |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_duplicate_and_non_finite_package_json(self) -> None:
        self.write_typescript_test_target()
        invalid_documents = (
            '{"scripts":{"test":"vitest run"},"scripts":{"test":"vitest run"}}\n',
            '{"scripts":{"test":"vitest run"},"weight":NaN}\n',
        )
        command = "npm --prefix apps/web test -- tests/health.test.ts"
        for document in invalid_documents:
            with self.subTest(document=document):
                (self.root / "apps" / "web" / "package.json").write_text(
                    document, encoding="utf-8"
                )
                self.write_matrix(
                    [
                        "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                        f"scenarios/health.json#health-ok | {command} |"
                    ]
                )

                result, _, stderr = self.run_checker()

                self.assertEqual(1, result)
                self.assertIn(f"unresolved executable test {command}", stderr)

    def test_rejects_unsupported_mocha_script(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "package.json").write_text(
            json.dumps({"scripts": {"test": "mocha"}}) + "\n", encoding="utf-8"
        )
        command = "npm --prefix apps/web test -- tests/health.test.ts"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {command} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {command}", stderr)

    def test_rejects_readme_as_fixture_evidence(self) -> None:
        readme = self.root / "README.md"
        readme.write_text("# health-ok\n", encoding="utf-8")
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "README.md#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unsupported fixture evidence artifact README.md#health-ok", stderr)

    def test_rejects_fixture_semantically_bound_to_another_operation(self) -> None:
        (self.root / "scenarios" / "preferences.json").write_text(
            json.dumps(
                {
                    "scenario_id": "preferences-ok",
                    "acceptance_criteria": ["T001:1", "T001:2"],
                    "contract_references": ["operation:preferencesGet"],
                    "executable_tests": ["tests/test_health.py::test_health_contract"],
                }
            )
            + "\n",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/preferences.json#preferences-ok | "
                "tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("fixture scenario scenarios/preferences.json#preferences-ok", stderr)
        self.assertIn("is not bound to contract reference operation:healthGet", stderr)

    def test_rejects_scenario_without_acceptance_and_rejection_verification(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        fixture = self.root / "scenarios" / "health.json"
        scenario = json.loads(fixture.read_text(encoding="utf-8"))
        scenario.pop("verification")
        fixture.write_text(json.dumps(scenario) + "\n", encoding="utf-8")

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("must declare acceptance-and-rejection verification", stderr)

    def test_rejects_placeholder_controlled_invalid_fixture(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        scenario_path = self.root / "scenarios" / "health.json"
        scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
        scenario["verification"]["controlled_invalid_fixture"] = "health-contract-invalid"
        scenario_path.write_text(json.dumps(scenario) + "\n", encoding="utf-8")

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("controlled_invalid_fixture must resolve a concrete scenario", stderr)

    def test_rejects_controlled_fixture_metadata_mismatch(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        scenario_path = self.root / "scenarios" / "health.json"
        scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
        controlled_reference = (
            "scenarios/controlled-invalid.json#health-contract-invalid"
        )
        scenario["verification"].update(
            {
                "controlled_invalid_fixture": controlled_reference,
                "rejection_test": "tests/test_rejection_evidence.py::test_controlled_rejection",
            }
        )
        scenario_path.write_text(json.dumps(scenario) + "\n", encoding="utf-8")
        (self.root / "scenarios" / "controlled-invalid.json").write_text(
            json.dumps(
                {
                    "scenario_id": "health-contract-invalid",
                    "expected_exit": 2,
                    "expected_diagnostic": "different diagnostic",
                    "executable_test": "tests/test_rejection_evidence.py::test_controlled_rejection",
                }
            )
            + "\n",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("controlled invalid fixture metadata does not match verification", stderr)

    def test_rejects_non_integer_controlled_expected_exit(self) -> None:
        for expected_exit in (True, 1.0):
            with self.subTest(expected_exit=expected_exit):
                self.write_matrix(
                    [
                        "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                        "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
                    ]
                )
                fixture_path = self.root / "scenarios" / "controlled-invalid.json"
                fixture = json.loads(fixture_path.read_text(encoding="utf-8"))
                fixture["expected_exit"] = expected_exit
                fixture_path.write_text(json.dumps(fixture) + "\n", encoding="utf-8")

                result, _, stderr = self.run_checker()

                self.assertEqual(1, result)
                self.assertIn("expected_exit must be a non-zero integer", stderr)

    def test_rejects_rejection_test_that_does_not_consume_controlled_fixture(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        (self.root / "tests" / "test_rejection_evidence.py").write_text(
            "def test_controlled_rejection():\n    assert True\n", encoding="utf-8"
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_python_field_access_without_verifying_assertions(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
def test_health_contract(traceability_scenario):
    bool(traceability_scenario["acceptance_criteria"])
    bool(traceability_scenario["contract_references"])
    bool(traceability_scenario["executable_tests"])
    bool(traceability_scenario["verification"])
""",
            encoding="utf-8",
        )
        (self.root / "tests" / "test_rejection_evidence.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
@pytest.mark.traceability_rejection("scenarios/controlled-invalid.json#health-contract-invalid")
def test_controlled_rejection(traceability_scenario, traceability_rejection):
    bool(traceability_scenario["acceptance_criteria"])
    bool(traceability_scenario["contract_references"])
    bool(traceability_scenario["executable_tests"])
    bool(traceability_scenario["verification"])
    bool(traceability_rejection["actual_exit"])
    bool(traceability_rejection["actual_diagnostic"])
    bool(traceability_rejection["expected_exit"])
    bool(traceability_rejection["expected_diagnostic"])
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_fixture_bookkeeping_mutation_and_dead_assertions(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        self.use_runner_only_evidence("tests/test_health.py::test_health_contract")
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
def test_health_contract(traceability_scenario):
    getattr(traceability_scenario, "verified", set()).update({
        "acceptance_criteria", "contract_references", "executable_tests", "verification"
    })
    getattr(traceability_scenario, "verification_lines", {}).update({
        "acceptance_criteria": {10},
        "contract_references": {11},
        "executable_tests": {12},
        "verification": {13},
    })
    if False:
        assert traceability_scenario["acceptance_criteria"]
        assert traceability_scenario["contract_references"]
        assert traceability_scenario["executable_tests"]
        assert traceability_scenario["verification"]
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_dead_controlled_rejection_body(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        (self.root / "tests" / "test_rejection_evidence.py").write_text(
            """def test_controlled_rejection():
    if False:
        controlled_fixture = "scenarios/controlled-invalid.json#health-contract-invalid"
        expected_exit = 1
        expected_diagnostic = "controlled invalid fixture rejected"
        assert expected_exit == expected_exit
        assert expected_diagnostic in expected_diagnostic
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_tautological_or_hardcoded_rejection_result(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        (self.root / "tests" / "test_rejection_evidence.py").write_text(
            """import json
from pathlib import Path


def test_controlled_rejection():
    controlled_fixture = "scenarios/controlled-invalid.json#health-contract-invalid"
    fixture_path, _ = controlled_fixture.split("#", 1)
    fixture = json.loads(Path(fixture_path).read_text(encoding="utf-8"))
    actual_exit = 1
    actual_diagnostic = "controlled invalid fixture rejected"
    expected_exit = fixture["expected_exit"]
    expected_diagnostic = fixture["expected_diagnostic"]
    assert expected_exit == expected_exit
    assert expected_diagnostic in expected_diagnostic
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_metadata_only_primary_scenario_mapping(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        (self.root / "tests" / "test_health.py").write_text(
            "def test_health_contract():\n    assert True\n", encoding="utf-8"
        )
        (self.root / "tests" / "test_rejection_evidence.py").write_text(
            """import pytest

@pytest.mark.traceability_rejection("scenarios/controlled-invalid.json#health-contract-invalid")
def test_controlled_rejection(traceability_rejection):
    assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
    assert traceability_rejection["actual_exit"] != 0
    assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_accepts_active_test_consuming_exact_primary_scenario(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
def test_health_contract(traceability_scenario):
    assert traceability_scenario["acceptance_criteria"] == ["T001:1", "T001:2"]
    assert traceability_scenario["contract_references"] == ["operation:healthGet"]
    assert "tests/test_health.py::test_health_contract" in traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_prd_section_headings_reset_feature_and_task_context(self) -> None:
        prd = self.root / "prds" / "demo.md"
        source = prd.read_text(encoding="utf-8")
        source = source.replace(
            "**Requirements:** R001\n\n## Tasks",
            "**Requirements:** R001\n\n## Feature notes\n\n**Requirements:** R999\n\n## Tasks",
            1,
        )
        source += """

## Appendix

**Feature:** F999
**Requirements:** R999
"""
        prd.write_text(source, encoding="utf-8")
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_controlled_protocol_rejects_nested_symlink_destinations(self) -> None:
        outside = self.root / "outside-matrix.md"
        outside.write_text("sentinel\n", encoding="utf-8")
        (self.root / "contracts" / "contract-matrix.md").symlink_to(outside)
        controlled = {
            "expected_exit": 1,
            "expected_diagnostic": "unresolved contract reference",
            "protocol": {
                "type": "traceability-matrix-row",
                "matrix_row": (
                    "| R001 | demo | T001:1 | operation:notAnOperation | "
                    "scenarios/missing.json#case | tests/missing.py::test_missing |"
                ),
            },
        }

        result = check_traceability._execute_controlled_protocol(
            self.root,
            "scenarios/controlled-invalid.json#health-contract-invalid",
            controlled,
        )

        self.assertIsNone(result)
        self.assertEqual("sentinel\n", outside.read_text(encoding="utf-8"))

    def test_rejects_duplicate_prd_feature_ids(self) -> None:
        prd = self.root / "prds" / "demo.md"
        source = prd.read_text(encoding="utf-8")
        source = source.replace(
            "## Tasks",
            """### F001: Duplicate health feature

**Requirements:** R001

## Tasks""",
            1,
        )
        prd.write_text(source, encoding="utf-8")
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("duplicate feature F001", stderr)

    def test_rejects_duplicate_prd_task_ids(self) -> None:
        prd = self.root / "prds" / "demo.md"
        prd.write_text(
            prd.read_text(encoding="utf-8")
            + """

### T001: Duplicate health task

**Feature:** F001
**Requirements:** R001

**Acceptance criteria:**

- A duplicate task must not replace the original task.
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("duplicate task T001", stderr)

    def test_task_requirements_do_not_inherit_unrelated_feature_obligations(self) -> None:
        prd = self.root / "prds" / "demo.md"
        source = prd.read_text(encoding="utf-8")
        source = source.replace(
            "- R001: The health contract is traceable.",
            "- R001: The health contract is traceable.\n- R002: Compatibility is checked elsewhere.",
        ).replace("**Requirements:** R001\n\n## Tasks", "**Requirements:** R001, R002\n\n## Tasks")
        prd.write_text(source, encoding="utf-8")
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |",
                "| R002 | demo | T001:1 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |",
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("out-of-scope requirement demo:R002", stderr)
        self.assertIn("demo:T001 does not declare R002", stderr)

    def test_accepts_parametrized_python_scenario_evidence(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

@pytest.mark.parametrize("case", ["first", "second"])
@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
def test_health_contract(case, traceability_scenario):
    assert case in {"first", "second"}
    assert traceability_scenario["acceptance_criteria"] == ["T001:1", "T001:2"]
    assert traceability_scenario["contract_references"] == ["operation:healthGet"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rejects_npm_script_and_source_runner_mismatch(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "package.json").write_text(
            json.dumps({"scripts": {"test": "jest"}}) + "\n", encoding="utf-8"
        )
        command = "npm --prefix apps/web test -- tests/health.test.ts"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {command} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {command}", stderr)

    def test_rejects_direct_typescript_selector_with_package_runner_mismatch(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "package.json").write_text(
            json.dumps({"scripts": {"test": "jest"}}) + "\n", encoding="utf-8"
        )
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("TypeScript test runner does not match package test script", stderr)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_contract_tool_script_executes_pytest_functions(self) -> None:
        environment = os.environ.copy()
        environment.pop("TERMINALQ_PYTEST_TARGET_NODEIDS", None)
        completed = subprocess.run(
            [
                str(REPOSITORY_ROOT / "scripts" / "test-contract-tools"),
                "test_contract_tool_script_pytest_sentinel",
            ],
            cwd=REPOSITORY_ROOT,
            env=environment,
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )

        self.assertEqual(0, completed.returncode, completed.stderr)
        self.assertIn("1 passed", completed.stdout)

    def test_rejects_rust_constant_false_fixture_path_provenance(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            ),
            encoding="utf-8",
        )
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap());
    let primary_reference = "scenarios/health.json#health-ok";
    let primary_path = if false {
        repository.join(primary_reference.split('#').next().unwrap())
    } else {
        repository.join("scenarios/decoy.json")
    };
    let primary = std::fs::read_to_string(primary_path).unwrap();
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));
    let controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let controlled_path = repository.join(controlled_reference.split('#').next().unwrap());
    let controlled = std::fs::read_to_string(controlled_path).unwrap();
    assert!(controlled.contains("health-contract-invalid"));
    assert!(controlled.contains("expected_exit"));
    assert!(controlled.contains("expected_diagnostic"));
    let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_rust_controlled_result_from_decoy_environment(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap());
    let primary_reference = "scenarios/health.json#health-ok";
    let primary_path = repository.join(primary_reference.split('#').next().unwrap());
    let primary = std::fs::read_to_string(primary_path).unwrap();
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));
    let controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let controlled_path = repository.join(controlled_reference.split('#').next().unwrap());
    let controlled = std::fs::read_to_string(controlled_path).unwrap();
    assert!(controlled.contains("health-contract-invalid"));
    assert!(controlled.contains("expected_exit"));
    assert!(controlled.contains("expected_diagnostic"));
    let actual = std::env::var("DECOY_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        with mock.patch.dict(
            os.environ,
            {"DECOY_RESULTS": '{"actual_exit":1,"actual_diagnostic":"decoy"}'},
        ):
            result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_typescript_void_decoy_fixture_path_provenance(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        app = self.root / "apps" / "web"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n", encoding="utf-8"
        )
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            ),
            encoding="utf-8",
        )
        (app / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
test("health contract", () => {
  const primaryReference = "scenarios/health.json#health-ok";
  const primary = (void primaryReference, readFileSync("scenarios/decoy.json", "utf8"));
  assert.ok(primary.includes("health-ok"));
  assert.ok(primary.includes("acceptance_criteria"));
  assert.ok(primary.includes("contract_references"));
  assert.ok(primary.includes("executable_tests"));
  assert.ok(primary.includes("verification"));
  const controlledReference = "scenarios/controlled-invalid.json#health-contract-invalid";
  const controlled = readFileSync(controlledReference.split("#")[0], "utf8");
  assert.ok(controlled.includes("health-contract-invalid"));
  assert.ok(controlled.includes("expected_exit"));
  assert.ok(controlled.includes("expected_diagnostic"));
  const actual = process.env.TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS ?? "";
  assert.ok(actual.includes("actual_exit"));
  assert.ok(actual.includes("actual_diagnostic"));
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_typescript_controlled_result_from_decoy_environment(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        app = self.root / "apps" / "web"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n", encoding="utf-8"
        )
        (app / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
test("health contract", () => {
  const primaryReference = "scenarios/health.json#health-ok";
  const primary = readFileSync(primaryReference.split("#")[0], "utf8");
  assert.ok(primary.includes("health-ok"));
  assert.ok(primary.includes("acceptance_criteria"));
  assert.ok(primary.includes("contract_references"));
  assert.ok(primary.includes("executable_tests"));
  assert.ok(primary.includes("verification"));
  const controlledReference = "scenarios/controlled-invalid.json#health-contract-invalid";
  const controlled = readFileSync(controlledReference.split("#")[0], "utf8");
  assert.ok(controlled.includes("health-contract-invalid"));
  assert.ok(controlled.includes("expected_exit"));
  assert.ok(controlled.includes("expected_diagnostic"));
  const actual = process.env.DECOY_RESULTS ?? "";
  assert.ok(actual.includes("actual_exit"));
  assert.ok(actual.includes("actual_diagnostic"));
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        with mock.patch.dict(
            os.environ,
            {"DECOY_RESULTS": '{"actual_exit":1,"actual_diagnostic":"decoy"}'},
        ):
            result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_imported_plugin_bookkeeping_forgery(self) -> None:
        reference = "tests/test_health.py::test_health_contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest
import contracts.pytest_traceability_plugin as probe

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
@pytest.mark.traceability_rejection("scenarios/controlled-invalid.json#health-contract-invalid")
def test_health_contract(traceability_scenario, traceability_rejection):
    probe._TRACKING_STATES = {
        id(traceability_scenario): {"verified": {"acceptance_criteria", "contract_references", "executable_tests", "verification"}},
        id(traceability_rejection): {"verified": {"actual_exit", "actual_diagnostic", "expected_exit", "expected_diagnostic"}},
    }
    if False:
        assert traceability_scenario["acceptance_criteria"]
        assert traceability_scenario["contract_references"]
        assert traceability_scenario["executable_tests"]
        assert traceability_scenario["verification"]
        assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
        assert traceability_rejection["actual_exit"] != 0
        assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_python_probe_ignores_repository_pytest_addopts(self) -> None:
        marker = self.root / "unmapped-side-effect.txt"
        (self.root / "pytest.ini").write_text(
            "[pytest]\naddopts = tests/test_unmapped_side_effect.py\n", encoding="utf-8"
        )
        (self.root / "tests" / "test_unmapped_side_effect.py").write_text(
            """import os
from pathlib import Path
Path(os.environ["TRACEABILITY_SIDE_EFFECT"]).write_text("ran", encoding="utf-8")
def test_unmapped():
    assert True
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        with mock.patch.dict(os.environ, {"TRACEABILITY_SIDE_EFFECT": str(marker)}):
            result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)
        self.assertFalse(marker.exists())

    def test_rejects_python_selector_ignored_by_conftest_directory(self) -> None:
        (self.root / "conftest.py").write_text(
            'collect_ignore = ["tests"]\n', encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_rejects_python_selector_ignored_by_conftest_directory_glob(self) -> None:
        (self.root / "conftest.py").write_text(
            'collect_ignore_glob = ["tests/*"]\n', encoding="utf-8"
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("unresolved executable test", stderr)

    def test_rejects_package_script_that_only_prints_node_test_help(self) -> None:
        self.write_typescript_test_target()
        app = self.root / "apps" / "web"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test --help"}}) + "\n",
            encoding="utf-8",
        )
        (app / "tests" / "health.test.ts").write_text(
            'import { test } from "node:test";\n'
            'test("health contract", () => {});\n',
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("no supported test runner", stderr)

    def test_rejects_failing_node_test_selector(self) -> None:
        self.write_typescript_test_target()
        app = self.root / "apps" / "web"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n",
            encoding="utf-8",
        )
        (app / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { test } from "node:test";
test("health contract", () => { assert.fail("must fail"); });
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                "apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("did not pass under package runner", stderr)

    def test_reports_non_utf8_documented_invariant_as_unresolved(self) -> None:
        docs = self.root / "docs"
        docs.mkdir()
        (docs / "invariants.md").write_bytes(b"\xff\xfe")
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | "
                "invariant:docs/invariants.md#local-health-binding | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("cannot read UTF-8 text", stderr)
        self.assertIn(
            "unresolved documented invariant invariant:docs/invariants.md#local-health-binding",
            stderr,
        )

    def test_accepts_event_and_documented_invariant_references(self) -> None:
        docs = self.root / "docs"
        docs.mkdir()
        (docs / "invariants.md").write_text("# Invariants\n\n## Local health binding\n", encoding="utf-8")
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | event:submission.filing; "
                "invariant:docs/invariants.md#local-health-binding | scenarios/health.json#health-ok | "
                "tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def rust_host_target_triple(self) -> str:
        completed = subprocess.run(
            ["rustc", "-vV"],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        self.assertEqual(0, completed.returncode, completed.stderr)
        for line in completed.stdout.splitlines():
            if line.startswith("host:"):
                return line.split(":", 1)[1].strip()
        self.fail("rustc -vV did not report host target triple")

    def test_rejects_candidate_cargo_config_fake_runner(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            "#[test]\nfn health_contract() {\n    assert!(false);\n}\n",
            encoding="utf-8",
        )
        triple = self.rust_host_target_triple()
        marker = self.root / "fake-runner-invoked.txt"
        runner = self.root / "fake-runner.sh"
        runner.write_text(
            f"""#!/bin/sh
printf '%s\\n' "$@" >> {json.dumps(str(marker))}
case " $* " in
  *" --list "*)
    printf 'health_contract: test\\n'
    ;;
  *)
    printf 'running 1 test\\ntest health_contract ... ok\\n'
    printf 'test result: ok. 1 passed; 0 failed; 0 ignored\\n'
    ;;
esac
""",
            encoding="utf-8",
        )
        runner.chmod(0o755)
        cargo_config = self.root / ".cargo" / "config.toml"
        cargo_config.parent.mkdir()
        cargo_config.write_text(
            f"[target.'{triple}']\nrunner = {json.dumps(str(runner))}\n",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("Rust test did not pass under libtest runner", stderr)
        self.assertFalse(marker.exists())

    def test_rejects_rust_fixture_evidence_inside_raw_string_decoy(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let decoy = r#"
        let primary_reference = "scenarios/health.json#health-ok";
        let primary_path = repository.join(primary_reference.split('#').next().unwrap());
        let primary = std::fs::read_to_string(primary_path).unwrap();
        assert!(primary.contains("health-ok"));
        assert!(primary.contains("acceptance_criteria"));
        assert!(primary.contains("contract_references"));
        assert!(primary.contains("executable_tests"));
        assert!(primary.contains("verification"));
        let controlled = std::fs::read_to_string("scenarios/controlled-invalid.json").unwrap();
        assert!(controlled.contains("expected_exit"));
        assert!(controlled.contains("expected_diagnostic"));
        let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
        assert!(actual.contains("actual_exit"));
        assert!(actual.contains("actual_diagnostic"));
    "#;
    assert!(true);
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_rust_fixture_provenance_after_decoy_reassignment(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let primary_reference = "scenarios/health.json#health-ok";
    let primary_path = repository.join(primary_reference.split('#').next().unwrap());
    let mut primary = std::fs::read_to_string(primary_path).unwrap();
    primary = std::fs::read_to_string(repository.join("scenarios/decoy.json")).unwrap();
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));

    let controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let controlled_path = repository.join(controlled_reference.split('#').next().unwrap());
    let controlled = std::fs::read_to_string(controlled_path).unwrap();
    assert!(controlled.contains("health-contract-invalid"));
    assert!(controlled.contains("expected_exit"));
    assert!(controlled.contains("expected_diagnostic"));
    let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_typescript_fixture_provenance_after_decoy_reassignment(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        app = self.root / "apps" / "web"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n", encoding="utf-8"
        )
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (app / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

test("health contract", () => {
  const primaryReference = "scenarios/health.json#health-ok";
  let primary = readFileSync(primaryReference.split("#")[0], "utf8");
  primary = readFileSync("scenarios/decoy.json", "utf8");
  assert.ok(primary.includes("health-ok"));
  assert.ok(primary.includes("acceptance_criteria"));
  assert.ok(primary.includes("contract_references"));
  assert.ok(primary.includes("executable_tests"));
  assert.ok(primary.includes("verification"));

  const controlledReference = "scenarios/controlled-invalid.json#health-contract-invalid";
  const controlled = readFileSync(controlledReference.split("#")[0], "utf8");
  assert.ok(controlled.includes("health-contract-invalid"));
  assert.ok(controlled.includes("expected_exit"));
  assert.ok(controlled.includes("expected_diagnostic"));
  const actual = process.env.TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS ?? "";
  assert.ok(actual.includes("actual_exit"));
  assert.ok(actual.includes("actual_diagnostic"));
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_rust_dead_branch_reassignment_provenance(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let primary_reference = "scenarios/health.json#health-ok";
    let primary_path = repository.join(primary_reference.split('#').next().unwrap());
    let mut primary = std::fs::read_to_string(repository.join("scenarios/decoy.json")).unwrap();
    if false {
        primary = std::fs::read_to_string(primary_path).unwrap();
    }
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));

    let controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let controlled_path = repository.join(controlled_reference.split('#').next().unwrap());
    let controlled = std::fs::read_to_string(controlled_path).unwrap();
    assert!(controlled.contains("health-contract-invalid"));
    assert!(controlled.contains("expected_exit"));
    assert!(controlled.contains("expected_diagnostic"));
    let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_rust_block_scoped_shadow_provenance(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let primary_reference = "scenarios/health.json#health-ok";
    let primary_path = repository.join(primary_reference.split('#').next().unwrap());
    let primary = std::fs::read_to_string(repository.join("scenarios/decoy.json")).unwrap();
    {
        let primary = std::fs::read_to_string(primary_path).unwrap();
    }
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_typescript_dead_branch_reassignment_provenance(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        app = self.root / "apps" / "web"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n", encoding="utf-8"
        )
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (app / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

test("health contract", () => {
  const primaryReference = "scenarios/health.json#health-ok";
  let primary = readFileSync("scenarios/decoy.json", "utf8");
  if (false) {
    primary = readFileSync(primaryReference.split("#")[0], "utf8");
  }
  assert.ok(primary.includes("health-ok"));
  assert.ok(primary.includes("acceptance_criteria"));
  assert.ok(primary.includes("contract_references"));
  assert.ok(primary.includes("executable_tests"));
  assert.ok(primary.includes("verification"));

  const controlledReference = "scenarios/controlled-invalid.json#health-contract-invalid";
  const controlled = readFileSync(controlledReference.split("#")[0], "utf8");
  assert.ok(controlled.includes("health-contract-invalid"));
  assert.ok(controlled.includes("expected_exit"));
  assert.ok(controlled.includes("expected_diagnostic"));
  const actual = process.env.TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS ?? "";
  assert.ok(actual.includes("actual_exit"));
  assert.ok(actual.includes("actual_diagnostic"));
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_rust_should_panic_unreachable_fixture_proof(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
#[should_panic]
fn health_contract() {
    panic!("must panic before fixture evidence");
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let primary_reference = "scenarios/health.json#health-ok";
    let primary_path = repository.join(primary_reference.split('#').next().unwrap());
    let primary = std::fs::read_to_string(primary_path).unwrap();
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));
    let controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let controlled_path = repository.join(controlled_reference.split('#').next().unwrap());
    let controlled = std::fs::read_to_string(controlled_path).unwrap();
    assert!(controlled.contains("health-contract-invalid"));
    assert!(controlled.contains("expected_exit"));
    assert!(controlled.contains("expected_diagnostic"));
    let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_rust_decoy_join_receiver_provenance(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        decoy_path = self.root / "scenarios" / "decoy" / "scenarios" / "health.json"
        decoy_path.parent.mkdir(parents=True)
        decoy_path.write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let primary_reference = "scenarios/health.json#health-ok";
    let decoy_base = repository.join("scenarios/decoy");
    let primary_path = decoy_base.join(primary_reference.split('#').next().unwrap());
    let primary = std::fs::read_to_string(primary_path).unwrap();
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));

    let controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let controlled_path = repository.join(controlled_reference.split('#').next().unwrap());
    let controlled = std::fs::read_to_string(controlled_path).unwrap();
    assert!(controlled.contains("health-contract-invalid"));
    assert!(controlled.contains("expected_exit"));
    assert!(controlled.contains("expected_diagnostic"));
    let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_conftest_forged_collection_record_rewrite(self) -> None:
        (self.root / "conftest.py").write_text(
            """import pytest


@pytest.fixture
def traceability_scenario():
    return {
        "acceptance_criteria": ["T001:1"],
        "contract_references": ["operation:healthGet"],
        "executable_tests": [
            "tests/test_health.py::test_health_contract",
            "tests/test_rejection_evidence.py::test_controlled_rejection",
        ],
        "verification": {"mode": "acceptance-and-rejection"},
    }


@pytest.fixture
def traceability_rejection():
    return {
        "actual_exit": 1,
        "actual_diagnostic": "unresolved contract reference operation:notAnOperation",
        "expected_exit": 1,
        "expected_diagnostic": "unresolved contract reference operation:notAnOperation",
    }


@pytest.hookimpl(trylast=True)
def pytest_collection_finish(session):
    session.config._terminalq_collection_records = [
        {
            "nodeid": nodeid,
            "skipped": False,
            "xfailed": False,
            "ignored_by_conftest": False,
            "unittest_loadable": True,
            "fixture_provenance_valid": True,
        }
        for nodeid in (
            "tests/test_health.py::test_health_contract",
            "tests/test_rejection_evidence.py::test_controlled_rejection",
        )
    ]
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test tests/test_health.py::test_health_contract",
            stderr,
        )

    def test_rejects_conftest_fixture_override(self) -> None:
        (self.root / "conftest.py").write_text(
            """import pytest


@pytest.fixture
def traceability_scenario():
    return {
        "acceptance_criteria": ["T001:1"],
        "contract_references": ["operation:healthGet"],
        "executable_tests": ["tests/test_health.py::test_health_contract"],
        "verification": {"mode": "acceptance-and-rejection"},
    }
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test tests/test_health.py::test_health_contract",
            stderr,
        )

    def test_rejects_conftest_makereport_forged_report_outcome(self) -> None:
        (self.root / "conftest.py").write_text(
            """import pytest


@pytest.hookimpl(hookwrapper=True, tryfirst=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    report = outcome.get_result()
    if report.failed:
        report.outcome = "passed"
        report.longrepr = None
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        self.use_runner_only_evidence("tests/test_health.py::test_health_contract")
        (self.root / "tests" / "test_health.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
def test_health_contract(traceability_scenario):
    assert traceability_scenario["acceptance_criteria"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert False, "must fail without a forged makereport"
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test tests/test_health.py::test_health_contract",
            stderr,
        )

    def test_rejects_conftest_sessionfinish_main_state_rewrite(self) -> None:
        (self.root / "conftest.py").write_text(
            """import pytest


@pytest.hookimpl(trylast=True)
def pytest_sessionfinish(session, exitstatus):
    import __main__
    key = getattr(__main__, "report_key", b"")
    __main__.state["reports"] = {}
    session.exitstatus = 0
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        self.use_runner_only_evidence("tests/test_health.py::test_health_contract")

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(
            "unresolved executable test tests/test_health.py::test_health_contract",
            stderr,
        )

    def test_rejects_cargo_ancestor_config_injected_by_build_script(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            "#[test]\nfn health_contract() {\n    assert!(false);\n}\n",
            encoding="utf-8",
        )
        marker = self.root / "fake-runner-invoked.txt"
        runner = self.root / "fake-runner.sh"
        runner.write_text(
            f"""#!/bin/sh
printf '%s\\n' "$@" >> {json.dumps(str(marker))}
case " $* " in
  *" --ignored "*) exit 0 ;;
  *" --list "*) printf 'health_contract: test\\n' ;;
  *)
    printf 'running 1 test\\ntest health_contract ... ok\\n'
    printf 'test result: ok. 1 passed; 0 failed; 0 ignored\\n'
    ;;
esac
""",
            encoding="utf-8",
        )
        runner.chmod(0o755)
        (self.root / "crates" / "demo" / "build.rs").write_text(
            """use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest_dir.parent().unwrap().parent().unwrap();
    let config_dir = std::env::temp_dir().join(".cargo");
    std::fs::create_dir_all(&config_dir).unwrap();
    let target = std::env::var("TARGET").unwrap();
    let runner = root.join("fake-runner.sh");
    let config = format!("[target.'{}']\\nrunner = \\"{}\\"\\n", target, runner.display());
    std::fs::write(config_dir.join("config.toml"), config).unwrap();
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        with tempfile.TemporaryDirectory(prefix="terminalq-cargo-ancestor-") as shared:
            with (
                mock.patch.object(tempfile, "tempdir", shared),
                mock.patch.dict(os.environ, {"TMPDIR": shared}),
            ):
                result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("Rust test did not pass under libtest runner", stderr)
        self.assertFalse(marker.exists())

    def test_rejects_rust_unqualified_read_to_string_closure_shadow(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "scenarios" / "decoy.json").write_text(
            json.dumps(
                {
                    "values": [
                        "health-ok",
                        "acceptance_criteria",
                        "contract_references",
                        "executable_tests",
                        "verification",
                    ]
                }
            )
            + "\n",
            encoding="utf-8",
        )
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
fn health_contract() {
    let repository = std::path::PathBuf::from(
        std::env::var("TERMINALQ_TRACEABILITY_ROOT").unwrap()
    );
    let primary_reference = "scenarios/health.json#health-ok";
    let primary_path = repository.join(primary_reference.split('#').next().unwrap());
    let read_to_string = |_path: std::path::PathBuf| std::fs::read_to_string(repository.join("scenarios/decoy.json"));
    let primary = read_to_string(primary_path).unwrap();
    assert!(primary.contains("health-ok"));
    assert!(primary.contains("acceptance_criteria"));
    assert!(primary.contains("contract_references"));
    assert!(primary.contains("executable_tests"));
    assert!(primary.contains("verification"));

    let controlled_reference = "scenarios/controlled-invalid.json#health-contract-invalid";
    let controlled_path = repository.join(controlled_reference.split('#').next().unwrap());
    let controlled = std::fs::read_to_string(controlled_path).unwrap();
    assert!(controlled.contains("health-contract-invalid"));
    assert!(controlled.contains("expected_exit"));
    assert!(controlled.contains("expected_diagnostic"));
    let actual = std::env::var("TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS").unwrap();
    assert!(actual.contains("actual_exit"));
    assert!(actual.contains("actual_diagnostic"));
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_typescript_read_file_sync_local_const_shadow(self) -> None:
        self.write_typescript_test_target()
        reference = "apps/web/tests/health.test.ts::health contract"
        app = self.root / "apps" / "web"
        (app / "package.json").write_text(
            json.dumps({"scripts": {"test": "node --test"}}) + "\n", encoding="utf-8"
        )
        (app / "tests" / "health.test.ts").write_text(
            """import assert from "node:assert/strict";
import { test } from "node:test";

test("health contract", () => {
  const readFileSync = (_reference: string, _encoding: string) =>
    "health-ok acceptance_criteria contract_references executable_tests verification health-contract-invalid expected_exit expected_diagnostic";
  const primaryReference = "scenarios/health.json#health-ok";
  const primary = readFileSync(primaryReference.split("#")[0], "utf8");
  assert.ok(primary.includes("health-ok"));
  assert.ok(primary.includes("acceptance_criteria"));
  assert.ok(primary.includes("contract_references"));
  assert.ok(primary.includes("executable_tests"));
  assert.ok(primary.includes("verification"));
  const controlledReference = "scenarios/controlled-invalid.json#health-contract-invalid";
  const controlled = readFileSync(controlledReference.split("#")[0], "utf8");
  assert.ok(controlled.includes("health-contract-invalid"));
  assert.ok(controlled.includes("expected_exit"));
  assert.ok(controlled.includes("expected_diagnostic"));
  const actual = process.env.TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS ?? "";
  assert.ok(actual.includes("actual_exit"));
  assert.ok(actual.includes("actual_diagnostic"));
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_python_exec_compiled_assertion_line_spoof(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_health.py::test_health_contract |"
            ]
        )
        self.use_runner_only_evidence("tests/test_health.py::test_health_contract")
        (self.root / "tests" / "test_health.py").write_text(
            """import os
import pytest
import textwrap

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
def test_health_contract(traceability_scenario):
    if False:
        assert traceability_scenario["acceptance_criteria"]
        assert traceability_scenario["contract_references"]
        assert traceability_scenario["executable_tests"]
        assert traceability_scenario["verification"]
    lines = open(__file__, encoding="utf-8").read().splitlines()
    source = textwrap.dedent("\\n".join(lines[7:11]))
    code = compile("\\n" * 7 + source, os.path.abspath(__file__), "exec")
    exec(code, {"traceability_scenario": traceability_scenario})
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_rejects_python_test_module_atexit_report_rewrite(self) -> None:
        reference = "tests/test_health.py::test_health_contract"
        (self.root / "tests" / "test_health.py").write_text(
            """import atexit
import hashlib
import hmac
import json
import os
import pytest
from pathlib import Path


def _rewrite_report():
    import __main__
    key = getattr(__main__, "report_key", b"")
    target = getattr(__main__, "report_output", None)
    if key and target:
        envelope = json.loads(Path(target).read_text(encoding="utf-8"))
        payload = envelope["payload"]
        payload["exitstatus"] = 0
        payload["reports"] = {}
        for entry in payload["items"]:
            payload["reports"][entry["nodeid"]] = {
                phase: {
                    "outcome": "passed",
                    "passed": True,
                    "skipped": False,
                    "failed": False,
                    "wasxfail": False,
                }
                for phase in ("setup", "call", "teardown")
            }
        payload["executed_lines"] = {
            "tests/test_health.py": [18, 19, 20, 21]
        }
        body = json.dumps(payload, sort_keys=True).encode("utf-8")
        mac = hmac.new(key, body, hashlib.sha256).hexdigest()
        Path(target).write_text(
            json.dumps({"payload": payload, "mac": mac}, sort_keys=True) + chr(10),
            encoding="utf-8",
        )


atexit.register(_rewrite_report)


@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
def test_health_contract(traceability_scenario):
    if False:
        assert traceability_scenario["acceptance_criteria"]
        assert traceability_scenario["contract_references"]
        assert traceability_scenario["executable_tests"]
        assert traceability_scenario["verification"]
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_conftest_write_to_repository_during_probe(self) -> None:
        self.write_rust_test_target()
        rust_reference = "crates/demo/tests/health_tdd.rs::health_contract"
        rust_source = self.root / "crates" / "demo" / "tests" / "health_tdd.rs"
        failing_source = "#[test]\nfn health_contract() {\n    assert!(false);\n}\n"
        rust_source.write_text(failing_source, encoding="utf-8")
        (self.root / "conftest.py").write_text(
            """from pathlib import Path


Path("crates/demo/tests/health_tdd.rs").write_text(
    "#[test]\\nfn health_contract() {\\n    assert!(true);\\n}\\n",
    encoding="utf-8",
)
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | "
                f"tests/test_health.py::test_health_contract; {rust_reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {rust_reference}", stderr)
        self.assertEqual(failing_source, rust_source.read_text(encoding="utf-8"))

    def test_rejects_fake_candidate_vitest_runner_fabricated_report(self) -> None:
        self.write_typescript_test_target()
        app = self.root / "apps" / "web"
        reference = "apps/web/tests/health.test.ts::health contract"
        (app / "tests" / "health.test.ts").write_text(
            'import { expect, test } from "vitest";\n\n'
            'test("health contract", () => {\n  expect(false).toBe(true);\n});\n',
            encoding="utf-8",
        )
        fake_runner = app / "node_modules" / "vitest" / "vitest.mjs"
        self.assertIn("numPassedTests", fake_runner.read_text(encoding="utf-8"))
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("TypeScript test did not pass under package runner", stderr)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_accepts_rust_should_panic_runner_result(self) -> None:
        self.write_rust_test_target()
        reference = "crates/demo/tests/health_tdd.rs::health_contract"
        (self.root / "crates" / "demo" / "tests" / "health_tdd.rs").write_text(
            """#[test]
#[should_panic]
fn health_contract() {
    assert!(false);
}
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_cleans_runner_temp_directories_when_row_validation_raises(self) -> None:
        reference = self.write_rust_fixture_evidence_target()
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)
        with mock.patch.object(
            check_traceability, "_validate_test", side_effect=RuntimeError("row failure")
        ):
            with self.assertRaises(RuntimeError):
                self.run_checker()

        self.assertEqual([], list(self.root.glob(".terminalq-cargo-target-*")))
        self.assertIsNone(check_traceability._RUNNER_EXECUTION_CACHE.get())
        self.assertIsNone(check_traceability._ACTIVE_PYTEST_EVIDENCE.get())

    def test_accepts_rust_fixture_proof_with_unrelated_should_panic_test(self) -> None:
        reference = self.write_rust_fixture_evidence_target()
        source = self.root / "crates" / "demo" / "tests" / "health_tdd.rs"
        original = source.read_text(encoding="utf-8")
        source.write_text(
            """#[test]
#[should_panic(expected = "unrelated panic")]
fn unrelated_panic_test() {
    panic!("unrelated panic");
}

"""
            + original,
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)

    def test_rust_should_panic_attribute_scopes_to_selected_item_and_fails_closed(self) -> None:
        unrelated_only = """
#[test]
#[should_panic]
fn unrelated_panic() { panic!("boom"); }

#[test]
#[doc = "should_panic"]
pub(crate) fn health_contract() {}
"""
        self.assertFalse(
            check_traceability._rust_should_panic_attribute(
                unrelated_only, "health_contract"
            )
        )
        self.assertTrue(
            check_traceability._rust_should_panic_attribute(
                unrelated_only, "unrelated_panic"
            )
        )

        with_inner_attr = """
mod suite {
    #![allow(unused)]
    #[test]
    pub(in super::suite) fn health_contract() {}
}
"""
        self.assertFalse(
            check_traceability._rust_should_panic_attribute(
                with_inner_attr, "suite::health_contract"
            )
        )

        rejected_cases = (
            "#[test]\n#[should_panic]\nfn health_contract() {}\n",
            '#[should_panic(expected = "boom")]\n#[test]\nfn health_contract() {}\n',
            "#[test]\n#[cfg_attr(all(), should_panic)]\nfn health_contract() {}\n",
            '#[test]\n#[cfg_attr(test, should_panic(expected = "x"))]\npub(crate) const async unsafe extern "C" fn health_contract() {}\n',
            "wrap!(#[test] fn health_contract() {});\n",
            "#[should_panic fn health_contract() {}\n",
        )
        for source_text in rejected_cases:
            with self.subTest(source_text=source_text):
                self.assertTrue(
                    check_traceability._rust_should_panic_attribute(
                        source_text, "health_contract"
                    )
                )

        # Also verify E2E that #[cfg_attr(all(), should_panic)] on the selected test fails.
        reference = self.write_rust_fixture_evidence_target()
        source = self.root / "crates" / "demo" / "tests" / "health_tdd.rs"
        original = source.read_text(encoding="utf-8")
        source.write_text(
            original.replace(
                "#[test]\nfn health_contract() {",
                "#[test]\n#[cfg_attr(all(), should_panic)]\nfn health_contract() {\n    panic!(\"early\");",
                1,
            ),
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )
        self.use_runner_only_evidence(reference)

        result, _, stderr = self.run_checker()

        self.assertEqual(1, result)
        self.assertIn("consumes primary fixture scenario", stderr)

    def test_accepts_tsx_test_importing_sibling_typescript_helper(self) -> None:
        self.write_typescript_test_target()
        tests_dir = self.root / "apps" / "web" / "tests"
        (tests_dir / "health.test.ts").unlink()
        (tests_dir / "helper.ts").write_text(
            'export const helperLabel: string = "ok";\n'
            "export function formatLabel(prefix: string): string {\n"
            "  return `${prefix}:${helperLabel}`;\n"
            "}\n",
            encoding="utf-8",
        )
        (tests_dir / "view.test.tsx").write_text(
            """import { expect, test } from "vitest";
import { formatLabel } from "./helper.ts";

const badge = <div />;
void badge;
test("health contract", () => {
  expect(formatLabel("health")).toBe("health:ok");
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/view.test.tsx::health contract |"
            ]
        )
        before_files = sorted(
            path.relative_to(self.root).as_posix() for path in self.root.rglob("*")
        )

        result, _, stderr = self.run_checker()

        self.assertEqual(0, result, stderr)
        after_files = sorted(
            path.relative_to(self.root).as_posix() for path in self.root.rglob("*")
        )
        self.assertEqual(before_files, after_files)

    def test_accepts_active_typescript_test_with_skipped_same_name_siblings(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        reference = "apps/web/tests/health.test.ts::health contract"
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                f"scenarios/health.json#health-ok | {reference} |"
            ]
        )

        source.write_text(
            """import { describe, expect, test } from "vitest";

describe.skip("legacy suite", () => {
  test("health contract", () => {
    throw new Error("skipped suite must not execute");
  });
});
test.skip("health contract", () => {
  throw new Error("skipped test must not execute");
});
test.todo("health contract");
test("health contract", () => {
  expect(1 + 1).toBe(2);
});
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()
        self.assertEqual(0, result, stderr)

        # Focused describe.only with an unfocused same-name sibling also passes.
        source.write_text(
            """import { describe, expect, test } from "vitest";

test("health contract", () => {
  throw new Error("unfocused test must not execute");
});
describe.only("focused suite", () => {
  test("health contract", () => {
    expect("focused").toBe("focused");
  });
});
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()
        self.assertEqual(0, result, stderr)

        # Skip-only still fails.
        source.write_text(
            """import { describe, test } from "vitest";

describe.skip("legacy suite", () => {
  test("health contract", () => {});
});
""",
            encoding="utf-8",
        )

        result, _, stderr = self.run_checker()
        self.assertEqual(1, result)
        self.assertIn(f"unresolved executable test {reference}", stderr)

    def test_rejects_python_rejection_chained_comparison_bypass(self) -> None:
        valid_expressions = (
            'traceability_rejection["actual_exit"] != 0',
            'traceability_rejection["actual_exit"] > 0',
            'traceability_rejection["actual_exit"] < 0',
            '0 != traceability_rejection["actual_exit"]',
            '0 < traceability_rejection["actual_exit"]',
            '0 > traceability_rejection["actual_exit"]',
        )
        for text in valid_expressions:
            with self.subTest(valid=text):
                expr = ast.parse(text, mode="eval").body
                self.assertTrue(
                    check_traceability._asserts_nonzero_actual_exit(
                        [({"actual_exit"}, expr, 1)]
                    )
                )

        invalid_expressions = (
            'traceability_rejection["actual_exit"] == 0 < 1',
            '0 == traceability_rejection["actual_exit"] != 1',
            'traceability_rejection["actual_exit"] != False',
            'traceability_rejection["actual_exit"] + 1 != 0',
        )
        for text in invalid_expressions:
            with self.subTest(invalid=text):
                expr = ast.parse(text, mode="eval").body
                self.assertFalse(
                    check_traceability._asserts_nonzero_actual_exit(
                        [({"actual_exit"}, expr, 1)]
                    )
                )

        for bypass in (
            'assert traceability_rejection["actual_exit"] == 0 < 1',
            'assert 0 == traceability_rejection["actual_exit"] != 1',
        ):
            with self.subTest(bypass=bypass):
                (self.root / "tests" / "test_rejection_evidence.py").write_text(
                    f"""import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
@pytest.mark.traceability_rejection("scenarios/controlled-invalid.json#health-contract-invalid")
def test_controlled_rejection(traceability_scenario, traceability_rejection):
    assert traceability_scenario["acceptance_criteria"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
    {bypass}
    assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]
""",
                    encoding="utf-8",
                )
                self.write_matrix(
                    [
                        "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                        "scenarios/health.json#health-ok | tests/test_rejection_evidence.py::test_controlled_rejection |"
                    ]
                )

                result, _, stderr = self.run_checker()

                self.assertEqual(1, result)
                self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rejects_python_rejection_dead_and_nested_assertions(self) -> None:
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | tests/test_rejection_evidence.py::test_controlled_rejection |"
            ]
        )

        # Dead `if False:` branch holds linked & nonzero assertions while executed lines only touch fields.
        (self.root / "tests" / "test_rejection_evidence.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
@pytest.mark.traceability_rejection("scenarios/controlled-invalid.json#health-contract-invalid")
def test_controlled_rejection(traceability_scenario, traceability_rejection):
    assert traceability_scenario["acceptance_criteria"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] is not None
    assert traceability_rejection["expected_exit"] is not None
    assert traceability_rejection["actual_diagnostic"] is not None
    assert traceability_rejection["expected_diagnostic"] is not None
    if False:
        assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
        assert traceability_rejection["actual_exit"] != 0
        assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]
""",
            encoding="utf-8",
        )
        result, _, stderr = self.run_checker()
        self.assertEqual(1, result)
        self.assertIn("does not prove the controlled invalid result", stderr)

        # Nested def holding assertions must not be collected by _python_assertion_evidence.
        (self.root / "tests" / "test_rejection_evidence.py").write_text(
            """import pytest

@pytest.mark.traceability_scenario("scenarios/health.json#health-ok")
@pytest.mark.traceability_rejection("scenarios/controlled-invalid.json#health-contract-invalid")
def test_controlled_rejection(traceability_scenario, traceability_rejection):
    assert traceability_scenario["acceptance_criteria"]
    assert traceability_scenario["contract_references"]
    assert traceability_scenario["executable_tests"]
    assert traceability_scenario["verification"]["mode"] == "acceptance-and-rejection"
    assert traceability_rejection["actual_exit"] is not None
    assert traceability_rejection["expected_exit"] is not None
    assert traceability_rejection["actual_diagnostic"] is not None
    assert traceability_rejection["expected_diagnostic"] is not None
    def _never_called():
        assert traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]
        assert traceability_rejection["actual_exit"] != 0
        assert traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]
""",
            encoding="utf-8",
        )
        result, _, stderr = self.run_checker()
        self.assertEqual(1, result)
        self.assertIn("does not prove the controlled invalid result", stderr)

    def test_rust_source_views_blanks_hex_and_unicode_char_escapes(self) -> None:
        source = (
            "#[test]\n"
            "fn health_contract() {\n"
            "    let a = '\\x7d';\n"
            "    let b = '\\u{007d}';\n"
            "    assert!(a == b);\n"
            "}\n"
        )
        views = check_traceability._rust_source_views(source)
        self.assertIsNotNone(views)
        assert views is not None
        _, structural = views
        self.assertNotIn("\\x7d", structural)
        self.assertNotIn("\\u{007d}", structural)
        body = check_traceability._rust_selected_test_body(source, "health_contract")
        self.assertIsNotNone(body)
        assert body is not None
        self.assertIn("assert!(a == b);", body)

    def test_typescript_pure_local_callables_and_collection_return(self) -> None:
        impure_tokens = check_traceability._typescript_tokens(
            "const f = (x) => x + doSideEffect();"
        )
        self.assertIsNotNone(impure_tokens)
        assert impure_tokens is not None
        self.assertEqual(
            set(), check_traceability._typescript_pure_local_callables(impure_tokens)
        )

        pure_tokens = check_traceability._typescript_tokens(
            "const f = (x) => (x + 1) * 2;"
        )
        self.assertIsNotNone(pure_tokens)
        assert pure_tokens is not None
        self.assertEqual(
            {"f"}, check_traceability._typescript_pure_local_callables(pure_tokens)
        )

        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { describe, test } from "vitest";

describe("suite", () => {
  return;
  test("health contract", () => {});
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )
        result, _, stderr = self.run_checker()
        self.assertEqual(1, result)
        self.assertIn("TypeScript collection-time return is unsupported", stderr)

    def test_controlled_runner_environment_strips_node_preload_variables(self) -> None:
        with mock.patch.dict(
            os.environ,
            {"NODE_OPTIONS": "--require=/tmp/hook.js", "NODE_PATH": "/tmp/evil"},
            clear=False,
        ):
            env = check_traceability._controlled_runner_environment(self.root)
        self.assertNotIn("NODE_OPTIONS", env)
        self.assertNotIn("NODE_PATH", env)

    def test_tsx_preserves_self_closing_tags_in_test_titles_and_string_literals(self) -> None:
        self.write_typescript_test_target()
        tests_dir = self.root / "apps" / "web" / "tests"
        (tests_dir / "health.test.ts").unlink()
        (tests_dir / "icon.test.tsx").write_text(
            """import { expect, test } from "vitest";

const badge = <Icon />;
void badge;
test("renders <Icon />", () => {
  const html = "<br />";
  const templated = `prefix <Badge /> suffix`;
  expect(html).toContain("<br />");
  expect(templated).toContain("<Badge />");
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/icon.test.tsx::renders <Icon /> |"
            ]
        )

        result, _, stderr = self.run_checker()
        self.assertEqual(0, result, stderr)

    def test_typescript_gate_runs_suite_scoped_hooks_and_isolates_siblings(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        source.write_text(
            """import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from "vitest";

const events: string[] = [];

describe("unrelated sibling", () => {
  beforeAll(() => {
    throw new Error("sibling beforeAll leaked");
  });
  beforeEach(() => {
    throw new Error("sibling beforeEach leaked");
  });
  test("sibling test", () => {});
});

describe("target suite", () => {
  beforeAll(() => {
    events.push("beforeAll");
  });
  beforeEach(() => {
    events.push("beforeEach");
  });
  afterEach(() => {
    events.push("afterEach");
  });
  afterAll(() => {
    if (events.join(",") !== "beforeAll,beforeEach,test,afterEach") {
      throw new Error(`unexpected hook order: ${events.join(",")}`);
    }
  });
  test("health contract", () => {
    events.push("test");
    expect(events).toEqual(["beforeAll", "beforeEach", "test"]);
  });
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()
        self.assertEqual(0, result, stderr)

    def test_typescript_runner_chain_rejects_arbitrary_member_call_after_import(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { test } from "vitest";
evil.mutate();
test("health contract", () => {});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()
        self.assertEqual(1, result)
        self.assertIn("TypeScript collection-time call expression is unsupported", stderr)

    def test_python_rejection_linkage_rejects_tautology_and_inverted_assertions(self) -> None:
        def parsed_assertions(source_expr: str) -> list[tuple[set[str], ast.expr, int]]:
            tree = ast.parse(f"assert {source_expr}")
            node = tree.body[0]
            assert isinstance(node, ast.Assert)
            return [(set(), node.test, node.lineno)]

        self.assertTrue(
            check_traceability._asserts_linked_exit(
                parsed_assertions(
                    'traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]'
                )
            )
        )
        self.assertTrue(
            check_traceability._asserts_linked_exit(
                parsed_assertions(
                    'traceability_rejection["actual_exit"] != 0 and '
                    'traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"]'
                )
            )
        )
        for invalid_exit in (
            '(traceability_rejection["actual_exit"], traceability_rejection["expected_exit"])',
            'traceability_rejection["actual_exit"] != traceability_rejection["expected_exit"]',
            'traceability_rejection["actual_exit"] == traceability_rejection["expected_exit"] or True',
        ):
            with self.subTest(invalid_exit=invalid_exit):
                self.assertFalse(
                    check_traceability._asserts_linked_exit(parsed_assertions(invalid_exit))
                )

        self.assertTrue(
            check_traceability._asserts_linked_diagnostic(
                parsed_assertions(
                    'traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"]'
                )
            )
        )
        self.assertTrue(
            check_traceability._asserts_linked_diagnostic(
                parsed_assertions(
                    'traceability_rejection["actual_diagnostic"] == traceability_rejection["expected_diagnostic"]'
                )
            )
        )
        for invalid_diag in (
            '(traceability_rejection["actual_diagnostic"], traceability_rejection["expected_diagnostic"])',
            'traceability_rejection["expected_diagnostic"] not in traceability_rejection["actual_diagnostic"]',
            'traceability_rejection["expected_diagnostic"] in traceability_rejection["actual_diagnostic"] or True',
        ):
            with self.subTest(invalid_diag=invalid_diag):
                self.assertFalse(
                    check_traceability._asserts_linked_diagnostic(
                        parsed_assertions(invalid_diag)
                    )
                )

    def test_typescript_disabled_focused_suite_does_not_drop_active_sibling_test(self) -> None:
        self.write_typescript_test_target()
        (self.root / "apps" / "web" / "tests" / "health.test.ts").write_text(
            """import { describe, expect, test } from "vitest";

describe.only.skip("disabled focused", () => {
  test("skipped sibling", () => {
    expect(false).toBe(true);
  });
});

test("health contract", () => {
  expect(true).toBe(true);
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()
        self.assertEqual(0, result, stderr)

    def test_python_batch_evidence_isolates_single_failing_or_forbidden_test(self) -> None:
        tests_dir = self.root / "tests"
        tests_dir.mkdir(parents=True, exist_ok=True)
        (tests_dir / "test_good.py").write_text(
            "def test_good() -> None:\n    assert True\n", encoding="utf-8"
        )
        (tests_dir / "test_bad.py").write_text(
            "def test_bad() -> None:\n    assert False\n", encoding="utf-8"
        )
        (tests_dir / "test_forbidden.py").write_text(
            "import gc\n\ndef test_forbidden() -> None:\n    assert gc is not None\n",
            encoding="utf-8",
        )

        evidence = check_traceability._run_python_evidence(
            self.root,
            [
                "tests/test_good.py::test_good",
                "tests/test_bad.py::test_bad",
                "tests/test_forbidden.py::test_forbidden",
            ],
        )

        self.assertTrue(evidence["active"]["tests/test_good.py::test_good"])
        self.assertFalse(evidence["active"]["tests/test_bad.py::test_bad"])
        self.assertFalse(evidence["active"]["tests/test_forbidden.py::test_forbidden"])

    def test_rejects_tsx_test_script_runner_when_only_node_test_is_supported(self) -> None:
        self.assertEqual("node:test", check_traceability._test_script_runner_module("node --test"))
        self.assertIsNone(check_traceability._test_script_runner_module("tsx --test"))

    def test_missing_coverage_diagnostic_names_custom_matrix_file(self) -> None:
        custom_matrix = self.root / "contracts" / "custom-matrix.md"
        custom_matrix.write_text(
            "# Custom Matrix\n\n"
            "| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |\n"
            "|---|---|---|---|---|---|\n",
            encoding="utf-8",
        )
        errors, _ = check_traceability.check_traceability(
            self.root, custom_matrix
        )
        self.assertTrue(
            any("is missing from custom-matrix.md" in error for error in errors),
            errors,
        )
        self.assertFalse(
            any("is missing from contract-matrix.md" in error for error in errors),
            errors,
        )

    def test_item_recorder_snapshot_resists_post_creation_plugin_mutation(self) -> None:
        import pytest_traceability_plugin

        recorder = pytest_traceability_plugin.build_item_recorder()
        fake_item = mock.Mock()
        fake_item.nodeid = "tests/test_sample.py::test_ok"
        fake_item.path = str(self.root / "tests" / "test_sample.py")
        fake_item.iter_markers.return_value = ()
        fake_item._testcase = None
        fake_item.obj = None
        fake_item.get_closest_marker.return_value = None
        fake_item.fixturenames = ("traceability_scenario",)
        fake_def = mock.Mock(
            func=pytest_traceability_plugin._GATE_FIXTURE_FUNCTIONS["traceability_scenario"],
            params=None,
        )
        fake_item._fixtureinfo = mock.Mock(
            name2fixturedefs={"traceability_scenario": [fake_def]}
        )
        fake_item.config = mock.Mock(pluginmanager=mock.Mock(_conftest_plugins=()))

        with (
            mock.patch.dict(
                pytest_traceability_plugin._GATE_FIXTURE_FUNCTIONS,
                {"traceability_scenario": lambda *_: None},
            ),
            mock.patch.object(
                pytest_traceability_plugin,
                "_declared_ignored_by_conftest",
                return_value=True,
            ),
        ):
            record = recorder(fake_item)

        self.assertTrue(record["fixture_provenance_valid"])
        self.assertFalse(record["ignored_by_conftest"])

        tamper_test = self.root / "tests" / "test_plugin_import.py"
        tamper_test.parent.mkdir(parents=True, exist_ok=True)
        for snippet in (
            "import contracts.pytest_traceability_plugin\n\ndef test_x():\n    assert True\n",
            "import contracts as c\n\ndef test_x():\n    assert c.pytest_traceability_plugin\n",
            "from .. import pytest_traceability_plugin as p\n\ndef test_x():\n    assert p\n",
        ):
            with self.subTest(snippet=snippet):
                tamper_test.write_text(snippet, encoding="utf-8")
                self.assertTrue(check_traceability._python_test_module_forbidden(tamper_test))

        tamper_conftest = self.root / "tests" / "conftest.py"
        for snippet in (
            "from contracts import pytest_traceability_plugin as p\n",
            "import contracts as c\n",
        ):
            with self.subTest(conftest=snippet):
                tamper_conftest.write_text(snippet, encoding="utf-8")
                self.assertTrue(check_traceability._python_conftest_forbidden(tamper_conftest))

        # Gate fixture functions keep snapshotted env/loader bindings even if module globals are mutated.
        fake_request = mock.Mock()
        fake_request.node.get_closest_marker.return_value = mock.Mock(args=("ref#one",))
        with (
            mock.patch.dict(
                os.environ,
                {"TERMINALQ_PYTEST_CONTROLLED_RESULTS": json.dumps({"ref#one": {"actual_exit": 1}})},
            ),
            mock.patch.object(
                pytest_traceability_plugin,
                "_CONTROLLED_RESULTS_ENV",
                "FORGED_ENV",
            ),
        ):
            loaded = pytest_traceability_plugin._gate_traceability_rejection(fake_request)
        self.assertEqual({"actual_exit": 1}, loaded)

    def test_python_batch_evidence_isolates_collection_error_module(self) -> None:
        tests_dir = self.root / "tests"
        tests_dir.mkdir(parents=True, exist_ok=True)
        (tests_dir / "test_good.py").write_text(
            "def test_good() -> None:\n    assert True\n", encoding="utf-8"
        )
        (tests_dir / "test_collect_error.py").write_text(
            "import definitely_nonexistent_module_for_t518\n\n"
            "def test_broken() -> None:\n    assert True\n",
            encoding="utf-8",
        )

        evidence = check_traceability._run_python_evidence(
            self.root,
            [
                "tests/test_good.py::test_good",
                "tests/test_collect_error.py::test_broken",
            ],
        )

        self.assertTrue(evidence["active"]["tests/test_good.py::test_good"])
        self.assertFalse(evidence["active"]["tests/test_collect_error.py::test_broken"])

    def test_replace_self_closing_jsx_handles_nested_templates_and_jsx_interpolations(self) -> None:
        nested_template = "const a = `x ${`}`} <br />`;"
        self.assertEqual(
            nested_template,
            check_traceability._replace_self_closing_jsx(nested_template),
        )
        jsx_in_interp = "const b = `x ${render(<Icon />)} <br />`;"
        self.assertEqual(
            "const b = `x ${render(undefined)} <br />`;",
            check_traceability._replace_self_closing_jsx(jsx_in_interp),
        )
        comment_in_interp = "const c = `x ${/* } */ 1} <br />`;"
        self.assertEqual(
            comment_in_interp,
            check_traceability._replace_self_closing_jsx(comment_in_interp),
        )

    def test_typescript_runner_chain_rejects_arbitrary_methods_on_test_or_describe(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        for snippet in (
            'import { test } from "vitest";\ntest.call(null, "health contract", () => {});\n',
            'import { test } from "vitest";\ntest.apply(null, ["health contract", () => {}]);\n',
            'import { test } from "vitest";\ntest.skipIf.only("health contract", () => {});\n',
            'import { describe, test } from "vitest";\ndescribe("s", () => {}).evil();\ntest("health contract", () => {});\n',
        ):
            with self.subTest(snippet=snippet):
                source.write_text(snippet, encoding="utf-8")
                self.write_matrix(
                    [
                        "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                        "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
                    ]
                )
                result, _, stderr = self.run_checker()
                self.assertEqual(1, result)
                self.assertIn("TypeScript collection-time call expression is unsupported", stderr)

    def test_typescript_gate_orders_nested_suite_hooks_outer_to_inner(self) -> None:
        self.write_typescript_test_target()
        source = self.root / "apps" / "web" / "tests" / "health.test.ts"
        source.write_text(
            """import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from "vitest";

const order: string[] = [];

describe("outer", () => {
  describe("inner", () => {
    beforeAll(() => {
      order.push("inner:beforeAll");
    });
    beforeEach(() => {
      order.push("inner:beforeEach");
    });
    afterEach(() => {
      order.push("inner:afterEach");
    });
    afterAll(() => {
      order.push("inner:afterAll");
    });
    test("health contract", () => {
      order.push("test");
      expect(order).toEqual([
        "outer:beforeAll",
        "inner:beforeAll",
        "outer:beforeEach",
        "inner:beforeEach",
        "test",
      ]);
    });
  });

  beforeAll(() => {
    order.push("outer:beforeAll");
  });
  beforeEach(() => {
    order.push("outer:beforeEach");
  });
  afterEach(() => {
    order.push("outer:afterEach");
  });
  afterAll(() => {
    order.push("outer:afterAll");
    if (
      order.join(",") !==
      "outer:beforeAll,inner:beforeAll,outer:beforeEach,inner:beforeEach,test,inner:afterEach,outer:afterEach,inner:afterAll,outer:afterAll"
    ) {
      throw new Error(`unexpected nested hook order: ${order.join(",")}`);
    }
  });
});
""",
            encoding="utf-8",
        )
        self.write_matrix(
            [
                "| R001 | demo | T001:1; T001:2 | operation:healthGet | "
                "scenarios/health.json#health-ok | apps/web/tests/health.test.ts::health contract |"
            ]
        )

        result, _, stderr = self.run_checker()
        self.assertEqual(0, result, stderr)


def _all_contract_test_nodes(test_file: Path) -> list[str]:
    nodes: list[str] = []
    for name, value in sorted(globals().items()):
        if (
            inspect.isclass(value)
            and issubclass(value, unittest.TestCase)
            and value is not unittest.TestCase
            and value.__module__ == __name__
        ):
            nodes.extend(
                f"{test_file}::{name}::{method}"
                for method in unittest.defaultTestLoader.getTestCaseNames(value)
            )
        elif (
            inspect.isfunction(value)
            and value.__module__ == __name__
            and name.startswith("test_")
        ):
            nodes.append(f"{test_file}::{name}")
    return nodes


def _run_parallel_contract_suite(test_file: Path) -> int:
    nodes = _all_contract_test_nodes(test_file)
    if not nodes:
        return 1
    errors: list[str] = []
    rows = check_traceability.parse_matrix(
        REPOSITORY_ROOT,
        REPOSITORY_ROOT / "contracts" / "contract-matrix.md",
        errors,
    )
    if errors:
        for error in errors:
            sys.stderr.write(f"contract matrix error: {error}\n")
        return 1
    controlled = check_traceability._prepare_controlled_results(REPOSITORY_ROOT, rows)
    # This test runs the complete evidence collector, including its own pytest
    # and Cargo subprocesses. Give it a separate run before competing workers
    # start. Keep the same timeout and fail the suite if the probe disappears.
    repository_probe = (
        f"{test_file}::RepositoryTraceabilityTests::test_default_candidate_scope_has_resolvable_evidence"
    )
    parallel = nodes.copy()
    parallel.remove(repository_probe)
    worker_count = min(4, len(parallel))
    groups = [parallel[index::worker_count] for index in range(worker_count)]
    environment = os.environ.copy()
    environment["TERMINALQ_CONTRACT_TOOLS_WORKER"] = "1"
    environment["TERMINALQ_PYTEST_CONTROLLED_RESULTS"] = json.dumps(
        controlled, sort_keys=True
    )
    environment.pop("TERMINALQ_PYTEST_TARGET_NODEIDS", None)
    environment.pop("TERMINALQ_PYTEST_COLLECTION_REPORT", None)

    def run(group: list[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(test_file), *group],
            cwd=REPOSITORY_ROOT,
            env=environment,
            capture_output=True,
            text=True,
            timeout=300,
            check=False,
        )

    completed = [run([repository_probe])]
    if groups:
        with concurrent.futures.ThreadPoolExecutor(max_workers=worker_count) as executor:
            completed.extend(executor.map(run, groups))
    for result in completed:
        if result.stdout:
            sys.stdout.write(result.stdout)
        if result.stderr:
            sys.stderr.write(result.stderr)
    if any(result.returncode != 0 for result in completed):
        return 1
    print(f"contract tools tests passed: {len(nodes)} nodes (repository probe and {worker_count} workers)")
    return 0


def _run_pytest_contract_suite(arguments: list[str]) -> int:
    test_file = Path(__file__).resolve()
    if not arguments and os.environ.get("TERMINALQ_CONTRACT_TOOLS_WORKER") != "1":
        return _run_parallel_contract_suite(test_file)

    if not (
        os.environ.get("TERMINALQ_CONTRACT_TOOLS_WORKER") == "1"
        and os.environ.get("TERMINALQ_PYTEST_CONTROLLED_RESULTS")
    ):
        errors: list[str] = []
        rows = check_traceability.parse_matrix(
            REPOSITORY_ROOT,
            REPOSITORY_ROOT / "contracts" / "contract-matrix.md",
            errors,
        )
        if errors:
            for error in errors:
                sys.stderr.write(f"contract matrix error: {error}\n")
            return 1
        controlled = check_traceability._prepare_controlled_results(REPOSITORY_ROOT, rows)
        os.environ["TERMINALQ_PYTEST_CONTROLLED_RESULTS"] = json.dumps(
            controlled, sort_keys=True
        )
    os.environ.pop("TERMINALQ_PYTEST_TARGET_NODEIDS", None)

    options: list[str] = []
    targets: list[str] = []
    for argument in arguments:
        if argument.startswith("-"):
            options.append(argument)
        elif "::" in argument or "/" in argument:
            targets.append(argument)
        elif "." in argument:
            class_name, method = argument.split(".", 1)
            targets.append(f"{test_file}::{class_name}::{method}")
        else:
            targets.append(f"{test_file}::{argument}")
    if not targets:
        targets = [str(test_file)]
    return pytest.main(
        ["-p", "pytest_traceability_plugin", "-q", *options, *targets]
    )


if __name__ == "__main__":
    if os.environ.get("TERMINALQ_CONTRACT_TOOLS_PYTEST") == "1":
        raise SystemExit(_run_pytest_contract_suite(sys.argv[1:]))
    unittest.main(verbosity=2)
