#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["pyyaml>=6.0"]
# ///
"""Validate requirement-to-contract traceability.

The canonical matrix is ``contracts/contract-matrix.md`` and contains one
Markdown table with these columns:

``Requirement | PRD | Acceptance criterion | Contract reference |
Fixture scenario | Executable test``

References are deliberately explicit and machine-resolvable:

* requirements use ``R001`` with a PRD filename stem such as
  ``terminalq-05-qualification``;
* acceptance criteria use ``T518:1`` (one-based criterion number), must
  belong to a task under the requirement's owning feature, and every criterion
  in a shipping PRD must appear at least once;
* contract references use ``operation:<operationId>``, ``event:<event-name>``
  or ``invariant:<relative-doc-path>#<heading-anchor>``;
* fixture references use a repository-relative path and may add a fragment
  naming a JSON/YAML ``id``, ``scenario_id`` or ``name``;
* tests use a Python test file ``::`` selector that resolves to a discovered
  function/class method, or a non-symlink executable ``./scripts/...`` file
  with a shebang.

Multiple references in a cell are separated by ``;`` or ``<br>``. The checker
returns every discrepancy so CI can report all unresolved links in one run.
"""

from __future__ import annotations

import argparse
import ast
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

try:
    import yaml
except ImportError as exc:  # pragma: no cover - environment guard
    sys.stderr.write(
        "traceability dependency is missing: "
        f"{exc}\nRun through scripts/check-traceability so uv resolves it.\n"
    )
    raise SystemExit(2) from exc

REQUIRED_COLUMNS = (
    "requirement",
    "prd",
    "acceptance criterion",
    "contract reference",
    "fixture scenario",
    "executable test",
)
HTTP_METHODS = {"get", "put", "post", "delete", "patch", "head", "options", "trace"}
REFERENCE_SPLIT = re.compile(r"\s*(?:;|<br\s*/?>)\s*", re.IGNORECASE)
REQUIREMENT_PATTERN = re.compile(r"^\s*-\s+(R[0-9]+):\s+(.+?)\s*$")
FEATURE_PATTERN = re.compile(r"^###\s+(F[0-9]+):\s+(.+?)\s*$")
FEATURE_REQUIREMENTS_PATTERN = re.compile(r"^\*\*Requirements:\*\*\s*(.*?)\s*$", re.IGNORECASE)
TASK_PATTERN = re.compile(r"^###\s+(T[0-9]+):\s+(.+?)\s*$")
TASK_FEATURE_PATTERN = re.compile(r"^\*\*Feature:\*\*\s*(F[0-9]+)\s*$", re.IGNORECASE)
CRITERION_PATTERN = re.compile(r"^\s*-\s+(.+?)\s*$")
ACCEPTANCE_REFERENCE_PATTERN = re.compile(r"^(T[0-9]+):([1-9][0-9]*)$")


def _error(errors: list[str], message: str) -> None:
    errors.append(message)


def _normalize_column(value: str) -> str:
    return " ".join(re.sub(r"[^a-z0-9]+", " ", value.lower()).split())


def _split_table_row(line: str) -> list[str]:
    stripped = line.strip()
    if not stripped.startswith("|"):
        return []
    if stripped.endswith("|"):
        stripped = stripped[1:-1]
    else:
        stripped = stripped[1:]
    cells = re.split(r"(?<!\\)\|", stripped)
    return [cell.replace(r"\|", "|").strip() for cell in cells]


def _is_separator_row(cells: list[str]) -> bool:
    return bool(cells) and all(re.fullmatch(r":?-{3,}:?", cell.replace(" ", "")) for cell in cells)


def parse_matrix(path: Path, errors: list[str]) -> list[dict[str, str]]:
    if not path.is_file():
        _error(errors, f"missing required traceability matrix: {path}")
        return []
    lines = path.read_text(encoding="utf-8").splitlines()
    expected = list(REQUIRED_COLUMNS)
    for index, line in enumerate(lines):
        cells = _split_table_row(line)
        if [_normalize_column(cell) for cell in cells] != expected:
            continue
        if index + 1 >= len(lines) or not _is_separator_row(_split_table_row(lines[index + 1])):
            _error(errors, f"{path.name}:{index + 1}: traceability table lacks a Markdown separator row")
            return []
        rows: list[dict[str, str]] = []
        for line_number, row_line in enumerate(lines[index + 2 :], start=index + 3):
            if not row_line.strip().startswith("|"):
                break
            row_cells = _split_table_row(row_line)
            if _is_separator_row(row_cells):
                continue
            if len(row_cells) != len(REQUIRED_COLUMNS):
                _error(
                    errors,
                    f"{path.name}:{line_number}: expected {len(REQUIRED_COLUMNS)} cells, "
                    f"found {len(row_cells)}",
                )
                continue
            row = dict(zip(REQUIRED_COLUMNS, row_cells, strict=True))
            row["_line"] = str(line_number)
            rows.append(row)
        return rows
    _error(
        errors,
        f"{path.name}: missing traceability table with columns: {', '.join(REQUIRED_COLUMNS)}",
    )
    return []


def parse_prds(
    root: Path, errors: list[str]
) -> tuple[
    dict[str, set[str]],
    dict[str, dict[str, list[str]]],
    dict[str, dict[str, str]],
    dict[str, dict[str, str]],
]:
    prd_dir = root / "prds"
    requirements: dict[str, set[str]] = {}
    criteria: dict[str, dict[str, list[str]]] = {}
    requirement_features: dict[str, dict[str, str]] = {}
    task_features: dict[str, dict[str, str]] = {}
    if not prd_dir.is_dir():
        _error(errors, f"missing PRD directory: {prd_dir}")
        return requirements, criteria, requirement_features, task_features

    for path in sorted(prd_dir.glob("*.md")):
        prd = path.stem
        prd_requirements: set[str] = set()
        declared_features: set[str] = set()
        feature_requirements: dict[str, set[str]] = {}
        prd_task_features: dict[str, str] = {}
        task_criteria: dict[str, list[str]] = {}
        current_feature: str | None = None
        current_task: str | None = None
        reading_criteria = False
        for line_number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
            requirement_match = REQUIREMENT_PATTERN.match(line)
            if requirement_match:
                requirement = requirement_match.group(1)
                if requirement in prd_requirements:
                    _error(errors, f"prds/{path.name}:{line_number}: duplicate requirement {requirement}")
                prd_requirements.add(requirement)

            feature_match = FEATURE_PATTERN.match(line)
            if feature_match:
                current_feature = feature_match.group(1)
                declared_features.add(current_feature)
                feature_requirements.setdefault(current_feature, set())
                current_task = None
                reading_criteria = False
                continue
            task_match = TASK_PATTERN.match(line)
            if task_match:
                current_task = task_match.group(1)
                task_criteria.setdefault(current_task, [])
                current_feature = None
                reading_criteria = False
                continue
            feature_requirements_match = FEATURE_REQUIREMENTS_PATTERN.match(line)
            if feature_requirements_match and current_feature is not None:
                feature_requirements[current_feature].update(
                    re.findall(r"R[0-9]+", feature_requirements_match.group(1))
                )
                continue
            task_feature_match = TASK_FEATURE_PATTERN.match(line)
            if task_feature_match and current_task is not None:
                prd_task_features[current_task] = task_feature_match.group(1)
                continue
            normalized = line.strip().lower()
            if normalized == "**acceptance criteria:**":
                if current_task is None:
                    _error(errors, f"prds/{path.name}:{line_number}: acceptance criteria have no owning task")
                else:
                    reading_criteria = True
                continue
            if reading_criteria and (line.startswith("### ") or (normalized.startswith("**") and normalized.endswith(":**"))):
                reading_criteria = False
            if reading_criteria and current_task is not None:
                criterion_match = CRITERION_PATTERN.match(line)
                if criterion_match:
                    task_criteria[current_task].append(criterion_match.group(1))

        if not declared_features and not task_criteria:
            continue

        prd_requirement_features: dict[str, str] = {}
        for feature, owned_requirements in feature_requirements.items():
            for requirement in sorted(owned_requirements):
                if requirement not in prd_requirements:
                    _error(errors, f"prds/{path.name}: feature {feature} references unknown requirement {requirement}")
                    continue
                previous_owner = prd_requirement_features.get(requirement)
                if previous_owner is not None and previous_owner != feature:
                    _error(
                        errors,
                        f"prds/{path.name}: requirement {requirement} is owned by both "
                        f"{previous_owner} and {feature}",
                    )
                    continue
                prd_requirement_features[requirement] = feature
        for requirement in sorted(prd_requirements - set(prd_requirement_features)):
            _error(errors, f"prds/{path.name}: requirement {requirement} has no owning feature")
        for task in sorted(task_criteria):
            feature = prd_task_features.get(task)
            if feature is None:
                _error(errors, f"prds/{path.name}: task {task} has no owning feature")
            elif feature not in declared_features:
                _error(errors, f"prds/{path.name}: task {task} references unknown feature {feature}")

        requirements[prd] = prd_requirements
        criteria[prd] = task_criteria
        requirement_features[prd] = prd_requirement_features
        task_features[prd] = prd_task_features
    if not requirements:
        _error(errors, "prds/: no shipping PRDs with declared feature and task ownership were found")
    return requirements, criteria, requirement_features, task_features


def _load_yaml(path: Path, label: str, errors: list[str]) -> dict[str, Any]:
    if not path.is_file():
        _error(errors, f"missing required contract artifact: {path}")
        return {}
    try:
        value = yaml.safe_load(path.read_text(encoding="utf-8"))
    except yaml.YAMLError as exc:
        message = " ".join(str(exc).split())[:300]
        _error(errors, f"{label}: invalid YAML: {message}")
        return {}
    if not isinstance(value, dict):
        _error(errors, f"{label}: document root must be a mapping")
        return {}
    return value


def load_contract_references(root: Path, errors: list[str]) -> tuple[set[str], set[str]]:
    openapi = _load_yaml(root / "contracts" / "openapi.yaml", "openapi.yaml", errors)
    events_doc = _load_yaml(root / "contracts" / "events.yaml", "events.yaml", errors)
    operations: set[str] = set()
    paths = openapi.get("paths")
    if isinstance(paths, dict):
        for path_item in paths.values():
            if not isinstance(path_item, dict):
                continue
            for method, operation in path_item.items():
                if method not in HTTP_METHODS or not isinstance(operation, dict):
                    continue
                operation_id = operation.get("operationId")
                if isinstance(operation_id, str) and operation_id:
                    operations.add(operation_id)
    events: set[str] = set()
    entries = events_doc.get("events")
    if isinstance(entries, list):
        for entry in entries:
            name = entry.get("name") if isinstance(entry, dict) else None
            if isinstance(name, str) and name:
                events.add(name)
    return operations, events


def _split_references(value: str) -> list[str]:
    return [part.strip() for part in REFERENCE_SPLIT.split(value) if part.strip()]


def _inside_root(root: Path, reference: str, label: str, errors: list[str]) -> Path | None:
    path_text = reference.split("#", 1)[0].split("::", 1)[0]
    path_text = path_text[2:] if path_text.startswith("./") else path_text
    candidate = root / path_text
    try:
        resolved = candidate.resolve()
        resolved.relative_to(root.resolve())
    except (OSError, ValueError):
        _error(errors, f"{label}: reference escapes repository root: {reference}")
        return None
    return resolved


def _heading_anchors(text: str) -> set[str]:
    anchors: set[str] = set()
    counts: dict[str, int] = {}
    for line in text.splitlines():
        match = re.match(r"^#{1,6}\s+(.+?)\s*#*\s*$", line)
        if not match:
            continue
        heading = match.group(1).strip().lower()
        anchor = re.sub(r"[^\w\- ]", "", heading, flags=re.UNICODE).replace(" ", "-")
        anchor = re.sub(r"-+", "-", anchor).strip("-")
        occurrence = counts.get(anchor, 0)
        counts[anchor] = occurrence + 1
        anchors.add(anchor if occurrence == 0 else f"{anchor}-{occurrence}")
    return anchors


def _fixture_ids(path: Path, errors: list[str], reference: str) -> set[str]:
    if path.suffix.lower() not in {".json", ".yaml", ".yml"}:
        return set()
    try:
        if path.suffix.lower() == ".json":
            document = json.loads(path.read_text(encoding="utf-8"))
        else:
            document = yaml.safe_load(path.read_text(encoding="utf-8"))
    except (ValueError, yaml.YAMLError) as exc:
        _error(errors, f"fixture {reference}: cannot resolve fragment because the fixture is invalid: {exc}")
        return set()
    identifiers: set[str] = set()

    def walk(value: Any) -> None:
        if isinstance(value, dict):
            for key, child in value.items():
                if key in {"id", "scenario_id", "name"} and isinstance(child, str):
                    identifiers.add(child)
                walk(child)
        elif isinstance(value, list):
            for child in value:
                walk(child)

    walk(document)
    return identifiers


def _validate_fixture(root: Path, reference: str, errors: list[str], row_label: str) -> None:
    path = _inside_root(root, reference, f"{row_label} fixture", errors)
    if path is None:
        return
    if not path.is_file():
        _error(errors, f"{row_label}: unresolved fixture scenario {reference}")
        return
    if "#" not in reference:
        return
    fragment = reference.split("#", 1)[1]
    if not fragment:
        _error(errors, f"{row_label}: fixture scenario has an empty fragment: {reference}")
        return
    if path.suffix.lower() == ".md":
        resolved = fragment in _heading_anchors(path.read_text(encoding="utf-8"))
    else:
        resolved = fragment in _fixture_ids(path, errors, reference)
    if not resolved:
        _error(errors, f"{row_label}: unresolved fixture scenario {reference}")


def _python_test_selector_exists(path: Path, selectors: list[str]) -> bool:
    if path.suffix != ".py" or not (path.name.startswith("test_") or path.name.endswith("_test.py")):
        return False
    try:
        module = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except (OSError, SyntaxError, UnicodeError):
        return False
    selectors = [selector.split("[", 1)[0] for selector in selectors]
    if len(selectors) == 1:
        function = selectors[0]
        return function.startswith("test_") and any(
            isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == function
            for node in module.body
        )
    if len(selectors) != 2:
        return False
    class_name, method = selectors
    if not method.startswith("test_"):
        return False
    for node in module.body:
        if not isinstance(node, ast.ClassDef) or node.name != class_name:
            continue
        is_test_class = class_name.startswith("Test") or any(
            (isinstance(base, ast.Name) and base.id == "TestCase")
            or (isinstance(base, ast.Attribute) and base.attr == "TestCase")
            for base in node.bases
        )
        return is_test_class and any(
            isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) and child.name == method
            for child in node.body
        )
    return False


def _validate_test(root: Path, reference: str, errors: list[str], row_label: str) -> None:
    path = _inside_root(root, reference, f"{row_label} test", errors)
    if path is None:
        return
    if not path.is_file():
        _error(errors, f"{row_label}: unresolved executable test {reference}")
        return
    if "::" in reference:
        selectors = reference.split("::")[1:]
        relative_parts = Path(reference.split("::", 1)[0]).parts
        if "tests" not in relative_parts or not _python_test_selector_exists(path, selectors):
            _error(errors, f"{row_label}: unresolved executable test {reference}")
    elif reference.startswith("./scripts/"):
        source_path = root / reference[2:]
        try:
            first_line = path.read_text(encoding="utf-8").splitlines()[0]
        except (IndexError, OSError, UnicodeError):
            first_line = ""
        if source_path.is_symlink() or not os.access(path, os.X_OK) or not first_line.startswith("#!"):
            _error(errors, f"{row_label}: unresolved executable test {reference}")
    else:
        _error(errors, f"{row_label}: unresolved executable test {reference}")


def _validate_invariant(root: Path, reference: str, errors: list[str], row_label: str) -> None:
    value = reference.removeprefix("invariant:")
    if "#" not in value or not value.split("#", 1)[1]:
        _error(errors, f"{row_label}: documented invariant must include a heading anchor: {reference}")
        return
    path = _inside_root(root, value, f"{row_label} invariant", errors)
    if path is None:
        return
    if not path.is_file():
        _error(errors, f"{row_label}: unresolved documented invariant {reference}")
        return
    anchor = value.split("#", 1)[1]
    if anchor not in _heading_anchors(path.read_text(encoding="utf-8")):
        _error(errors, f"{row_label}: unresolved documented invariant {reference}")


def check_traceability(root: Path, matrix: Path | None = None) -> tuple[list[str], dict[str, int]]:
    """Return all traceability discrepancies and a compact validation summary."""
    root = root.resolve()
    errors: list[str] = []
    matrix_path = matrix or root / "contracts" / "contract-matrix.md"
    if not matrix_path.is_absolute():
        matrix_path = root / matrix_path
    rows = parse_matrix(matrix_path, errors)
    requirements, criteria, requirement_features, task_features = parse_prds(root, errors)
    operations, events = load_contract_references(root, errors)
    covered: set[tuple[str, str]] = set()
    covered_criteria: set[tuple[str, str, int]] = set()

    for row in rows:
        line = row["_line"]
        row_label = f"{matrix_path.name}:{line}"
        prd_value = row["prd"].removeprefix("PRD-")
        requirement = row["requirement"]
        qualified_requirement = f"{prd_value}:{requirement}"
        if prd_value not in requirements:
            _error(errors, f"{row_label}: unresolved PRD {row['prd']!r} for {qualified_requirement}")
        elif requirement not in requirements[prd_value]:
            _error(errors, f"{row_label}: unresolved requirement {qualified_requirement}")
        else:
            covered.add((prd_value, requirement))

        acceptance_refs = _split_references(row["acceptance criterion"])
        if not acceptance_refs:
            _error(errors, f"{row_label}: {qualified_requirement} lacks an acceptance criterion mapping")
        for reference in acceptance_refs:
            match = ACCEPTANCE_REFERENCE_PATTERN.fullmatch(reference)
            if match is None:
                _error(errors, f"{row_label}: invalid acceptance criterion reference {prd_value}:{reference}")
                continue
            task, raw_index = match.groups()
            criterion_index = int(raw_index)
            available = criteria.get(prd_value, {}).get(task, [])
            if criterion_index > len(available):
                _error(errors, f"{row_label}: unresolved acceptance criterion {prd_value}:{reference}")
                continue
            requirement_feature = requirement_features.get(prd_value, {}).get(requirement)
            task_feature = task_features.get(prd_value, {}).get(task)
            if requirement_feature is not None and task_feature == requirement_feature:
                covered_criteria.add((prd_value, task, criterion_index))
            elif requirement_feature is not None and task_feature is not None:
                _error(
                    errors,
                    f"{row_label}: {qualified_requirement} is owned by {requirement_feature}, but "
                    f"{prd_value}:{task} belongs to {task_feature}",
                )

        contract_refs = _split_references(row["contract reference"])
        if not contract_refs:
            _error(errors, f"{row_label}: {qualified_requirement} lacks a contract reference mapping")
        for reference in contract_refs:
            if reference.startswith("operation:"):
                if reference.removeprefix("operation:") not in operations:
                    _error(errors, f"{row_label}: unresolved contract reference {reference}")
            elif reference.startswith("event:"):
                if reference.removeprefix("event:") not in events:
                    _error(errors, f"{row_label}: unresolved contract reference {reference}")
            elif reference.startswith("invariant:"):
                _validate_invariant(root, reference, errors, row_label)
            else:
                _error(
                    errors,
                    f"{row_label}: contract reference {reference!r} must use operation:, event: or invariant:",
                )

        fixture_refs = _split_references(row["fixture scenario"])
        if not fixture_refs:
            _error(errors, f"{row_label}: {qualified_requirement} lacks a fixture scenario mapping")
        for reference in fixture_refs:
            _validate_fixture(root, reference, errors, row_label)

        test_refs = _split_references(row["executable test"])
        if not test_refs:
            _error(errors, f"{row_label}: {qualified_requirement} lacks an executable test mapping")
        for reference in test_refs:
            _validate_test(root, reference, errors, row_label)

    for prd, prd_requirements in sorted(requirements.items()):
        for requirement in sorted(prd_requirements):
            if (prd, requirement) not in covered:
                _error(errors, f"shipping requirement {prd}:{requirement} is missing from contract-matrix.md")
    for prd, prd_tasks in sorted(criteria.items()):
        for task, task_criteria in sorted(prd_tasks.items()):
            for criterion_index in range(1, len(task_criteria) + 1):
                if (prd, task, criterion_index) not in covered_criteria:
                    _error(
                        errors,
                        f"shipping acceptance criterion {prd}:{task}:{criterion_index} "
                        "is missing from contract-matrix.md",
                    )

    summary = {
        "requirements": sum(len(values) for values in requirements.values()),
        "criteria": sum(
            len(task_criteria)
            for prd_tasks in criteria.values()
            for task_criteria in prd_tasks.values()
        ),
        "rows": len(rows),
        "operations": len(operations),
        "events": len(events),
    }
    return errors, summary


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate TerminalQ contract traceability.")
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root containing contracts/ and prds/.",
    )
    parser.add_argument(
        "--matrix",
        type=Path,
        help="Matrix path, absolute or relative to --root (default: contracts/contract-matrix.md).",
    )
    args = parser.parse_args(argv)
    errors, summary = check_traceability(args.root, args.matrix)
    if errors:
        for error in errors:
            sys.stderr.write(f"traceability error: {error}\n")
        sys.stderr.write(f"traceability invalid: {len(errors)} discrepancy(ies)\n")
        return 1
    print(
        "traceability valid: "
        f"requirements={summary['requirements']} criteria={summary['criteria']} rows={summary['rows']} "
        f"operations={summary['operations']} events={summary['events']}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
