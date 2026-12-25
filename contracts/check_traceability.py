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
"""Validate candidate-scoped requirement-to-contract traceability.

The canonical matrix is ``contracts/contract-matrix.md`` and the release
candidate scope is ``contracts/traceability-scope.yaml``. The scope document
has this machine-readable shape::

    version: 1
    candidate: terminalq-v1
    scope:
      - prd: terminalq-05-qualification
        tasks: [T518]

Only explicitly scoped tasks are shipping. Every acceptance criterion and the
explicit ``**Requirements:**`` obligations of each scoped task are expanded
from its owning PRD. Those task obligations must also belong to the task's
feature. Planned, draft, and other out-of-scope tasks remain valid PRD content
but are not required in this candidate's matrix.

The matrix contains one Markdown table with these columns:

``Requirement | PRD | Acceptance criterion | Contract reference |
Fixture scenario | Executable test``

References are deliberately explicit and machine-resolvable:

* requirements use ``R001`` with a PRD filename stem such as
  ``terminalq-05-qualification``;
* acceptance criteria use ``T518:1`` (one-based criterion number) and must
  belong to a task under the requirement's owning feature;
* contract references use ``operation:<operationId>``, ``event:<event-name>``
  or ``invariant:<relative-doc-path>#<heading-anchor>``;
* fixture references use a repository-relative path and may add a fragment
  naming a JSON/YAML ``id``, ``scenario_id`` or ``name``;
* executable evidence resolves to a Python, Rust, or TypeScript test selector,
  an exact Cargo integration-test target, or an exact npm test-file target.
  Generic script wrappers and whole-workspace test commands are not evidence.

Multiple references in a cell are separated by ``;`` or ``<br>``. The checker
returns every discrepancy so CI can report all unresolved links in one run.
"""

from __future__ import annotations

import argparse
import ast
import contextlib
import hashlib
import io
import json
import os
import platform
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import tomllib
from contextvars import ContextVar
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

try:
    from . import validate as contract_validate
except ImportError:  # direct script/import from contracts/
    import validate as contract_validate


class UniqueKeySafeLoader(yaml.SafeLoader):
    """Safe YAML loader that refuses duplicate mapping keys at every depth."""

    def construct_mapping(self, node: yaml.nodes.MappingNode, deep: bool = False) -> dict[Any, Any]:
        self.flatten_mapping(node)
        mapping: dict[Any, Any] = {}
        for key_node, value_node in node.value:
            key = self.construct_object(key_node, deep=deep)
            try:
                duplicate = key in mapping
            except TypeError as exc:
                raise yaml.constructor.ConstructorError(
                    "while constructing a mapping",
                    node.start_mark,
                    "found an unhashable mapping key",
                    key_node.start_mark,
                ) from exc
            if duplicate:
                raise yaml.constructor.ConstructorError(
                    "while constructing a mapping",
                    node.start_mark,
                    f"duplicate mapping key {key!r}",
                    key_node.start_mark,
                )
            mapping[key] = self.construct_object(value_node, deep=deep)
        return mapping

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
PRD_SCOPE_PATTERN = re.compile(r"^[a-z0-9][a-z0-9-]*$")
CANDIDATE_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
TYPESCRIPT_SUFFIXES = {".js", ".jsx", ".ts", ".tsx"}

TaskScope = set[tuple[str, str]]
RequirementKey = tuple[str, str]
CriterionKey = tuple[str, str, int]

_ACTIVE_PYTEST_EVIDENCE: ContextVar[dict[str, Any] | None] = ContextVar(
    "terminalq_active_pytest_evidence", default=None
)
_CONTROLLED_PROTOCOL_DEPTH: ContextVar[int] = ContextVar(
    "terminalq_controlled_protocol_depth", default=0
)
_RUNNER_EXECUTION_CACHE: ContextVar[dict[tuple[str, str], Any] | None] = ContextVar(
    "terminalq_runner_execution_cache", default=None
)


def _error(errors: list[str], message: str) -> None:
    errors.append(message)


def _contained_regular_file(
    root: Path,
    candidate: Path,
    label: str,
    errors: list[str] | None = None,
) -> Path | None:
    root_path = Path(os.path.abspath(root))
    candidate_input = Path(candidate)
    if ".." in candidate_input.parts:
        if errors is not None:
            _error(errors, f"{label}: parent traversal path components are forbidden")
        return None
    candidate_path = Path(os.path.abspath(candidate_input))
    try:
        relative = candidate_path.relative_to(root_path)
    except ValueError:
        if errors is not None:
            _error(errors, f"{label}: path escapes repository root")
        return None
    if root_path.is_symlink():
        if errors is not None:
            _error(errors, f"{label}: repository root must not be a symbolic link")
        return None
    current = root_path
    for part in relative.parts:
        current /= part
        if current.is_symlink():
            if errors is not None:
                _error(errors, f"{label}: symbolic link path components are forbidden: {current}")
            return None
    if not candidate_path.exists():
        if errors is not None:
            _error(errors, f"{label}: missing required contract artifact")
        return None
    if not candidate_path.is_file():
        if errors is not None:
            _error(errors, f"{label}: must resolve to a contained regular file")
        return None
    return candidate_path


def _read_utf8(path: Path, label: str, errors: list[str]) -> str | None:
    """Read a traceability input without turning malformed files into crashes."""
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as exc:
        message = " ".join(str(exc).split())[:300]
        _error(errors, f"{label}: cannot read UTF-8 text: {message}")
        return None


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


def parse_matrix(root: Path, path: Path, errors: list[str]) -> list[dict[str, str]]:
    matrix_path = _contained_regular_file(root, path, path.name, errors)
    if matrix_path is None:
        return []
    matrix_text = _read_utf8(matrix_path, path.name, errors)
    if matrix_text is None:
        return []
    lines = matrix_text.splitlines()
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
    root: Path, scope: TaskScope, errors: list[str]
) -> tuple[
    dict[str, set[str]],
    dict[str, dict[str, list[str]]],
    dict[str, dict[str, str]],
    dict[str, dict[str, str]],
    dict[str, dict[str, set[str]]],
]:
    prd_dir = root / "prds"
    requirements: dict[str, set[str]] = {}
    criteria: dict[str, dict[str, list[str]]] = {}
    requirement_features: dict[str, dict[str, str]] = {}
    task_features: dict[str, dict[str, str]] = {}
    task_requirements: dict[str, dict[str, set[str]]] = {}
    if not prd_dir.is_dir():
        _error(errors, f"missing PRD directory: {prd_dir}")
        return requirements, criteria, requirement_features, task_features, task_requirements

    scoped_prds = sorted({prd for prd, _ in scope})
    for prd in scoped_prds:
        path = prd_dir / f"{prd}.md"
        source = _contained_regular_file(root, path, f"candidate scope PRD prds/{prd}.md", errors)
        if source is None:
            continue
        prd_requirements: set[str] = set()
        declared_features: set[str] = set()
        feature_requirements: dict[str, set[str]] = {}
        prd_task_features: dict[str, str] = {}
        prd_task_requirements: dict[str, set[str]] = {}
        task_criteria: dict[str, list[str]] = {}
        declared_tasks: set[str] = set()
        current_feature: str | None = None
        current_task: str | None = None
        reading_criteria = False
        prd_text = _read_utf8(source, f"candidate scope PRD prds/{prd}.md", errors)
        if prd_text is None:
            continue
        for line_number, line in enumerate(prd_text.splitlines(), start=1):
            requirement_match = REQUIREMENT_PATTERN.match(line)
            if requirement_match:
                requirement = requirement_match.group(1)
                if requirement in prd_requirements:
                    _error(errors, f"prds/{path.name}:{line_number}: duplicate requirement {requirement}")
                prd_requirements.add(requirement)

            feature_match = FEATURE_PATTERN.match(line)
            if feature_match:
                feature = feature_match.group(1)
                if feature in declared_features:
                    _error(errors, f"prds/{path.name}:{line_number}: duplicate feature {feature}")
                    current_feature = None
                else:
                    declared_features.add(feature)
                    current_feature = feature
                    feature_requirements[feature] = set()
                current_task = None
                reading_criteria = False
                continue
            task_match = TASK_PATTERN.match(line)
            if task_match:
                task = task_match.group(1)
                if task in declared_tasks:
                    _error(errors, f"prds/{path.name}:{line_number}: duplicate task {task}")
                    current_task = None
                else:
                    declared_tasks.add(task)
                    current_task = task
                    task_criteria[task] = []
                    prd_task_requirements[task] = set()
                current_feature = None
                reading_criteria = False
                continue
            if re.match(r"^\s*#{1,6}\s+", line):
                # Any non-feature/task heading ends the current ownership scope.
                # Otherwise later metadata in an appendix can silently mutate the
                # previously declared feature or task.
                current_feature = None
                current_task = None
                reading_criteria = False
                continue
            requirements_match = FEATURE_REQUIREMENTS_PATTERN.match(line)
            if requirements_match and current_feature is not None:
                feature_requirements[current_feature].update(
                    re.findall(r"R[0-9]+", requirements_match.group(1))
                )
                continue
            if requirements_match and current_task is not None:
                prd_task_requirements[current_task].update(
                    re.findall(r"R[0-9]+", requirements_match.group(1))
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
            if reading_criteria and (
                re.match(r"^\s*#{1,6}\s+", line)
                or (normalized.startswith("**") and normalized.endswith(":**"))
            ):
                reading_criteria = False
            if reading_criteria and current_task is not None:
                criterion_match = CRITERION_PATTERN.match(line)
                if criterion_match:
                    task_criteria[current_task].append(criterion_match.group(1))

        scoped_tasks = {task for scope_prd, task in scope if scope_prd == prd}
        scoped_features = {
            feature
            for task in scoped_tasks
            if (feature := prd_task_features.get(task)) is not None
        }
        prd_requirement_features: dict[str, str] = {}
        for feature, owned_requirements in feature_requirements.items():
            for requirement in sorted(owned_requirements):
                if requirement not in prd_requirements:
                    if feature in scoped_features:
                        _error(
                            errors,
                            f"prds/{path.name}: feature {feature} references unknown requirement {requirement}",
                        )
                    continue
                previous_owner = prd_requirement_features.get(requirement)
                if previous_owner is not None and previous_owner != feature:
                    if previous_owner in scoped_features or feature in scoped_features:
                        _error(
                            errors,
                            f"prds/{path.name}: requirement {requirement} is owned by both "
                            f"{previous_owner} and {feature}",
                        )
                    continue
                prd_requirement_features[requirement] = feature
        for task in sorted(scoped_tasks & set(task_criteria)):
            feature = prd_task_features.get(task)
            if feature is None:
                _error(errors, f"prds/{path.name}: task {task} has no owning feature")
                continue
            if feature not in declared_features:
                _error(errors, f"prds/{path.name}: task {task} references unknown feature {feature}")
                continue
            obligations = prd_task_requirements.get(task, set())
            if not obligations:
                _error(errors, f"prds/{path.name}: scoped task {task} has no requirement obligations")
            for requirement in sorted(obligations):
                owner = prd_requirement_features.get(requirement)
                if requirement not in prd_requirements:
                    _error(errors, f"prds/{path.name}: task {task} references unknown requirement {requirement}")
                elif owner != feature:
                    owner_label = owner or "no feature"
                    _error(
                        errors,
                        f"prds/{path.name}: task {task} belongs to {feature}, but requirement "
                        f"{requirement} is owned by {owner_label}",
                    )

        requirements[prd] = prd_requirements
        criteria[prd] = task_criteria
        requirement_features[prd] = prd_requirement_features
        task_features[prd] = prd_task_features
        task_requirements[prd] = prd_task_requirements
    return requirements, criteria, requirement_features, task_features, task_requirements


def _load_yaml(root: Path, path: Path, label: str, errors: list[str]) -> dict[str, Any]:
    source = _contained_regular_file(root, path, label, errors)
    if source is None:
        return {}
    text = _read_utf8(source, label, errors)
    if text is None:
        return {}
    try:
        value = yaml.load(text, Loader=UniqueKeySafeLoader)
    except yaml.YAMLError as exc:
        message = " ".join(str(exc).split())[:300]
        _error(errors, f"{label}: invalid YAML: {message}")
        return {}
    if not isinstance(value, dict):
        _error(errors, f"{label}: document root must be a mapping")
        return {}
    return value


def load_candidate_scope(path: Path, root: Path, errors: list[str]) -> tuple[str, TaskScope]:
    """Load the explicit release-candidate task scope without inferring planned work."""
    before_load_errors = len(errors)
    document = _load_yaml(root, path, path.name, errors)
    if not document:
        if len(errors) == before_load_errors:
            _error(errors, f"{path.name}: must declare version, candidate, and scope")
        return "", set()
    expected_keys = {"version", "candidate", "scope"}
    if set(document) != expected_keys:
        _error(
            errors,
            f"{path.name}: expected exactly these top-level keys: {', '.join(sorted(expected_keys))}",
        )
    if type(document.get("version")) is not int or document.get("version") != 1:
        _error(errors, f"{path.name}: version must be integer 1")
    candidate = document.get("candidate")
    if not isinstance(candidate, str) or CANDIDATE_PATTERN.fullmatch(candidate) is None:
        _error(errors, f"{path.name}: candidate must be a non-empty machine identifier")
        candidate = ""
    entries = document.get("scope")
    if not isinstance(entries, list) or not entries:
        _error(errors, f"{path.name}: scope must be a non-empty list")
        return candidate, set()

    scope: TaskScope = set()
    entry_keys = {"prd", "tasks"}
    for index, entry in enumerate(entries, start=1):
        label = f"{path.name}:scope[{index}]"
        if not isinstance(entry, dict):
            _error(errors, f"{label}: entry must be a mapping")
            continue
        if set(entry) != entry_keys:
            _error(errors, f"{label}: expected exactly these keys: {', '.join(sorted(entry_keys))}")
        prd = entry.get("prd")
        raw_tasks = entry.get("tasks")
        if not isinstance(prd, str) or PRD_SCOPE_PATTERN.fullmatch(prd) is None:
            _error(errors, f"{label}: prd must be a PRD filename stem")
            continue
        if not isinstance(raw_tasks, list) or not raw_tasks:
            _error(errors, f"{label}: tasks must be a non-empty list")
            continue
        for raw_task in raw_tasks:
            if not isinstance(raw_task, str) or re.fullmatch(r"T[0-9]+", raw_task) is None:
                _error(errors, f"{label}: task IDs must use the T001 form")
                continue
            task_key = (prd, raw_task)
            if task_key in scope:
                _error(errors, f"{label}: duplicate scoped task {prd}:{raw_task}")
                continue
            scope.add(task_key)
    return candidate, scope


def load_contract_references(root: Path, errors: list[str]) -> tuple[set[str], set[str]]:
    openapi = _load_yaml(root, root / "contracts" / "openapi.yaml", "openapi.yaml", errors)
    events_doc = _load_yaml(root, root / "contracts" / "events.yaml", "events.yaml", errors)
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
    return _contained_regular_file(root, root / path_text, label, errors)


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


def _unique_json_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    value: dict[str, Any] = {}
    for key, child in pairs:
        if key in value:
            raise ValueError(f"duplicate JSON key {key!r}")
        value[key] = child
    return value


def _reject_json_constant(value: str) -> Any:
    raise ValueError(f"non-finite JSON number {value}")


def _fixture_scenarios(
    path: Path, errors: list[str], reference: str
) -> tuple[dict[str, dict[str, Any]], bool]:
    if path.suffix.lower() not in {".json", ".yaml", ".yml"}:
        return {}, True
    text = _read_utf8(path, f"fixture {reference}", errors)
    if text is None:
        return {}, False
    try:
        if path.suffix.lower() == ".json":
            document = json.loads(
                text,
                object_pairs_hook=_unique_json_object,
                parse_constant=_reject_json_constant,
            )
        else:
            document = yaml.load(text, Loader=UniqueKeySafeLoader)
    except (ValueError, yaml.YAMLError) as exc:
        _error(errors, f"fixture {reference}: cannot resolve because the fixture is invalid: {exc}")
        return {}, False
    scenarios: dict[str, dict[str, Any]] = {}
    if isinstance(document, list):
        candidates = document
    elif isinstance(document, dict) and isinstance(document.get("scenarios"), list):
        candidates = document["scenarios"]
    else:
        candidates = [document]

    for value in candidates:
        if not isinstance(value, dict):
            continue
        identity = next(
            (
                value[key]
                for key in ("scenario_id", "id", "name")
                if isinstance(value.get(key), str)
            ),
            None,
        )
        if identity is None:
            continue
        if identity in scenarios:
            _error(errors, f"fixture {reference}: duplicate scenario identity {identity!r}")
        else:
            scenarios[identity] = value
    return scenarios, True


def _controlled_fixture_scenario(
    root: Path, reference: str, errors: list[str]
) -> dict[str, Any] | None:
    path_text, separator, fragment = reference.partition("#")
    if not separator or not fragment:
        return None
    path = _inside_root(root, reference, f"controlled invalid fixture {reference}", errors)
    if path is None:
        return None
    scenarios, valid = _fixture_scenarios(path, errors, reference)
    return scenarios.get(fragment) if valid else None


def _tree_contains_only_regular_entries(path: Path) -> bool:
    """Reject symlinks and special files before protocol data is copied or written."""
    if path.is_symlink() or not path.is_dir():
        return False
    pending = [path]
    try:
        while pending:
            directory = pending.pop()
            with os.scandir(directory) as entries:
                for entry in entries:
                    if entry.is_symlink():
                        return False
                    if entry.is_dir(follow_symlinks=False):
                        pending.append(Path(entry.path))
                    elif not entry.is_file(follow_symlinks=False):
                        return False
    except OSError:
        return False
    return True


def _copy_protocol_directories(root: Path, destination: Path) -> bool:
    for name in ("contracts", "prds", "scenarios", "tests"):
        source = root / name
        if source.is_symlink():
            return False
        if not source.exists():
            continue
        if not _tree_contains_only_regular_entries(source):
            return False
        try:
            shutil.copytree(source, destination / name, symlinks=True)
        except OSError:
            return False
        if not _tree_contains_only_regular_entries(destination / name):
            return False
    return True


def _execute_controlled_protocol(
    root: Path, reference: str, controlled: dict[str, Any]
) -> dict[str, Any] | None:
    protocol = controlled.get("protocol")
    expected_exit = controlled.get("expected_exit")
    expected_diagnostic = controlled.get("expected_diagnostic")
    if (
        not isinstance(protocol, dict)
        or type(expected_exit) is not int
        or expected_exit == 0
        or not isinstance(expected_diagnostic, str)
        or not expected_diagnostic
    ):
        return None
    protocol_type = protocol.get("type")
    with tempfile.TemporaryDirectory(prefix="terminalq-controlled-rejection-") as directory:
        protocol_root = Path(directory)
        if protocol_type == "contract-validator-replace":
            if set(protocol) != {"type", "target", "from", "to"}:
                return None
            target = protocol.get("target")
            before = protocol.get("from")
            after = protocol.get("to")
            if not all(isinstance(value, str) and value for value in (target, before, after)):
                return None
            if not _copy_protocol_directories(root, protocol_root):
                return None
            target_path = _contained_regular_file(
                protocol_root, protocol_root / str(target), f"{reference} protocol target"
            )
            if target_path is None:
                return None
            try:
                source = target_path.read_text(encoding="utf-8")
                if source.count(str(before)) != 1:
                    return None
                target_path.write_text(source.replace(str(before), str(after), 1), encoding="utf-8")
            except (OSError, UnicodeError):
                return None
            stderr = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
                actual_exit = contract_validate.main(["--root", str(protocol_root)])
            actual_diagnostic = stderr.getvalue()
        elif protocol_type == "contract-validator-write-example":
            if set(protocol) != {"type", "target", "content"}:
                return None
            target = protocol.get("target")
            content = protocol.get("content")
            if not isinstance(target, str) or not isinstance(content, str):
                return None
            relative = Path(target)
            if (
                relative.is_absolute()
                or ".." in relative.parts
                or len(relative.parts) != 3
                or relative.parts[:2] != ("contracts", "examples")
            ):
                return None
            if not _copy_protocol_directories(root, protocol_root):
                return None
            target_path = protocol_root / relative
            if target_path.exists() or target_path.is_symlink() or not target_path.parent.is_dir():
                return None
            try:
                target_path.write_text(content, encoding="utf-8")
            except (OSError, UnicodeError):
                return None
            stderr = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
                actual_exit = contract_validate.main(["--root", str(protocol_root)])
            actual_diagnostic = stderr.getvalue()
        elif protocol_type == "traceability-matrix-row":
            if set(protocol) != {"type", "matrix_row"}:
                return None
            matrix_row = protocol.get("matrix_row")
            if not isinstance(matrix_row, str) or not matrix_row.strip():
                return None
            if not _copy_protocol_directories(root, protocol_root):
                return None
            contracts = protocol_root / "contracts"
            contracts.mkdir(exist_ok=True)
            (contracts / "contract-matrix.md").write_text(
                "# Controlled traceability matrix\n\n"
                "| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |\n"
                "|---|---|---|---|---|---|\n"
                f"{matrix_row.rstrip()}\n",
                encoding="utf-8",
            )
            depth_token = _CONTROLLED_PROTOCOL_DEPTH.set(_CONTROLLED_PROTOCOL_DEPTH.get() + 1)
            try:
                discrepancies, _ = check_traceability(protocol_root)
            finally:
                _CONTROLLED_PROTOCOL_DEPTH.reset(depth_token)
            actual_exit = 1 if discrepancies else 0
            actual_diagnostic = "\n".join(discrepancies)
        else:
            return None
    return {
        "actual_exit": actual_exit,
        "actual_diagnostic": actual_diagnostic,
        "expected_exit": expected_exit,
        "expected_diagnostic": expected_diagnostic,
    }


def _prepare_controlled_results(
    root: Path, rows: list[dict[str, str]]
) -> dict[str, dict[str, Any]]:
    if _CONTROLLED_PROTOCOL_DEPTH.get() > 0:
        return {}
    results: dict[str, dict[str, Any]] = {}
    scratch_errors: list[str] = []
    for row in rows:
        for primary_reference in _split_references(row["fixture scenario"]):
            path_text, separator, fragment = primary_reference.partition("#")
            if not separator or not fragment:
                continue
            path = _inside_root(root, primary_reference, primary_reference, scratch_errors)
            if path is None:
                continue
            scenarios, valid = _fixture_scenarios(path, scratch_errors, primary_reference)
            primary = scenarios.get(fragment) if valid else None
            verification = primary.get("verification") if isinstance(primary, dict) else None
            controlled_reference = (
                verification.get("controlled_invalid_fixture")
                if isinstance(verification, dict)
                else None
            )
            if not isinstance(controlled_reference, str):
                continue
            controlled = _controlled_fixture_scenario(
                root, controlled_reference, scratch_errors
            )
            if controlled is None:
                continue
            result = _execute_controlled_protocol(root, controlled_reference, controlled)
            if result is not None:
                results[controlled_reference] = result
    return results


def _validate_controlled_rejection(
    root: Path,
    verification: dict[str, Any],
    test_refs: list[str],
    errors: list[str],
    row_label: str,
) -> None:
    controlled_reference = verification["controlled_invalid_fixture"]
    rejection_test = verification["rejection_test"]
    if rejection_test not in test_refs:
        _error(
            errors,
            f"{row_label}: rejection_test {rejection_test} is not mapped as executable evidence",
        )

    path_text, separator, fragment = controlled_reference.partition("#")
    relative = Path(path_text.removeprefix("./"))
    supported = (
        len(relative.parts) >= 2
        and relative.parts[0] == "scenarios"
        and relative.suffix.lower() in {".json", ".yaml", ".yml"}
    ) or (
        len(relative.parts) >= 4
        and relative.parts[:3] == ("contracts", "tests", "fixtures")
        and relative.suffix.lower() in {".json", ".yaml", ".yml"}
    )
    if not supported or not separator or not fragment:
        _error(
            errors,
            f"{row_label}: controlled_invalid_fixture must resolve a concrete scenario: "
            f"{controlled_reference}",
        )
        return
    path = _inside_root(
        root,
        controlled_reference,
        f"{row_label} controlled invalid fixture {controlled_reference}",
        errors,
    )
    if path is None:
        return
    scenarios, valid = _fixture_scenarios(path, errors, controlled_reference)
    if not valid:
        return
    controlled = scenarios.get(fragment)
    if controlled is None:
        _error(
            errors,
            f"{row_label}: unresolved controlled invalid fixture {controlled_reference}",
        )
        return
    if type(controlled.get("expected_exit")) is not int or controlled.get("expected_exit") == 0:
        _error(
            errors,
            f"{row_label}: controlled invalid fixture expected_exit must be a non-zero integer",
        )
        return
    if (
        controlled.get("expected_exit") != verification["expected_exit"]
        or controlled.get("expected_diagnostic") != verification["expected_diagnostic"]
        or controlled.get("executable_test") != rejection_test
        or not isinstance(controlled.get("protocol"), dict)
    ):
        _error(
            errors,
            f"{row_label}: controlled invalid fixture metadata does not match verification",
        )
        return
    active = _ACTIVE_PYTEST_EVIDENCE.get()
    controlled_results = active.get("controlled_results") if isinstance(active, dict) else None
    result = (
        controlled_results.get(controlled_reference)
        if isinstance(controlled_results, dict)
        else None
    )
    if (
        not isinstance(result, dict)
        or result.get("actual_exit") != verification["expected_exit"]
        or not isinstance(result.get("actual_diagnostic"), str)
        or verification["expected_diagnostic"] not in result["actual_diagnostic"]
    ):
        _error(
            errors,
            f"{row_label}: controlled invalid fixture {controlled_reference} did not reproduce "
            "the expected non-zero result and diagnostic",
        )
        return
    if not (
        _python_rejection_test_proves_result(
            root,
            rejection_test,
            controlled_reference,
        )
        or _runner_test_proves_fixture(
            root,
            rejection_test,
            controlled_reference,
            {
                "actual_exit",
                "actual_diagnostic",
                "expected_exit",
                "expected_diagnostic",
            },
        )
    ):
        _error(
            errors,
            f"{row_label}: rejection test {rejection_test} does not prove the controlled invalid result",
        )


def _validate_fixture_bindings(
    root: Path,
    scenario: dict[str, Any],
    reference: str,
    acceptance_refs: list[str],
    contract_refs: list[str],
    test_refs: list[str],
    errors: list[str],
    row_label: str,
) -> None:
    expected = {
        "acceptance_criteria": acceptance_refs,
        "contract_references": contract_refs,
        "executable_tests": test_refs,
    }
    for field, references in expected.items():
        declared = scenario.get(field)
        if (
            not isinstance(declared, list)
            or not declared
            or any(not isinstance(item, str) or not item for item in declared)
        ):
            _error(
                errors,
                f"{row_label}: fixture scenario {reference} must declare non-empty string list {field}",
            )
            continue
        for required in references:
            if required not in declared:
                label = field.removesuffix("s").replace("_", " ")
                _error(
                    errors,
                    f"{row_label}: fixture scenario {reference} is not bound to {label} {required}",
                )

    if not (
        _python_primary_scenario_is_consumed(root, reference, test_refs)
        or any(
            _runner_test_proves_fixture(
                root,
                test_reference,
                reference,
                {
                    "acceptance_criteria",
                    "contract_references",
                    "executable_tests",
                    "verification",
                },
            )
            for test_reference in test_refs
        )
    ):
        _error(
            errors,
            f"{row_label}: no active mapped executable test consumes primary fixture scenario {reference}",
        )

    verification = scenario.get("verification")
    valid_verification = (
        isinstance(verification, dict)
        and set(verification) == {
            "mode",
            "controlled_invalid_fixture",
            "rejection_test",
            "expected_exit",
            "expected_diagnostic",
        }
        and verification.get("mode") == "acceptance-and-rejection"
        and isinstance(verification.get("controlled_invalid_fixture"), str)
        and bool(verification.get("controlled_invalid_fixture"))
        and isinstance(verification.get("rejection_test"), str)
        and bool(verification.get("rejection_test"))
        and isinstance(verification.get("expected_exit"), int)
        and not isinstance(verification.get("expected_exit"), bool)
        and verification.get("expected_exit") != 0
        and isinstance(verification.get("expected_diagnostic"), str)
        and bool(verification.get("expected_diagnostic"))
    )
    if not valid_verification:
        _error(
            errors,
            f"{row_label}: fixture scenario {reference} must declare acceptance-and-rejection "
            "verification with controlled_invalid_fixture, rejection_test, non-zero "
            "expected_exit, and expected_diagnostic",
        )
        return
    _validate_controlled_rejection(root, verification, test_refs, errors, row_label)


def _validate_fixture(
    root: Path,
    reference: str,
    acceptance_refs: list[str],
    contract_refs: list[str],
    test_refs: list[str],
    errors: list[str],
    row_label: str,
) -> None:
    path_text, separator, fragment = reference.partition("#")
    path = _inside_root(root, reference, f"{row_label} fixture {reference}", errors)
    if path is None:
        return
    relative = Path(path_text.removeprefix("./"))
    is_contract_example = (
        len(relative.parts) == 3
        and relative.parts[:2] == ("contracts", "examples")
        and relative.suffix.lower() == ".json"
    )
    is_scenario = (
        len(relative.parts) >= 2
        and relative.parts[0] == "scenarios"
        and relative.suffix.lower() in {".json", ".yaml", ".yml"}
    )
    if not is_contract_example and not is_scenario:
        _error(errors, f"{row_label}: unsupported fixture evidence artifact {reference}")
        return
    scenarios, fixture_valid = _fixture_scenarios(path, errors, reference)
    if not fixture_valid:
        return
    if is_contract_example:
        _error(
            errors,
            f"{row_label}: contract example {reference} is not semantic scenario evidence; "
            "use a bound scenarios/ artifact",
        )
        return
    if not separator or not fragment:
        _error(errors, f"{row_label}: fixture scenario must name an id fragment: {reference}")
        return
    scenario = scenarios.get(fragment)
    if scenario is None:
        _error(errors, f"{row_label}: unresolved fixture scenario {reference}")
        return
    _validate_fixture_bindings(
        root,
        scenario,
        reference,
        acceptance_refs,
        contract_refs,
        test_refs,
        errors,
        row_label,
    )



def _qualified_ast_name(node: ast.AST) -> tuple[str, ...]:
    if isinstance(node, ast.Call):
        return _qualified_ast_name(node.func)
    if isinstance(node, ast.Name):
        return (node.id,)
    if isinstance(node, ast.Attribute):
        parent = _qualified_ast_name(node.value)
        return (*parent, node.attr) if parent else ()
    return ()


def _python_skip_bindings(module: ast.Module) -> dict[str, set[str]]:
    bindings = {
        "pytest_modules": {"pytest"},
        "pytest_mark_names": set(),
        "pytest_skip_names": set(),
        "pytest_xfail_names": set(),
        "pytest_fixture_names": set(),
        "unittest_modules": {"unittest"},
        "unittest_skip_names": {"skip", "skipIf", "skipUnless"},
        "unittest_skiptest_names": {"SkipTest"},
        "unittest_expected_failure_names": set(),
    }
    for node in module.body:
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name == "pytest":
                    bindings["pytest_modules"].add(alias.asname or alias.name)
                elif alias.name == "unittest":
                    bindings["unittest_modules"].add(alias.asname or alias.name)
        elif isinstance(node, ast.ImportFrom) and node.module == "pytest":
            for alias in node.names:
                binding = alias.asname or alias.name
                if alias.name == "mark":
                    bindings["pytest_mark_names"].add(binding)
                elif alias.name == "skip":
                    bindings["pytest_skip_names"].add(binding)
                elif alias.name == "xfail":
                    bindings["pytest_xfail_names"].add(binding)
                elif alias.name == "fixture":
                    bindings["pytest_fixture_names"].add(binding)
        elif isinstance(node, ast.ImportFrom) and node.module == "unittest":
            for alias in node.names:
                binding = alias.asname or alias.name
                if alias.name in {"skip", "skipIf", "skipUnless"}:
                    bindings["unittest_skip_names"].add(binding)
                elif alias.name == "SkipTest":
                    bindings["unittest_skiptest_names"].add(binding)
                elif alias.name == "expectedFailure":
                    bindings["unittest_expected_failure_names"].add(binding)
    return bindings


def _python_skip_expression(node: ast.AST, bindings: dict[str, set[str]]) -> bool:
    name = _qualified_ast_name(node)
    if len(name) == 3 and name[0] in bindings["pytest_modules"] and name[1] == "mark":
        return name[2].lower() in {"skip", "skipif", "xfail"}
    if len(name) == 2 and name[0] in bindings["pytest_mark_names"]:
        return name[1].lower() in {"skip", "skipif", "xfail"}
    if len(name) == 2 and name[0] in bindings["unittest_modules"]:
        return name[1] in {"skip", "skipIf", "skipUnless", "expectedFailure"}
    return len(name) == 1 and name[0] in (
        bindings["unittest_skip_names"] | bindings["unittest_expected_failure_names"]
    )


def _assignment_value(node: ast.Assign | ast.AnnAssign) -> tuple[list[ast.expr], ast.expr | None]:
    targets = node.targets if isinstance(node, ast.Assign) else [node.target]
    return targets, node.value


def _python_collection_flag_disabled(
    statements: list[ast.stmt], object_name: str | None = None
) -> bool:
    for statement in statements:
        if not isinstance(statement, (ast.Assign, ast.AnnAssign)):
            continue
        targets, value = _assignment_value(statement)
        for target in targets:
            target_name: str | None = None
            if isinstance(target, ast.Name) and object_name is None:
                target_name = target.id
            elif (
                isinstance(target, ast.Attribute)
                and isinstance(target.value, ast.Name)
                and target.value.id == object_name
            ):
                target_name = target.attr
            if target_name == "__test__" and isinstance(value, ast.Constant) and value.value is False:
                return True
            if (
                target_name == "__unittest_skip__"
                and isinstance(value, ast.Constant)
                and value.value is True
            ):
                return True
    return False


def _python_runtime_skip(statements: list[ast.stmt], bindings: dict[str, set[str]]) -> bool:
    for statement in statements:
        for node in ast.walk(statement):
            if isinstance(node, ast.Call):
                name = _qualified_ast_name(node)
                if (
                    len(name) == 2
                    and name[0] in bindings["pytest_modules"]
                    and name[1] in {"skip", "xfail"}
                ) or (
                    len(name) == 1
                    and name[0] in bindings["pytest_skip_names"] | bindings["pytest_xfail_names"]
                ) or name == ("self", "skipTest"):
                    return True
            elif isinstance(node, ast.Raise) and node.exc is not None:
                name = _qualified_ast_name(node.exc)
                if (
                    len(name) == 2
                    and name[0] in bindings["unittest_modules"]
                    and name[1] == "SkipTest"
                ) or (len(name) == 1 and name[0] in bindings["unittest_skiptest_names"]):
                    return True
    return False


def _python_autouse_fixture_skips(
    statements: list[ast.stmt], bindings: dict[str, set[str]]
) -> bool:
    for statement in statements:
        if not isinstance(statement, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        is_autouse = False
        for decorator in statement.decorator_list:
            if not isinstance(decorator, ast.Call):
                continue
            name = _qualified_ast_name(decorator.func)
            is_fixture = (
                len(name) == 2
                and name[0] in bindings["pytest_modules"]
                and name[1] == "fixture"
            ) or (len(name) == 1 and name[0] in bindings["pytest_fixture_names"])
            if not is_fixture:
                continue
            is_autouse = any(
                keyword.arg == "autouse"
                and isinstance(keyword.value, ast.Constant)
                and keyword.value.value is True
                for keyword in decorator.keywords
            )
            if is_autouse:
                break
        if is_autouse and _python_runtime_skip(statement.body, bindings):
            return True
    return False


def _python_pytestmark_skipped(
    statements: list[ast.stmt], bindings: dict[str, set[str]]
) -> bool:
    for statement in statements:
        if not isinstance(statement, (ast.Assign, ast.AnnAssign)):
            continue
        targets, value = _assignment_value(statement)
        if not any(isinstance(target, ast.Name) and target.id == "pytestmark" for target in targets):
            continue
        if value is not None and any(
            _python_skip_expression(child, bindings) for child in ast.walk(value)
        ):
            return True
    return False


def _python_module_is_skipped(module: ast.Module, bindings: dict[str, set[str]]) -> bool:
    if (
        _python_collection_flag_disabled(module.body)
        or _python_pytestmark_skipped(module.body, bindings)
        or _python_autouse_fixture_skips(module.body, bindings)
    ):
        return True
    runtime_statements = [
        statement
        for statement in module.body
        if not isinstance(statement, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
    ]
    return _python_runtime_skip(runtime_statements, bindings)


def _python_node_is_active(
    node: ast.FunctionDef | ast.AsyncFunctionDef | ast.ClassDef,
    module: ast.Module,
    bindings: dict[str, set[str]],
) -> bool:
    if any(_python_skip_expression(decorator, bindings) for decorator in node.decorator_list):
        return False
    if (
        _python_collection_flag_disabled(node.body)
        or _python_pytestmark_skipped(node.body, bindings)
        or _python_autouse_fixture_skips(node.body, bindings)
    ):
        return False
    if _python_collection_flag_disabled(module.body, node.name):
        return False
    if isinstance(node, ast.ClassDef):
        runtime_statements = [
            statement
            for statement in node.body
            if not isinstance(statement, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
        ]
        return not _python_runtime_skip(runtime_statements, bindings)
    return not _python_runtime_skip(node.body, bindings)


def _python_local_base_names(node: ast.ClassDef) -> set[str]:
    return {
        name[-1]
        for base in node.bases
        if (name := _qualified_ast_name(base))
    }


def _python_class_inherits(
    node: ast.ClassDef,
    classes: dict[str, ast.ClassDef],
    targets: set[str],
    seen: set[str] | None = None,
) -> bool:
    path = frozenset() if seen is None else frozenset(seen)
    if node.name in path:
        return False
    next_path = path | {node.name}
    base_names = _python_local_base_names(node)
    if base_names & targets:
        return True
    return any(
        base_name in classes
        and _python_class_inherits(classes[base_name], classes, targets, set(next_path))
        for base_name in base_names
    )


def _python_class_is_active(
    node: ast.ClassDef,
    module: ast.Module,
    bindings: dict[str, set[str]],
    classes: dict[str, ast.ClassDef],
    seen: set[str] | None = None,
) -> bool:
    path = frozenset() if seen is None else frozenset(seen)
    if node.name in path:
        return False
    next_path = path | {node.name}
    if not _python_node_is_active(node, module, bindings):
        return False
    return all(
        _python_class_is_active(
            classes[base_name], module, bindings, classes, set(next_path)
        )
        for base_name in _python_local_base_names(node)
        if base_name in classes
    )


def _python_class_has_init(
    node: ast.ClassDef,
    classes: dict[str, ast.ClassDef],
    seen: set[str] | None = None,
) -> bool:
    path = frozenset() if seen is None else frozenset(seen)
    if node.name in path:
        return True
    next_path = path | {node.name}
    if any(
        isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) and child.name == "__init__"
        for child in node.body
    ):
        return True
    return any(
        _python_class_has_init(classes[base_name], classes, set(next_path))
        for base_name in _python_local_base_names(node)
        if base_name in classes
    )


def _python_ast_test_selector_is_active(path: Path, selectors: list[str]) -> bool:
    try:
        module = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except (OSError, SyntaxError, UnicodeError):
        return False
    bindings = _python_skip_bindings(module)
    if _python_module_is_skipped(module, bindings):
        return False
    classes = {node.name: node for node in module.body if isinstance(node, ast.ClassDef)}
    normalized = [selector.split("[", 1)[0] for selector in selectors]
    if len(normalized) == 1:
        function = normalized[0]
        return function.startswith("test_") and any(
            isinstance(node, ast.FunctionDef)
            and node.name == function
            and _python_node_is_active(node, module, bindings)
            for node in module.body
        )
    if len(normalized) != 2:
        return False
    class_name, method = normalized
    if not method.startswith("test_"):
        return False
    for node in module.body:
        if not isinstance(node, ast.ClassDef) or node.name != class_name:
            continue
        is_asyncio_test_class = _python_class_inherits(
            node, classes, {"IsolatedAsyncioTestCase"}
        )
        is_unittest_class = _python_class_inherits(
            node, classes, {"TestCase", "IsolatedAsyncioTestCase"}
        )
        is_test_class = class_name.startswith("Test") or is_unittest_class
        if (
            not is_test_class
            or not _python_class_is_active(node, module, bindings, classes)
            or (not is_unittest_class and _python_class_has_init(node, classes))
        ):
            return False
        return any(
            (
                isinstance(child, ast.FunctionDef)
                or (is_asyncio_test_class and isinstance(child, ast.AsyncFunctionDef))
            )
            and child.name == method
            and _python_node_is_active(child, module, bindings)
            for child in node.body
        )
    return False


def _python_reference_parts(
    root: Path, reference: str
) -> tuple[Path, list[str], str] | None:
    path_text, *selectors = reference.split("::")
    if not selectors or len(selectors) > 2:
        return None
    candidate = root / path_text.removeprefix("./")
    path = _contained_regular_file(root, candidate, reference)
    if path is None or path.suffix != ".py":
        return None
    relative_parts = Path(path_text.removeprefix("./")).parts
    if "tests" not in relative_parts:
        return None
    if not (path.name.startswith("test_") or path.name.endswith("_test.py")):
        return None
    normalized = [selector.split("[", 1)[0] for selector in selectors]
    if not normalized[-1].startswith("test_"):
        return None
    if not _python_ast_test_selector_is_active(path, selectors):
        return None
    try:
        relative = path.relative_to(root).as_posix()
    except ValueError:
        return None
    return path, selectors, "::".join([relative, *selectors])


def _pytest_item_is_active(
    document: dict[str, Any], nodeid: str
) -> bool:
    if document.get("exitstatus") not in {0, 1}:
        return False
    items = document.get("items")
    reports = document.get("reports")
    if not isinstance(items, list) or not isinstance(reports, dict):
        return False
    matching = [
        item
        for item in items
        if isinstance(item, dict)
        and isinstance(item.get("nodeid"), str)
        and (item["nodeid"] == nodeid or item["nodeid"].startswith(f"{nodeid}["))
    ]
    if not matching:
        return False
    for item in matching:
        if (
            item.get("skipped")
            or item.get("xfailed")
            or item.get("ignored_by_conftest")
            or item.get("fixture_provenance_valid") is not True
            or not item.get("unittest_loadable")
        ):
            return False
        phases = reports.get(item["nodeid"])
        if not isinstance(phases, dict):
            return False
        for phase in ("setup", "call", "teardown"):
            report = phases.get(phase)
            if (
                not isinstance(report, dict)
                or not report.get("passed")
                or report.get("skipped")
                or report.get("failed")
                or report.get("wasxfail")
            ):
                return False
    return True


_PYTHON_CONFTEST_FORBIDDEN_HOOKS = {
    "pytest_runtest_makereport",
    "pytest_runtest_logreport",
    "pytest_runtest_protocol",
    "pytest_runtest_logstart",
    "pytest_runtest_logfinish",
    "pytest_sessionfinish",
    "pytest_sessionstart",
    "pytest_collection_finish",
    "pytest_collection_start",
    "pytest_configure",
    "pytest_unconfigure",
    "pytest_terminal_summary",
    "pytest_testnodedown",
    "pytest_cmdline_main",
}
_PYTHON_CONFTEST_FORBIDDEN_NAMES = {
    "__main__",
    "report_key",
    "gate_item_record",
    "hmac",
    "_terminalq_collection_records",
    "TERMINALQ_PYTEST_REPORT_KEY_FD",
    "TERMINALQ_PYTEST_COLLECTION_REPORT",
}


def _python_conftest_paths(root: Path, nodeids: list[str]) -> list[Path]:
    """Find conftest files on the ancestor chain of each mapped Python test."""
    root_path = Path(os.path.abspath(root))
    files: dict[str, Path] = {}
    for nodeid in nodeids:
        relative = nodeid.split("::", 1)[0]
        path = root_path / relative
        directory = path.parent
        while True:
            candidate = directory / "conftest.py"
            if os.path.lexists(candidate):
                files[str(candidate)] = candidate
            if directory == root_path:
                break
            try:
                directory.relative_to(root_path)
            except ValueError:
                break
            if directory.parent == directory:
                break
            directory = directory.parent
    return [files[key] for key in sorted(files)]


def _python_conftest_forbidden(path: Path) -> bool:
    """Fail closed when a conftest can forge reports, state or plugin records."""
    try:
        metadata = os.lstat(path)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            return True
        text = path.read_text(encoding="utf-8")
        tree = ast.parse(text, filename=str(path))
    except (OSError, UnicodeError, SyntaxError):
        return True
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef) or isinstance(node, ast.AsyncFunctionDef):
            if node.name in _PYTHON_CONFTEST_FORBIDDEN_HOOKS or (
                node.name.startswith("pytest_") and node.name != "pytest_collection_modifyitems"
            ):
                return True
        elif isinstance(node, ast.Name):
            if node.id in _PYTHON_CONFTEST_FORBIDDEN_NAMES or (
                node.id.startswith("pytest_") and node.id != "pytest_collection_modifyitems"
            ):
                return True
        elif isinstance(node, ast.Attribute):
            if (
                node.attr in _PYTHON_CONFTEST_FORBIDDEN_NAMES
                or node.attr == "pytest_traceability_plugin"
                or (
                    node.attr.startswith("pytest_")
                    and node.attr != "pytest_collection_modifyitems"
                )
            ):
                return True
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            if node.value in _PYTHON_CONFTEST_FORBIDDEN_NAMES:
                return True
        elif isinstance(node, ast.ImportFrom):
            if node.module == "__main__":
                return True
            if isinstance(node.module, str) and node.module.endswith("pytest_traceability_plugin"):
                return True
            if any(
                alias.name == "pytest_traceability_plugin"
                or (node.module == "contracts" and alias.name == "*")
                for alias in node.names
            ):
                return True
        elif isinstance(node, ast.Import):
            if any(
                alias.name == "__main__"
                or alias.name == "contracts"
                or alias.name.endswith("pytest_traceability_plugin")
                for alias in node.names
            ):
                return True
        elif isinstance(node, ast.Call):
            function = node.func
            if isinstance(function, ast.Name) and function.id in {
                "exec",
                "eval",
                "compile",
                "__import__",
            }:
                return True
    return False


_PYTHON_TEST_MODULE_FORBIDDEN_IMPORTS = {
    "__main__",
    "atexit",
    "builtins",
    "gc",
    "importlib",
}
_PYTHON_TEST_MODULE_FORBIDDEN_NAMES = {
    "__main__",
    "report_key",
    "report_output",
    "TERMINALQ_PYTEST_REPORT_KEY_FD",
    "TERMINALQ_PYTEST_REPORT_FD",
}
_PYTHON_TEST_MODULE_FORBIDDEN_STRINGS = {
    "report_key",
    "report_output",
    "TERMINALQ_PYTEST_REPORT_KEY_FD",
    "TERMINALQ_PYTEST_REPORT_FD",
    "execution-authoritative.json",
}


def _python_test_module_forbidden(path: Path) -> bool:
    """Fail closed when a mapped test module can tamper with gate evidence."""
    try:
        metadata = os.lstat(path)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            return True
        text = path.read_text(encoding="utf-8")
        tree = ast.parse(text, filename=str(path))
    except (OSError, UnicodeError, SyntaxError):
        return True
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            if any(
                alias.name in _PYTHON_TEST_MODULE_FORBIDDEN_IMPORTS
                or alias.name == "contracts"
                or alias.name.endswith(".pytest_traceability_plugin")
                for alias in node.names
            ):
                return True
        elif isinstance(node, ast.ImportFrom):
            if (
                node.module in _PYTHON_TEST_MODULE_FORBIDDEN_IMPORTS
                or (
                    isinstance(node.module, str)
                    and node.module.endswith("pytest_traceability_plugin")
                )
                or any(
                    alias.name == "pytest_traceability_plugin"
                    or (node.module == "contracts" and alias.name == "*")
                    for alias in node.names
                )
            ):
                return True
        elif isinstance(node, ast.Name):
            if node.id in _PYTHON_TEST_MODULE_FORBIDDEN_NAMES or node.id == "atexit":
                return True
        elif isinstance(node, ast.Attribute):
            if node.attr in _PYTHON_TEST_MODULE_FORBIDDEN_NAMES or node.attr in {
                "_getframe",
                "pytest_traceability_plugin",
                "register_at_fork",
                "settrace",
            }:
                return True
            if (
                node.attr == "modules"
                and isinstance(node.value, ast.Name)
                and node.value.id == "sys"
            ):
                return True
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            if node.value in _PYTHON_TEST_MODULE_FORBIDDEN_STRINGS:
                return True
        elif isinstance(node, ast.Call):
            function = node.func
            if isinstance(function, ast.Name) and function.id in {
                "__import__",
                "exec",
                "eval",
                "compile",
            }:
                return True
    return False


def _repository_tree_digest(
    root: Path, *, skip_extra: tuple[str, ...] = (), skip_build: bool = True
) -> str | None:
    """Return a content digest of the selected repository tree or None on error."""
    if root.is_symlink() or not root.is_dir():
        return None
    skipped = {
        ".git",
        "__pycache__",
        ".pytest_cache",
        ".venv",
        *skip_extra,
    }
    if skip_build:
        skipped.update({"target", "node_modules"})
    digest = hashlib.sha256()
    pending = [root]
    try:
        while pending:
            directory = pending.pop()
            with os.scandir(directory) as entries:
                ordered = sorted(entries, key=lambda entry: entry.name)
            for entry in ordered:
                relative = Path(entry.path).relative_to(root).as_posix()
                if entry.is_symlink():
                    digest.update(b"L\0" + relative.encode("utf-8"))
                    continue
                if entry.is_dir(follow_symlinks=False):
                    if entry.name in skipped or entry.name.startswith(".terminalq-"):
                        continue
                    digest.update(b"D\0" + relative.encode("utf-8"))
                    pending.append(Path(entry.path))
                    continue
                if not entry.is_file(follow_symlinks=False):
                    digest.update(b"O\0" + relative.encode("utf-8"))
                    continue
                file_hash = hashlib.sha256()
                with open(entry.path, "rb") as stream:
                    while True:
                        chunk = stream.read(65536)
                        if not chunk:
                            break
                        file_hash.update(chunk)
                digest.update(b"F\0" + relative.encode("utf-8") + b"\0")
                digest.update(file_hash.digest())
    except OSError:
        return None
    return digest.hexdigest()


def _copy_candidate_tree(root: Path, destination: Path) -> bool:
    """Copy the candidate repository into a fresh gate-owned probe directory."""
    if root.is_symlink() or not root.is_dir():
        return False
    skipped = {
        ".git",
        "target",
        "node_modules",
        "__pycache__",
        ".pytest_cache",
        ".venv",
    }

    def ignore(directory: str, names: list[str]) -> set[str]:
        ignored: set[str] = set()
        for name in names:
            path = Path(directory) / name
            if name in skipped or name.startswith(".terminalq-") or path.is_symlink():
                ignored.add(name)
        return ignored

    try:
        shutil.copytree(root, destination, ignore=ignore, symlinks=False)
    except (OSError, shutil.Error):
        return False
    return True


def _run_python_evidence(
    root: Path,
    references: list[str],
    controlled_results: dict[str, dict[str, Any]] | None = None,
) -> dict[str, Any]:
    nodeids: dict[str, str] = {}
    for reference in dict.fromkeys(references):
        parts = _python_reference_parts(root, reference)
        if parts is not None:
            nodeids[reference] = parts[2]
    evidence: dict[str, Any] = {
        "active": {reference: False for reference in references},
        "controlled_results": controlled_results or {},
    }
    if not nodeids:
        return evidence
    allowed_nodeids: dict[str, str] = {}
    for reference, nodeid in nodeids.items():
        module_path = root / nodeid.split("::", 1)[0]
        if _python_test_module_forbidden(module_path):
            continue
        node_conftests = _python_conftest_paths(root, [nodeid])
        if any(_python_conftest_forbidden(path) for path in node_conftests):
            continue
        allowed_nodeids[reference] = nodeid
    if not allowed_nodeids:
        return evidence
    conftest_files = _python_conftest_paths(root, sorted(set(allowed_nodeids.values())))
    repository_digest = _repository_tree_digest(root)
    if repository_digest is None:
        return evidence

    plugin_root = Path(__file__).resolve().parent.parent
    with tempfile.TemporaryDirectory(prefix="terminalq-pytest-execution-") as directory:
        temporary_root = Path(directory)
        isolated_config = temporary_root / "pytest.ini"
        runner = temporary_root / "run_pytest.py"
        try:
            isolated_config.write_text("[pytest]\naddopts =\n", encoding="utf-8")
            plugin_copy_root = temporary_root / "gate-plugin-root"
            (plugin_copy_root / "contracts").mkdir(parents=True)
            shutil.copyfile(
                plugin_root / "contracts" / "pytest_traceability_plugin.py",
                plugin_copy_root / "contracts" / "pytest_traceability_plugin.py",
            )
            runner.write_text(
                """def _execute():
    import json
    import os
    import sys
    import types
    import unittest
    from pathlib import Path

    report_fd_text = os.environ.pop("TERMINALQ_PYTEST_REPORT_FD", "")
    import pytest
    import contracts.pytest_traceability_plugin as gate_plugin

    root = Path(sys.argv[1]).resolve()
    root_text = os.fspath(root)
    root_prefix = root_text + os.sep
    sys.path.append(root_text)
    pytest_args = sys.argv[2:]
    executed = {}
    locations = {}
    trusted_code_objects = set()

    def collect_code_objects(code):
        found = {code}
        for constant in code.co_consts:
            if isinstance(constant, types.CodeType):
                found.update(collect_code_objects(constant))
        return found

    def item_code_objects(item):
        objects = set()
        candidates = [getattr(item, "obj", None), getattr(item, "function", None)]
        testcase = getattr(item, "_testcase", None)
        if isinstance(testcase, unittest.TestCase):
            candidates.append(testcase)
            candidates.append(testcase.__class__)
            name = getattr(item, "name", None)
            if isinstance(name, str):
                candidates.append(getattr(testcase, name, None))
                candidates.append(getattr(testcase.__class__, name, None))
        for candidate in candidates:
            if candidate is None:
                continue
            function = getattr(candidate, "__func__", candidate)
            code = getattr(function, "__code__", None)
            if isinstance(code, types.CodeType):
                objects.update(collect_code_objects(code))
            if isinstance(candidate, type):
                for value in vars(candidate).values():
                    value_function = getattr(value, "__func__", value)
                    value_code = getattr(value_function, "__code__", None)
                    if isinstance(value_code, types.CodeType):
                        objects.update(collect_code_objects(value_code))
        return objects

    item_record = gate_plugin.build_item_recorder()

    def relative_source(filename):
        if filename in locations:
            return locations[filename]
        absolute = os.path.abspath(filename)
        if absolute == root_text:
            relative = "."
        elif absolute.startswith(root_prefix):
            relative = absolute[len(root_prefix):].replace(os.sep, "/")
        else:
            relative = None
        locations[filename] = relative
        return relative

    def trace(frame, event, arg):
        if frame.f_code not in trusted_code_objects:
            return None
        relative = relative_source(frame.f_code.co_filename)
        if relative is None:
            return None
        if event == "line":
            executed.setdefault(relative, set()).add(frame.f_lineno)
        return trace

    state = {"session": None, "reports": {}, "exitstatus": None}

    class GateEvidencePlugin:
        @pytest.hookimpl(hookwrapper=True)
        def pytest_runtest_makereport(self, item, call):
            outcome = yield
            report = outcome.get_result()
            reports = state["reports"].setdefault(item.nodeid, {})
            reports[report.when] = {
                "outcome": report.outcome,
                "passed": bool(report.passed),
                "skipped": bool(report.skipped),
                "failed": bool(report.failed),
                "wasxfail": bool(getattr(report, "wasxfail", False)),
            }

        def pytest_collection_finish(self, session):
            for item in session.items:
                trusted_code_objects.update(item_code_objects(item))

        def pytest_sessionfinish(self, session, exitstatus):
            state["session"] = session
            state["exitstatus"] = exitstatus

    sys.settrace(trace)
    status = pytest.main(pytest_args, plugins=[GateEvidencePlugin()])
    sys.settrace(None)
    _captured_session = state["session"]
    items = (
        [item_record(item) for item in _captured_session.items]
        if _captured_session is not None
        else []
    )
    payload_lines = {path: sorted(lines) for path, lines in executed.items()}
    report_payload = {
        "exitstatus": state["exitstatus"] if state["exitstatus"] is not None else int(status),
        "items": items,
        "reports": state["reports"],
        "executed_lines": payload_lines,
    }
    try:
        report_fd = int(report_fd_text)
    except ValueError:
        raise SystemExit(2)
    data = json.dumps(report_payload, sort_keys=True).encode("utf-8")
    try:
        written = 0
        while written < len(data):
            written += os.write(report_fd, data[written:])
    finally:
        os.close(report_fd)
    raise SystemExit(int(status))


if __name__ == "__main__":
    _execute()
""",
                encoding="utf-8",
            )
        except OSError:
            return evidence
        environment = os.environ.copy()
        for variable in (
            "PYTEST_ADDOPTS",
            "PYTEST_PLUGINS",
            "PYTHONINSPECT",
            "PYTHONSTARTUP",
            "PYTHONWARNINGS",
            "TERMINALQ_PYTEST_REPORT_FD",
            "OLDPWD",
        ):
            environment.pop(variable, None)
        environment["PYTEST_DISABLE_PLUGIN_AUTOLOAD"] = "1"
        environment["PYTHONNOUSERSITE"] = "1"
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        environment["TERMINALQ_PYTEST_CONTROLLED_RESULTS"] = json.dumps(
            controlled_results or {}, sort_keys=True
        )
        exact_nodeids = sorted(set(allowed_nodeids.values()))
        environment["PYTHONPATH"] = os.pathsep.join([str(plugin_copy_root)])

        def run_probe(
            isolated_root: Path, allow_conftest: bool, target_nodeids: list[str]
        ) -> dict[str, Any] | None:
            args = [
                sys.executable,
                str(runner),
                str(isolated_root),
                "-q",
                "--disable-warnings",
                "-c",
                str(isolated_config),
                "--rootdir",
                str(isolated_root),
                "--confcutdir",
                str(isolated_root),
                "--import-mode=importlib",
                "-p",
                "contracts.pytest_traceability_plugin",
            ]
            if not allow_conftest:
                args.append("--noconftest")
            args.extend(target_nodeids)
            read_fd, write_fd = os.pipe()
            chunks: list[bytes] = []

            def drain_report() -> None:
                try:
                    while True:
                        chunk = os.read(read_fd, 65536)
                        if not chunk:
                            return
                        chunks.append(chunk)
                except OSError:
                    return

            reader = threading.Thread(target=drain_report, daemon=True)
            reader.start()
            probe_environment = environment.copy()
            probe_environment["TERMINALQ_PYTEST_REPORT_FD"] = str(write_fd)
            probe_environment["TERMINALQ_PYTEST_TARGET_NODEIDS"] = json.dumps(
                target_nodeids, sort_keys=True
            )
            probe_environment["TERMINALQ_TRACEABILITY_ROOT"] = str(isolated_root)
            probe_environment["PWD"] = str(isolated_root)
            returncode: int | None = None
            process: subprocess.Popen[str] | None = None
            try:
                process = subprocess.Popen(
                    args,
                    cwd=isolated_root,
                    env=probe_environment,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    pass_fds=(write_fd,),
                )
                os.close(write_fd)
                write_fd = -1
                try:
                    process.communicate(timeout=120)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.communicate()
                    returncode = None
                except subprocess.SubprocessError:
                    returncode = None
                else:
                    returncode = process.returncode
            except (OSError, subprocess.SubprocessError):
                returncode = None
            finally:
                if write_fd >= 0:
                    try:
                        os.close(write_fd)
                    except OSError:
                        pass
                reader.join(timeout=5)
                try:
                    os.close(read_fd)
                except OSError:
                    pass
            if returncode not in {0, 1}:
                return None
            raw = b"".join(chunks)
            if not raw:
                return None
            try:
                payload = json.loads(
                    raw.decode("utf-8"),
                    object_pairs_hook=_unique_json_object,
                    parse_constant=_reject_json_constant,
                )
            except (UnicodeError, ValueError):
                return None
            if (
                not isinstance(payload, dict)
                or set(payload)
                != {"exitstatus", "items", "reports", "executed_lines"}
            ):
                return None
            observed = payload.get("executed_lines")
            if not isinstance(observed, dict):
                return None
            return payload

        def run_isolated_batch(
            label: str, allow_conftest: bool, target_nodeids: list[str]
        ) -> dict[str, dict[str, Any]]:
            if not target_nodeids:
                return {}
            probe_root = temporary_root / f"{label}-batch"
            try:
                if _copy_candidate_tree(root, probe_root):
                    baseline = _repository_tree_digest(probe_root, skip_build=False)
                    if baseline is not None:
                        payload = run_probe(probe_root, allow_conftest, target_nodeids)
                        if (
                            payload is not None
                            and _repository_tree_digest(probe_root, skip_build=False)
                            == baseline
                        ):
                            return {nodeid: payload for nodeid in target_nodeids}
            finally:
                shutil.rmtree(probe_root, ignore_errors=True)
            if len(target_nodeids) <= 1:
                return {}
            isolated: dict[str, dict[str, Any]] = {}
            for index, nodeid in enumerate(target_nodeids):
                single_root = temporary_root / f"{label}-single-{index}"
                try:
                    if not _copy_candidate_tree(root, single_root):
                        continue
                    single_baseline = _repository_tree_digest(single_root, skip_build=False)
                    if single_baseline is None:
                        continue
                    single_payload = run_probe(single_root, allow_conftest, [nodeid])
                    if (
                        single_payload is not None
                        and _repository_tree_digest(single_root, skip_build=False)
                        == single_baseline
                    ):
                        isolated[nodeid] = single_payload
                finally:
                    shutil.rmtree(single_root, ignore_errors=True)
            return isolated

        authoritative_by_nodeid = run_isolated_batch(
            "authoritative", False, exact_nodeids
        )
        if not authoritative_by_nodeid:
            return evidence
        conftest_by_nodeid: dict[str, dict[str, Any]] = {}
        if conftest_files:
            conftest_candidates = sorted(
                nodeid
                for nodeid, payload in authoritative_by_nodeid.items()
                if _pytest_item_is_active(payload, nodeid)
            )
            conftest_by_nodeid = run_isolated_batch(
                "conftest", True, conftest_candidates
            )
        if _repository_tree_digest(root) != repository_digest:
            return evidence
        merged_lines: dict[str, set[int]] = {}
        for payload in authoritative_by_nodeid.values():
            observed = payload.get("executed_lines")
            if not isinstance(observed, dict):
                continue
            for relative, lines in observed.items():
                if isinstance(relative, str) and isinstance(lines, list):
                    merged_lines.setdefault(relative, set()).update(
                        line for line in lines if type(line) is int
                    )
        observed_lines = {
            relative: sorted(lines) for relative, lines in merged_lines.items()
        }
        active: dict[str, bool] = {reference: False for reference in references}
        for reference, nodeid in allowed_nodeids.items():
            authoritative = authoritative_by_nodeid.get(nodeid)
            if authoritative is None:
                continue
            is_active = _pytest_item_is_active(authoritative, nodeid)
            if is_active and conftest_files:
                conftest_probe = conftest_by_nodeid.get(nodeid)
                is_active = (
                    conftest_probe is not None
                    and _pytest_item_is_active(conftest_probe, nodeid)
                )
            active[reference] = is_active
        evidence["active"] = active
        evidence["executed_lines"] = observed_lines
        evidence["nodeids"] = allowed_nodeids
        return evidence


def _python_test_selector_exists(root: Path, path: Path, selectors: list[str]) -> bool:
    try:
        reference = "::".join([path.relative_to(root).as_posix(), *selectors])
    except ValueError:
        return False
    active = _ACTIVE_PYTEST_EVIDENCE.get()
    if active is None:
        active = _run_python_evidence(root, [reference])
    statuses = active.get("active") if isinstance(active, dict) else None
    if not isinstance(statuses, dict):
        return False
    if statuses.get(reference):
        return True
    nodeids = active.get("nodeids") if isinstance(active, dict) else None
    return bool(
        isinstance(nodeids, dict)
        and any(
            nodeid == reference and statuses.get(source_reference)
            for source_reference, nodeid in nodeids.items()
        )
    )


def _walk_without_nested_scopes(roots: list[ast.AST]) -> list[ast.AST]:
    """Traverse AST nodes without descending into nested functions, classes, or lambdas."""
    nodes: list[ast.AST] = []
    stack: list[ast.AST] = list(reversed(roots))
    while stack:
        current = stack.pop()
        if isinstance(
            current,
            (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda),
        ):
            continue
        nodes.append(current)
        stack.extend(reversed(list(ast.iter_child_nodes(current))))
    return nodes


def _is_fixture_field_subscript(
    node: ast.expr, fixture_name: str, field: str
) -> bool:
    return (
        isinstance(node, ast.Subscript)
        and isinstance(node.value, ast.Name)
        and node.value.id == fixture_name
        and isinstance(node.slice, ast.Constant)
        and isinstance(node.slice.value, str)
        and node.slice.value == field
    )


def _is_zero_int_constant(node: ast.expr) -> bool:
    return (
        isinstance(node, ast.Constant)
        and type(node.value) is int
        and node.value == 0
    )


def _python_assertion_evidence(
    root: Path, reference: str, fixture_name: str
) -> tuple[set[str], list[tuple[set[str], ast.expr, int]]] | None:
    parts = _python_reference_parts(root, reference)
    if parts is None:
        return None
    path, selectors, _ = parts
    try:
        module = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except (OSError, SyntaxError, UnicodeError):
        return None
    normalized = [selector.split("[", 1)[0] for selector in selectors]
    body: list[ast.stmt] = module.body
    if len(normalized) == 2:
        owner = next(
            (
                node
                for node in module.body
                if isinstance(node, ast.ClassDef) and node.name == normalized[0]
            ),
            None,
        )
        if owner is None:
            return None
        body = owner.body
    function_name = normalized[-1]
    function = next(
        (
            node
            for node in body
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
            and node.name == function_name
        ),
        None,
    )
    if function is None:
        return None

    assertions: list[tuple[set[str], ast.expr, int]] = []
    all_fields: set[str] = set()
    for assertion in (
        node
        for node in _walk_without_nested_scopes(list(function.body))
        if isinstance(node, ast.Assert)
    ):
        fields: set[str] = set()
        for node in _walk_without_nested_scopes([assertion.test]):
            if not isinstance(node, ast.Subscript):
                continue
            if not isinstance(node.value, ast.Name) or node.value.id != fixture_name:
                continue
            if isinstance(node.slice, ast.Constant) and isinstance(node.slice.value, str):
                fields.add(node.slice.value)
        all_fields.update(fields)
        assertions.append((fields, assertion.test, assertion.lineno))
    return all_fields, assertions


def _assertion_conjuncts(expression: ast.expr) -> list[ast.expr]:
    """Flatten top-level ``and`` conjuncts without descending into ``or`` branches."""
    if isinstance(expression, ast.BoolOp) and isinstance(expression.op, ast.And):
        conjuncts: list[ast.expr] = []
        for value in expression.values:
            conjuncts.extend(_assertion_conjuncts(value))
        return conjuncts
    return [expression]


def _asserts_nonzero_actual_exit(
    assertions: list[tuple[set[str], ast.expr, int]],
    fixture_name: str = "traceability_rejection",
) -> bool:
    for _, expression, _ in assertions:
        for conjunct in _assertion_conjuncts(expression):
            if not isinstance(conjunct, ast.Compare):
                continue
            for left, operator, right in zip(
                [conjunct.left, *conjunct.comparators],
                conjunct.ops,
                conjunct.comparators,
            ):
                if not isinstance(operator, (ast.NotEq, ast.Gt, ast.Lt)):
                    continue
                if (
                    _is_fixture_field_subscript(left, fixture_name, "actual_exit")
                    and _is_zero_int_constant(right)
                ) or (
                    _is_zero_int_constant(left)
                    and _is_fixture_field_subscript(right, fixture_name, "actual_exit")
                ):
                    return True
    return False


def _asserts_linked_exit(
    assertions: list[tuple[set[str], ast.expr, int]],
    fixture_name: str = "traceability_rejection",
) -> bool:
    for _, expression, _ in assertions:
        for conjunct in _assertion_conjuncts(expression):
            if not isinstance(conjunct, ast.Compare):
                continue
            for left, operator, right in zip(
                [conjunct.left, *conjunct.comparators],
                conjunct.ops,
                conjunct.comparators,
            ):
                if not isinstance(operator, ast.Eq):
                    continue
                if (
                    _is_fixture_field_subscript(left, fixture_name, "actual_exit")
                    and _is_fixture_field_subscript(right, fixture_name, "expected_exit")
                ) or (
                    _is_fixture_field_subscript(left, fixture_name, "expected_exit")
                    and _is_fixture_field_subscript(right, fixture_name, "actual_exit")
                ):
                    return True
    return False


def _asserts_linked_diagnostic(
    assertions: list[tuple[set[str], ast.expr, int]],
    fixture_name: str = "traceability_rejection",
) -> bool:
    for _, expression, _ in assertions:
        for conjunct in _assertion_conjuncts(expression):
            if not isinstance(conjunct, ast.Compare):
                continue
            for left, operator, right in zip(
                [conjunct.left, *conjunct.comparators],
                conjunct.ops,
                conjunct.comparators,
            ):
                if (
                    isinstance(operator, ast.In)
                    and _is_fixture_field_subscript(left, fixture_name, "expected_diagnostic")
                    and _is_fixture_field_subscript(right, fixture_name, "actual_diagnostic")
                ):
                    return True
                if isinstance(operator, ast.Eq) and (
                    (
                        _is_fixture_field_subscript(left, fixture_name, "actual_diagnostic")
                        and _is_fixture_field_subscript(right, fixture_name, "expected_diagnostic")
                    )
                    or (
                        _is_fixture_field_subscript(left, fixture_name, "expected_diagnostic")
                        and _is_fixture_field_subscript(right, fixture_name, "actual_diagnostic")
                    )
                ):
                    return True
    return False


def _python_fixture_marker_reference(
    root: Path, reference: str, fixture_name: str, marker_name: str
) -> str | None:
    parts = _python_reference_parts(root, reference)
    if parts is None:
        return None
    path, selectors, _ = parts
    try:
        module = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except (OSError, SyntaxError, UnicodeError):
        return None
    normalized = [selector.split("[", 1)[0] for selector in selectors]
    owner_body: list[ast.stmt] = module.body
    if len(normalized) == 2:
        owner = next(
            (
                node
                for node in module.body
                if isinstance(node, ast.ClassDef) and node.name == normalized[0]
            ),
            None,
        )
        if owner is None:
            return None
        owner_body = owner.body
    function = next(
        (
            node
            for node in owner_body
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
            and node.name == normalized[-1]
        ),
        None,
    )
    if function is None or fixture_name not in {
        argument.arg for argument in [*function.args.posonlyargs, *function.args.args]
    }:
        return None
    references: list[str] = []
    for decorator in function.decorator_list:
        if not isinstance(decorator, ast.Call) or len(decorator.args) != 1:
            continue
        function_node = decorator.func
        if (
            isinstance(function_node, ast.Attribute)
            and function_node.attr == marker_name
            and isinstance(function_node.value, ast.Attribute)
            and function_node.value.attr == "mark"
            and isinstance(function_node.value.value, ast.Name)
            and function_node.value.value.id == "pytest"
            and isinstance(decorator.args[0], ast.Constant)
            and isinstance(decorator.args[0].value, str)
        ):
            references.append(decorator.args[0].value)
    return references[0] if len(references) == 1 else None


def _observed_runner_lines(root: Path, reference: str) -> set[int] | None:
    evidence = _ACTIVE_PYTEST_EVIDENCE.get()
    executed = evidence.get("executed_lines") if isinstance(evidence, dict) else None
    parts = _python_reference_parts(root, reference)
    if not isinstance(executed, dict) or parts is None:
        return None
    try:
        relative = parts[0].relative_to(root).as_posix()
    except ValueError:
        return None
    observed = executed.get(relative)
    if not isinstance(observed, list) or any(type(line) is not int for line in observed):
        return None
    return set(observed)


def _assertions_executed_on_runner_lines(
    root: Path,
    reference: str,
    required: set[str],
    assertions: list[tuple[set[str], ast.expr, int]],
) -> bool:
    observed_lines = _observed_runner_lines(root, reference)
    if observed_lines is None:
        return False
    return all(
        any(field in fields and line in observed_lines for fields, _, line in assertions)
        for field in required
    )


def _python_rejection_test_proves_result(
    root: Path,
    reference: str,
    controlled_fixture: str,
) -> bool:
    marker_reference = _python_fixture_marker_reference(
        root, reference, "traceability_rejection", "traceability_rejection"
    )
    if marker_reference != controlled_fixture:
        return False
    required = {
        "actual_exit",
        "actual_diagnostic",
        "expected_exit",
        "expected_diagnostic",
    }
    assertion_evidence = _python_assertion_evidence(root, reference, "traceability_rejection")
    if assertion_evidence is None:
        return False
    _, assertions = assertion_evidence
    observed_lines = _observed_runner_lines(root, reference)
    if observed_lines is None:
        return False
    executed_assertions = [
        assertion for assertion in assertions if assertion[2] in observed_lines
    ]
    executed_fields: set[str] = set()
    for fields, _, _ in executed_assertions:
        executed_fields.update(fields)
    linked_exit = _asserts_linked_exit(executed_assertions, "traceability_rejection")
    linked_diagnostic = _asserts_linked_diagnostic(
        executed_assertions, "traceability_rejection"
    )
    return (
        required.issubset(executed_fields)
        and linked_exit
        and linked_diagnostic
        and _asserts_nonzero_actual_exit(
            executed_assertions, "traceability_rejection"
        )
    )


def _python_primary_scenario_is_consumed(
    root: Path, reference: str, test_refs: list[str]
) -> bool:
    required_fields = {
        "acceptance_criteria",
        "contract_references",
        "executable_tests",
        "verification",
    }
    for test_reference in test_refs:
        marker_reference = _python_fixture_marker_reference(
            root,
            test_reference,
            "traceability_scenario",
            "traceability_scenario",
        )
        if marker_reference != reference:
            continue
        assertion_evidence = _python_assertion_evidence(
            root, test_reference, "traceability_scenario"
        )
        if assertion_evidence is None:
            continue
        asserted, assertions = assertion_evidence
        if (
            required_fields.issubset(asserted)
            and _assertions_executed_on_runner_lines(
                root, test_reference, required_fields, assertions
            )
        ):
            return True
    return False


def _typescript_regex_can_start(tokens: list[tuple[str, str]]) -> bool:
    if not tokens:
        return True
    kind, value = tokens[-1]
    if kind == "identifier":
        return value in {
            "await",
            "case",
            "delete",
            "in",
            "instanceof",
            "of",
            "return",
            "throw",
            "typeof",
            "void",
            "yield",
        }
    return kind == "punctuation" and value in {
        "(",
        "[",
        "{",
        "=",
        ",",
        ":",
        ";",
        "!",
        "?",
        "&",
        "|",
        "+",
        "-",
        "*",
        "%",
        "^",
        "~",
        ">",
    }


def _typescript_tokens(text: str) -> list[tuple[str, str]] | None:
    """Tokenize enough TypeScript syntax to resolve static test call expressions.

    Returning ``None`` is fail-closed: unterminated lexical constructs or
    unbalanced call/block delimiters cannot be executable test evidence.
    """
    tokens: list[tuple[str, str]] = []
    index = 0
    while index < len(text):
        character = text[index]
        following = text[index + 1] if index + 1 < len(text) else ""
        if character.isspace():
            index += 1
            continue
        if character == "/" and following == "/":
            index += 2
            while index < len(text) and text[index] != "\n":
                index += 1
            continue
        if character == "/" and following == "*":
            end = text.find("*/", index + 2)
            if end < 0:
                return None
            index = end + 2
            continue
        if character in {'"', "'", "`"}:
            quote = character
            index += 1
            value: list[str] = []
            dynamic_template = False
            closed = False
            while index < len(text):
                current = text[index]
                if current == "\\" and index + 1 < len(text):
                    value.append(text[index + 1])
                    index += 2
                    continue
                if quote == "`" and text[index : index + 2] == "${":
                    dynamic_template = True
                if current == quote:
                    index += 1
                    closed = True
                    break
                if quote != "`" and current in {"\n", "\r"}:
                    break
                value.append(current)
                index += 1
            if not closed:
                return None
            tokens.append(("template" if dynamic_template else "string", "".join(value)))
            continue
        if character.isalpha() or character in {"_", "$"}:
            end = index + 1
            while end < len(text) and (text[end].isalnum() or text[end] in {"_", "$"}):
                end += 1
            tokens.append(("identifier", text[index:end]))
            index = end
            continue
        if character.isdigit():
            end = index + 1
            while end < len(text) and (text[end].isdigit() or text[end] in {"_", "."}):
                end += 1
            tokens.append(("number", text[index:end]))
            index = end
            continue
        if character == "/" and _typescript_regex_can_start(tokens):
            index += 1
            in_character_class = False
            closed = False
            while index < len(text):
                current = text[index]
                if current == "\\" and index + 1 < len(text):
                    index += 2
                    continue
                if current == "[":
                    in_character_class = True
                elif current == "]":
                    in_character_class = False
                elif current == "/" and not in_character_class:
                    index += 1
                    while index < len(text) and text[index].isalpha():
                        index += 1
                    closed = True
                    break
                index += 1
            if not closed:
                return None
            tokens.append(("regex", ""))
            continue
        tokens.append(("punctuation", character))
        index += 1
    delimiters = {"(": ")", "[": "]", "{": "}"}
    stack: list[str] = []
    for kind, value in tokens:
        if kind != "punctuation":
            continue
        if value in delimiters:
            stack.append(value)
        elif value in delimiters.values():
            if not stack or delimiters[stack.pop()] != value:
                return None
    if stack:
        return None
    for index, token in enumerate(tokens[:-1]):
        if token != ("punctuation", "="):
            continue
        following = tokens[index + 1]
        if following in {
            ("punctuation", ";"),
            ("punctuation", ","),
            ("punctuation", ")"),
            ("punctuation", "]"),
            ("punctuation", "}"),
        }:
            return None
    if tokens and tokens[-1] in {
        ("punctuation", "="),
        ("punctuation", "."),
        ("punctuation", ","),
        ("punctuation", ":"),
        ("punctuation", "+"),
        ("punctuation", "-"),
        ("punctuation", "*"),
        ("punctuation", "/"),
        ("punctuation", "%"),
        ("punctuation", "&"),
        ("punctuation", "|"),
        ("punctuation", "?"),
    }:
        return None
    return tokens


TYPESCRIPT_TEST_RUNNERS = {"vitest", "@jest/globals", "node:test", "bun:test"}
TYPESCRIPT_RUNNER_PACKAGES = {"vitest": "vitest", "@jest/globals": "jest"}
TYPESCRIPT_FS_MODULES = {"node:fs", "fs", "node:fs/promises", "fs/promises"}

_TYPESCRIPT_NODE_PARSER = """import { stripTypeScriptTypes } from "node:module";
let source = "";
for await (const chunk of process.stdin) source += chunk;
try {
  process.stdout.write(stripTypeScriptTypes(source, { mode: "transform", sourceMap: false }));
} catch (error) {
  const message = error instanceof Error ? error.message : "TypeScript parse failure";
  process.stderr.write(message + "\\n");
  process.exitCode = 1;
}
"""

_SIMPLE_SELF_CLOSING_JSX = re.compile(
    r"<[A-Za-z_$][\w$.-]*(?:\s+[A-Za-z_$][\w$.-]*"
    r"(?:\s*=\s*(?:\"[^\"]*\"|'[^']*'|\{[^{}]*\}))?)*\s*/>"
)

_JSX_REGEX_PRECEDING_KEYWORDS = {
    "return",
    "throw",
    "case",
    "of",
    "in",
    "typeof",
    "void",
    "delete",
    "await",
    "yield",
    "else",
    "do",
}


def _scan_jsx_segment(
    text: str, start: int, *, stop_at_closing_brace: bool
) -> tuple[str, int]:
    """Scan JS/TS/JSX code, recursively transforming ``${...}`` template expressions."""
    output: list[str] = []
    index = start
    length = len(text)
    expect_regex = True
    brace_depth = 1 if stop_at_closing_brace else 0

    while index < length:
        char = text[index]
        if char in " \t\r\n":
            output.append(char)
            index += 1
            continue
        if text.startswith("//", index):
            end = text.find("\n", index + 2)
            end = length if end < 0 else end + 1
            output.append(text[index:end])
            index = end
            continue
        if text.startswith("/*", index):
            end = text.find("*/", index + 2)
            end = length if end < 0 else end + 2
            output.append(text[index:end])
            index = end
            continue
        if char in {"'", '"'}:
            quote = char
            cursor = index + 1
            while cursor < length:
                if text[cursor] == "\\":
                    cursor += 2
                    continue
                if text[cursor] == quote:
                    cursor += 1
                    break
                cursor += 1
            output.append(text[index:cursor])
            index = cursor
            expect_regex = False
            continue
        if char == "`":
            output.append("`")
            index += 1
            while index < length:
                if text[index] == "\\":
                    output.append(text[index : index + 2])
                    index += 2
                    continue
                if text[index] == "`":
                    output.append("`")
                    index += 1
                    break
                if text.startswith("${", index):
                    output.append("${")
                    segment, index = _scan_jsx_segment(
                        text, index + 2, stop_at_closing_brace=True
                    )
                    output.append(segment)
                    continue
                output.append(text[index])
                index += 1
            expect_regex = False
            continue
        if char == "/" and expect_regex:
            cursor = index + 1
            in_class = False
            while cursor < length:
                if text[cursor] == "\\":
                    cursor += 2
                    continue
                if text[cursor] == "[":
                    in_class = True
                elif text[cursor] == "]":
                    in_class = False
                elif text[cursor] == "/" and not in_class:
                    cursor += 1
                    while cursor < length and text[cursor].isalpha():
                        cursor += 1
                    break
                elif text[cursor] == "\n":
                    break
                cursor += 1
            output.append(text[index:cursor])
            index = cursor
            expect_regex = False
            continue
        if char == "<":
            matched = _SIMPLE_SELF_CLOSING_JSX.match(text, index)
            if matched is not None:
                output.append("undefined")
                index = matched.end()
                expect_regex = False
                continue
            output.append(char)
            index += 1
            expect_regex = True
            continue
        if stop_at_closing_brace and char == "{":
            brace_depth += 1
            output.append(char)
            index += 1
            expect_regex = True
            continue
        if stop_at_closing_brace and char == "}":
            brace_depth -= 1
            output.append(char)
            index += 1
            if brace_depth == 0:
                return "".join(output), index
            expect_regex = True
            continue
        if char.isalpha() or char in {"_", "$"}:
            end = index + 1
            while end < length and (text[end].isalnum() or text[end] in {"_", "$"}):
                end += 1
            word = text[index:end]
            output.append(word)
            index = end
            expect_regex = word in _JSX_REGEX_PRECEDING_KEYWORDS
            continue
        if char.isdigit():
            end = index + 1
            while end < length and (text[end].isalnum() or text[end] in {"_", "."}):
                end += 1
            output.append(text[index:end])
            index = end
            expect_regex = False
            continue
        output.append(char)
        index += 1
        expect_regex = char in "=([,:;!&|?{}+-*^~%<>\\"

    return "".join(output), index


def _replace_self_closing_jsx(text: str) -> str:
    """Replace self-closing JSX outside strings, templates, comments, and regexes."""
    result, _ = _scan_jsx_segment(text, 0, stop_at_closing_brace=False)
    return result


def _typescript_parser_output(path: Path, text: str) -> tuple[str | None, str | None]:
    """Validate and normalize JS/TS with Node's built-in TypeScript compiler parser."""
    extension = path.suffix.lstrip(".")
    if extension not in {"js", "jsx", "ts", "tsx"}:
        return None, f"unsupported TypeScript source extension .{extension}"
    node = shutil.which("node")
    if node is None:
        return None, "TypeScript parser unavailable: node executable not found"

    parser_input = text
    if extension in {"jsx", "tsx"}:
        # Node's TypeScript transform deliberately excludes JSX.  Replace the
        # small, side-effect-free self-closing form outside string/template/
        # comment/regex literals, then let the compiler parser validate
        # everything else. Unsupported JSX fails closed in the parser below.
        parser_input = _replace_self_closing_jsx(parser_input)

    with tempfile.TemporaryDirectory(prefix="terminalq-typescript-parser-") as directory:
        helper = Path(directory) / "parse.mjs"
        parser_environment = os.environ.copy()
        parser_environment.pop("NODE_OPTIONS", None)
        parser_environment.pop("NODE_PATH", None)
        try:
            helper.write_text(_TYPESCRIPT_NODE_PARSER, encoding="utf-8")
            completed = subprocess.run(
                [node, "--no-warnings", str(helper)],
                input=parser_input,
                env=parser_environment,
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
        except (OSError, UnicodeError, subprocess.SubprocessError):
            return None, f"TypeScript parser failed to start for {path.name}"
    if completed.returncode != 0:
        return None, f"TypeScript parser rejected {path.name}"
    return completed.stdout, None



def _matching_typescript_token(
    tokens: list[tuple[str, str]], open_index: int, opening: str, closing: str
) -> int | None:
    depth = 0
    for index in range(open_index, len(tokens)):
        if tokens[index] == ("punctuation", opening):
            depth += 1
        elif tokens[index] == ("punctuation", closing):
            depth -= 1
            if depth == 0:
                return index
    return None


def _typescript_runner_bindings(
    tokens: list[tuple[str, str]],
) -> tuple[set[str], set[str]]:
    test_bindings: set[str] = set()
    suite_bindings: set[str] = set()
    index = 0
    while index < len(tokens):
        if tokens[index] != ("identifier", "import"):
            index += 1
            continue
        from_index: int | None = None
        cursor = index + 1
        while cursor < len(tokens):
            if tokens[cursor] == ("identifier", "import"):
                break
            if tokens[cursor] == ("identifier", "from"):
                from_index = cursor
                break
            if tokens[cursor] == ("punctuation", ";"):
                break
            cursor += 1
        if from_index is None or from_index + 1 >= len(tokens):
            index += 1
            continue
        module_index = from_index + 1
        module_kind, module_name = tokens[module_index]
        if module_kind != "string" or module_name not in TYPESCRIPT_TEST_RUNNERS:
            index = module_index + 1
            continue
        if index + 1 < from_index and tokens[index + 1][0] == "identifier":
            default_binding = tokens[index + 1][1]
            if module_name == "node:test":
                test_bindings.add(default_binding)
        try:
            open_brace = tokens.index(("punctuation", "{"), index + 1, from_index)
            close_brace = tokens.index(("punctuation", "}"), open_brace + 1, from_index)
        except ValueError:
            index = module_index + 1
            continue
        cursor = open_brace + 1
        while cursor < close_brace:
            if tokens[cursor][0] != "identifier":
                cursor += 1
                continue
            imported = tokens[cursor][1]
            binding = imported
            if (
                cursor + 2 < close_brace
                and tokens[cursor + 1] == ("identifier", "as")
                and tokens[cursor + 2][0] == "identifier"
            ):
                binding = tokens[cursor + 2][1]
                cursor += 3
            else:
                cursor += 1
            if imported in {"test", "it"}:
                test_bindings.add(binding)
            elif imported == "describe":
                suite_bindings.add(binding)
        index = module_index + 1
    return test_bindings, suite_bindings


def _typescript_hook_bindings(tokens: list[tuple[str, str]]) -> set[str]:
    """Return lifecycle hook identifiers imported from a supported JS/TS runner."""
    hook_bindings: set[str] = set()
    index = 0
    while index < len(tokens):
        if tokens[index] != ("identifier", "import"):
            index += 1
            continue
        from_index: int | None = None
        cursor = index + 1
        while cursor < len(tokens):
            if tokens[cursor] == ("identifier", "import"):
                break
            if tokens[cursor] == ("identifier", "from"):
                from_index = cursor
                break
            if tokens[cursor] == ("punctuation", ";"):
                break
            cursor += 1
        if from_index is None or from_index + 1 >= len(tokens):
            index += 1
            continue
        module_index = from_index + 1
        module_kind, module_name = tokens[module_index]
        if module_kind != "string" or module_name not in TYPESCRIPT_TEST_RUNNERS:
            index = module_index + 1
            continue
        try:
            open_brace = tokens.index(("punctuation", "{"), index + 1, from_index)
            close_brace = tokens.index(("punctuation", "}"), open_brace + 1, from_index)
        except ValueError:
            index = module_index + 1
            continue
        cursor = open_brace + 1
        while cursor < close_brace:
            if tokens[cursor][0] != "identifier":
                cursor += 1
                continue
            imported = tokens[cursor][1]
            binding = imported
            if (
                cursor + 2 < close_brace
                and tokens[cursor + 1] == ("identifier", "as")
                and tokens[cursor + 2][0] == "identifier"
            ):
                binding = tokens[cursor + 2][1]
                cursor += 3
            else:
                cursor += 1
            if imported in {"beforeEach", "afterEach", "beforeAll", "afterAll"}:
                hook_bindings.add(binding)
        index = module_index + 1
    return hook_bindings


def _typescript_fs_read_bindings(tokens: list[tuple[str, str]]) -> set[str]:
    """Return identifiers imported from a filesystem module for read calls."""
    bindings: set[str] = set()
    index = 0
    while index < len(tokens):
        if tokens[index] != ("identifier", "import"):
            index += 1
            continue
        from_index: int | None = None
        cursor = index + 1
        while cursor < len(tokens):
            if tokens[cursor] == ("identifier", "import"):
                break
            if tokens[cursor] == ("identifier", "from"):
                from_index = cursor
                break
            if tokens[cursor] == ("punctuation", ";"):
                break
            cursor += 1
        if from_index is None or from_index + 1 >= len(tokens):
            index += 1
            continue
        module_index = from_index + 1
        module_kind, module_name = tokens[module_index]
        if module_kind != "string" or module_name not in TYPESCRIPT_FS_MODULES:
            index = module_index + 1
            continue
        try:
            open_brace = tokens.index(("punctuation", "{"), index + 1, from_index)
            close_brace = tokens.index(("punctuation", "}"), open_brace + 1, from_index)
        except ValueError:
            index = module_index + 1
            continue
        cursor = open_brace + 1
        while cursor < close_brace:
            if tokens[cursor][0] != "identifier":
                cursor += 1
                continue
            imported = tokens[cursor][1]
            binding = imported
            if (
                cursor + 2 < close_brace
                and tokens[cursor + 1] == ("identifier", "as")
                and tokens[cursor + 2][0] == "identifier"
            ):
                binding = tokens[cursor + 2][1]
                cursor += 3
            else:
                cursor += 1
            if imported in TYPESCRIPT_READ_NAMES:
                bindings.add(binding)
        index = module_index + 1
    return bindings


def _typescript_shadowed_bindings(
    tokens: list[tuple[str, str]], bindings: set[str]
) -> set[str]:
    shadowed: set[str] = set()
    for index, token in enumerate(tokens[:-1]):
        if token not in {("identifier", "class"), ("identifier", "function")}:
            continue
        following = tokens[index + 1]
        if following[0] == "identifier" and following[1] in bindings:
            shadowed.add(following[1])

    for index, token in enumerate(tokens):
        if token not in {
            ("identifier", "const"),
            ("identifier", "let"),
            ("identifier", "var"),
        }:
            continue
        cursor = index + 1
        binding_start = True
        depths = {"(": 0, "[": 0, "{": 0}
        closing = {")": "(", "]": "[", "}": "{"}
        while cursor < len(tokens):
            kind, value = tokens[cursor]
            if binding_start:
                if kind == "identifier":
                    if value in bindings:
                        shadowed.add(value)
                    binding_start = False
                elif (kind, value) in {
                    ("punctuation", "{"),
                    ("punctuation", "["),
                }:
                    closing_value = "}" if value == "{" else "]"
                    pattern_end = _matching_typescript_token(
                        tokens, cursor, value, closing_value
                    )
                    if pattern_end is None:
                        break
                    shadowed.update(
                        item
                        for item_kind, item in tokens[cursor + 1 : pattern_end]
                        if item_kind == "identifier" and item in bindings
                    )
                    cursor = pattern_end + 1
                    binding_start = False
                    continue
            if kind == "punctuation":
                if value in depths:
                    depths[value] += 1
                elif value in closing:
                    opening = closing[value]
                    if depths[opening] == 0:
                        break
                    depths[opening] -= 1
                elif value == ";" and not any(depths.values()):
                    break
                elif value == "," and not any(depths.values()):
                    binding_start = True
            cursor += 1
    return shadowed


def _typescript_shadowed_function_ranges(
    tokens: list[tuple[str, str]], bindings: set[str]
) -> list[tuple[str, int, int]]:
    """Return callable ranges where a runner binding is only a parameter."""
    ranges: list[tuple[str, int, int]] = []

    def concise_body_end(start: int) -> int:
        depths = {"(": 0, "[": 0, "{": 0}
        closing = {")": "(", "]": "[", "}": "{"}
        for cursor in range(start, len(tokens)):
            kind, value = tokens[cursor]
            if kind != "punctuation":
                continue
            if value in depths:
                depths[value] += 1
                continue
            if value in closing:
                opening = closing[value]
                if depths[opening] == 0:
                    return cursor
                depths[opening] -= 1
                continue
            if value in {",", ";"} and not any(depths.values()):
                return cursor
        return len(tokens)

    def add_body_ranges(parameters: set[str], cursor: int, *, method_allowed: bool) -> None:
        if not parameters:
            return
        while cursor < len(tokens):
            token = tokens[cursor]
            if token == ("punctuation", ";"):
                return
            if (
                token == ("punctuation", "=")
                and cursor + 1 < len(tokens)
                and tokens[cursor + 1] == ("punctuation", ">")
            ):
                arrow_end = cursor + 1
                body_start = cursor + 2
                if body_start < len(tokens) and tokens[body_start] == ("punctuation", "{"):
                    body_close = _matching_typescript_token(tokens, body_start, "{", "}")
                    if body_close is not None:
                        ranges.extend((binding, body_start, body_close) for binding in parameters)
                else:
                    body_end = concise_body_end(body_start)
                    ranges.extend((binding, arrow_end, body_end) for binding in parameters)
                return
            if token == ("punctuation", "{"):
                if not method_allowed:
                    return
                body_close = _matching_typescript_token(tokens, cursor, "{", "}")
                if body_close is not None:
                    ranges.extend((binding, cursor, body_close) for binding in parameters)
                return
            if token in {("punctuation", ","), ("punctuation", ")")}:
                return
            cursor += 1

    for open_index, token in enumerate(tokens):
        if token != ("punctuation", "("):
            continue
        close_index = _matching_typescript_token(tokens, open_index, "(", ")")
        if close_index is None:
            continue
        parameters = {
            value
            for kind, value in tokens[open_index + 1 : close_index]
            if kind == "identifier" and value in bindings
        }
        previous = tokens[open_index - 1] if open_index > 0 else ("", "")
        method_allowed = previous[0] == "identifier" and previous[1] not in bindings
        if previous == ("identifier", "function"):
            method_allowed = True
        add_body_ranges(parameters, close_index + 1, method_allowed=method_allowed)

    for index in range(len(tokens) - 3):
        kind, value = tokens[index]
        if kind != "identifier" or value not in bindings:
            continue
        if tokens[index + 1 : index + 3] != [
            ("punctuation", "="),
            ("punctuation", ">"),
        ]:
            continue
        add_body_ranges({value}, index + 1, method_allowed=False)
    return list(dict.fromkeys(ranges))


def _typescript_callable_body_ranges(
    tokens: list[tuple[str, str]],
) -> list[tuple[int, int]]:
    """Return function, method, and arrow bodies that do not execute at registration."""
    ranges: list[tuple[int, int]] = []
    control_words = {"catch", "for", "if", "switch", "while", "with"}

    def concise_body_end(start: int) -> int:
        depths = {"(": 0, "[": 0, "{": 0}
        closing = {")": "(", "]": "[", "}": "{"}
        for cursor in range(start, len(tokens)):
            kind, value = tokens[cursor]
            if kind != "punctuation":
                continue
            if value in depths:
                depths[value] += 1
            elif value in closing:
                opening = closing[value]
                if depths[opening] == 0:
                    return cursor - 1
                depths[opening] -= 1
            elif value in {",", ";"} and not any(depths.values()):
                return cursor
        return len(tokens)

    for index, token in enumerate(tokens):
        if token == ("identifier", "function"):
            cursor = index + 1
            if cursor < len(tokens) and tokens[cursor][0] == "identifier":
                cursor += 1
            if cursor >= len(tokens) or tokens[cursor] != ("punctuation", "("):
                continue
            close = _matching_typescript_token(tokens, cursor, "(", ")")
            if close is None or close + 1 >= len(tokens):
                continue
            body = close + 1
            if tokens[body] == ("punctuation", "{"):
                body_close = _matching_typescript_token(tokens, body, "{", "}")
                if body_close is not None:
                    ranges.append((body, body_close))
            continue
        if (
            token == ("punctuation", "=")
            and index + 2 < len(tokens)
            and tokens[index + 1] == ("punctuation", ">")
        ):
            body_start = index + 2
            if tokens[body_start] == ("punctuation", "{"):
                body_close = _matching_typescript_token(tokens, body_start, "{", "}")
                if body_close is not None:
                    ranges.append((body_start, body_close))
            else:
                ranges.append((index + 1, concise_body_end(body_start)))
            continue
        if token != ("punctuation", "(") or index == 0:
            continue
        previous = tokens[index - 1]
        if previous[0] != "identifier" or previous[1] in control_words:
            continue
        close = _matching_typescript_token(tokens, index, "(", ")")
        if close is None or close + 1 >= len(tokens):
            continue
        body = close + 1
        if tokens[body] == ("punctuation", "{"):
            body_close = _matching_typescript_token(tokens, body, "{", "}")
            if body_close is not None:
                ranges.append((body, body_close))
    return list(dict.fromkeys(ranges))


def _typescript_suite_callback_ranges(
    tokens: list[tuple[str, str]], suite_bindings: set[str]
) -> list[tuple[int, int]]:
    """Return callbacks directly invoked by a suite declaration at collection time."""
    callable_ranges = set(_typescript_callable_body_ranges(tokens))
    ranges: list[tuple[int, int]] = []

    def callback_origin(body_start: int) -> int | None:
        if (
            body_start >= 1
            and tokens[body_start] == ("punctuation", ">")
            and tokens[body_start - 1] == ("punctuation", "=")
        ):
            return body_start - 1
        if (
            body_start >= 2
            and tokens[body_start - 2 : body_start]
            == [("punctuation", "="), ("punctuation", ">")]
        ):
            return body_start - 2
        if body_start == 0 or tokens[body_start - 1] != ("punctuation", ")"):
            return None
        depth = 0
        open_index: int | None = None
        for cursor in range(body_start - 1, -1, -1):
            if tokens[cursor] == ("punctuation", ")"):
                depth += 1
            elif tokens[cursor] == ("punctuation", "("):
                depth -= 1
                if depth == 0:
                    open_index = cursor
                    break
        if open_index is None or open_index == 0:
            return None
        before = open_index - 1
        if tokens[before] == ("identifier", "function"):
            return before
        if (
            tokens[before][0] == "identifier"
            and before > 0
            and tokens[before - 1] == ("identifier", "function")
        ):
            return before - 1
        return None

    def is_direct_callback(call_open: int, body_start: int) -> bool:
        origin = callback_origin(body_start)
        if origin is None or not call_open < origin:
            return False
        stack: list[str] = []
        closing = {")": "(", "]": "[", "}": "{"}
        for kind, value in tokens[call_open + 1 : origin]:
            if kind != "punctuation":
                continue
            if value in {"(", "[", "{"}:
                stack.append(value)
            elif value in closing:
                if not stack or stack.pop() != closing[value]:
                    return False
        return not stack

    for index, token in enumerate(tokens):
        if token[0] != "identifier" or token[1] not in suite_bindings:
            continue
        cursor = index + 1
        while cursor < len(tokens):
            if (
                tokens[cursor] == ("punctuation", ".")
                and cursor + 1 < len(tokens)
                and tokens[cursor + 1][0] == "identifier"
            ):
                cursor += 2
                continue
            if tokens[cursor] != ("punctuation", "("):
                break
            close = _matching_typescript_token(tokens, cursor, "(", ")")
            if close is None:
                break
            ranges.extend(
                body_range
                for body_range in callable_ranges
                if cursor < body_range[0] < body_range[1] < close
                and is_direct_callback(cursor, body_range[0])
            )
            following = close + 1
            if following < len(tokens) and tokens[following] in {
                ("punctuation", "."),
                ("punctuation", "("),
            }:
                cursor = following
                continue
            break
    return list(dict.fromkeys(ranges))


def _typescript_focused_suite_ranges(
    tokens: list[tuple[str, str]], suite_bindings: set[str]
) -> list[tuple[int, int]]:
    """Return active collection-time callback ranges selected by ``describe.only``."""
    callback_ranges = set(_typescript_suite_callback_ranges(tokens, suite_bindings))
    focused: list[tuple[int, int]] = []
    for index, token in enumerate(tokens):
        if token[0] != "identifier" or token[1] not in suite_bindings:
            continue
        cursor = index + 1
        has_only = False
        disabled = False
        pending_condition: str | None = None
        while cursor < len(tokens):
            if (
                tokens[cursor] == ("punctuation", ".")
                and cursor + 1 < len(tokens)
                and tokens[cursor + 1][0] == "identifier"
            ):
                modifier = tokens[cursor + 1][1]
                if modifier == "only":
                    has_only = True
                elif modifier == "skip":
                    disabled = True
                elif modifier in {"skipIf", "runIf"}:
                    pending_condition = modifier
                cursor += 2
                continue
            if tokens[cursor] != ("punctuation", "("):
                break
            close = _matching_typescript_token(tokens, cursor, "(", ")")
            if close is None:
                break
            if pending_condition is not None:
                condition = tokens[cursor + 1 : close]
                literal = (
                    condition[0][1]
                    if len(condition) == 1 and condition[0][0] == "identifier"
                    else None
                )
                if pending_condition == "skipIf":
                    disabled = disabled or literal != "false"
                else:
                    disabled = disabled or literal != "true"
                pending_condition = None
                cursor = close + 1
                continue
            following = close + 1
            if following < len(tokens) and tokens[following] in {
                ("punctuation", "."),
                ("punctuation", "("),
            }:
                cursor = following
                continue
            if has_only and not disabled:
                focused.extend(
                    body_range
                    for body_range in callback_ranges
                    if cursor < body_range[0] < body_range[1] < close
                )
            break
    return list(dict.fromkeys(focused))


def _typescript_disabled_suite_ranges(
    tokens: list[tuple[str, str]], suite_bindings: set[str]
) -> list[tuple[int, int]]:
    """Return final suite-call ranges disabled by any supported modifier chain."""
    ranges: list[tuple[int, int]] = []
    for index, token in enumerate(tokens):
        if token[0] != "identifier" or token[1] not in suite_bindings:
            continue
        cursor = index + 1
        disabled = False
        pending_condition: str | None = None
        while cursor < len(tokens):
            if (
                tokens[cursor] == ("punctuation", ".")
                and cursor + 1 < len(tokens)
                and tokens[cursor + 1][0] == "identifier"
            ):
                modifier = tokens[cursor + 1][1]
                if modifier == "skip":
                    disabled = True
                elif modifier in {"skipIf", "runIf"}:
                    pending_condition = modifier
                cursor += 2
                continue
            if tokens[cursor] != ("punctuation", "("):
                break
            close = _matching_typescript_token(tokens, cursor, "(", ")")
            if close is None:
                break
            if pending_condition is not None:
                condition = tokens[cursor + 1 : close]
                literal = (
                    condition[0][1]
                    if len(condition) == 1 and condition[0][0] == "identifier"
                    else None
                )
                if pending_condition == "skipIf":
                    disabled = disabled or literal != "false"
                else:
                    disabled = disabled or literal != "true"
                pending_condition = None
                cursor = close + 1
                continue
            following = close + 1
            if following < len(tokens) and tokens[following] in {
                ("punctuation", "."),
                ("punctuation", "("),
            }:
                cursor = following
                continue
            if disabled:
                ranges.append((cursor, close))
            break
    return list(dict.fromkeys(ranges))


def _typescript_dead_branch_ranges(
    tokens: list[tuple[str, str]],
    runtime_callable_ranges: set[tuple[int, int]],
) -> tuple[list[tuple[int, int]], bool]:
    """Resolve literal registration branches, ignoring runtime test-body control flow."""

    def statement_end(start: int) -> int | None:
        if start >= len(tokens):
            return None
        if tokens[start] == ("punctuation", "{"):
            return _matching_typescript_token(tokens, start, "{", "}")
        if tokens[start] == ("identifier", "if"):
            condition_open = start + 1
            if condition_open >= len(tokens) or tokens[condition_open] != ("punctuation", "("):
                return None
            condition_close = _matching_typescript_token(tokens, condition_open, "(", ")")
            if condition_close is None:
                return None
            then_end = statement_end(condition_close + 1)
            if then_end is None:
                return None
            if then_end + 1 < len(tokens) and tokens[then_end + 1] == ("identifier", "else"):
                return statement_end(then_end + 2)
            return then_end
        depths = {"(": 0, "[": 0, "{": 0}
        closing = {")": "(", "]": "[", "}": "{"}
        for cursor in range(start, len(tokens)):
            kind, value = tokens[cursor]
            if kind != "punctuation":
                if kind == "identifier" and value == "else" and not any(depths.values()):
                    return cursor - 1 if cursor > start else None
                continue
            if value in depths:
                depths[value] += 1
            elif value in closing:
                opening = closing[value]
                if depths[opening] == 0:
                    return cursor - 1 if cursor > start else None
                depths[opening] -= 1
            elif value == ";" and not any(depths.values()):
                return cursor
        return len(tokens) - 1 if not any(depths.values()) else None

    def dead_range(start: int, end: int) -> tuple[int, int]:
        return max(-1, start - 1), min(len(tokens), end + 1)

    ranges: list[tuple[int, int]] = []
    unmodeled_controls = {"for", "switch", "while"}
    for index, (kind, value) in enumerate(tokens):
        if kind != "identifier" or value not in unmodeled_controls:
            continue
        if any(start < index < end for start, end in runtime_callable_ranges):
            continue
        return [], False
    for index, token in enumerate(tokens):
        if token != ("identifier", "if"):
            continue
        if any(start < index < end for start, end in runtime_callable_ranges):
            continue
        condition_open = index + 1
        if condition_open >= len(tokens) or tokens[condition_open] != ("punctuation", "("):
            return [], False
        condition_close = _matching_typescript_token(tokens, condition_open, "(", ")")
        if condition_close is None or condition_close + 1 >= len(tokens):
            return [], False
        condition = tokens[condition_open + 1 : condition_close]
        literal = condition[0][1] if len(condition) == 1 and condition[0][0] == "identifier" else None
        if literal not in {"true", "false"}:
            return [], False
        then_start = condition_close + 1
        then_end = statement_end(then_start)
        if then_end is None:
            return [], False
        if literal == "false":
            ranges.append(dead_range(then_start, then_end))
        else_index = then_end + 1
        if else_index >= len(tokens) or tokens[else_index] != ("identifier", "else"):
            continue
        else_start = else_index + 1
        else_end = statement_end(else_start)
        if else_end is None:
            return [], False
        if literal == "true":
            ranges.append(dead_range(else_start, else_end))
    return list(dict.fromkeys(ranges)), True


def _typescript_pure_local_callables(
    tokens: list[tuple[str, str]],
    statement_starters: set[str] | None = None,
) -> set[str]:
    """Recognize the tiny side-effect-free concise-arrow subset safe at collection."""
    terminating_keywords = {
        "const",
        "let",
        "var",
        "function",
        "class",
        "if",
        "for",
        "while",
        "switch",
        "try",
        "import",
        "void",
    } | (statement_starters or set())
    callables: set[str] = set()
    index = 0
    while index + 6 < len(tokens):
        if tokens[index] not in {
            ("identifier", "const"),
            ("identifier", "let"),
        } or tokens[index + 1][0] != "identifier" or tokens[index + 2] != (
            "punctuation",
            "=",
        ):
            index += 1
            continue
        name = tokens[index + 1][1]
        open_parameters = index + 3
        if tokens[open_parameters] != ("punctuation", "("):
            index += 1
            continue
        close_parameters = _matching_typescript_token(
            tokens, open_parameters, "(", ")"
        )
        if close_parameters is None or tokens[close_parameters + 1 : close_parameters + 3] != [
            ("punctuation", "="),
            ("punctuation", ">"),
        ]:
            index += 1
            continue
        parameters = {
            value
            for kind, value in tokens[open_parameters + 1 : close_parameters]
            if kind == "identifier"
        }
        cursor = close_parameters + 3
        consumed = 0
        paren_depth = 0
        expect_operand = True
        while cursor < len(tokens):
            kind, value = tokens[cursor]
            if expect_operand:
                if kind == "punctuation" and value == "(":
                    paren_depth += 1
                    cursor += 1
                    continue
                if kind == "punctuation" and value in {"+", "-"}:
                    cursor += 1
                    continue
                if kind == "number" or (kind == "identifier" and value in parameters):
                    consumed += 1
                    expect_operand = False
                    cursor += 1
                    continue
                break
            if kind == "punctuation" and value == ")":
                if paren_depth == 0:
                    break
                paren_depth -= 1
                cursor += 1
                continue
            if kind == "punctuation" and value in {"+", "-", "*", "/", "%"}:
                expect_operand = True
                cursor += 1
                continue
            break
        terminated_cleanly = (
            cursor == len(tokens)
            or tokens[cursor] in {("punctuation", ";"), ("punctuation", "}")}
            or (
                tokens[cursor][0] == "identifier"
                and tokens[cursor][1] in terminating_keywords
            )
        )
        if consumed and paren_depth == 0 and not expect_operand and terminated_cleanly:
            callables.add(name)
        index = max(index + 1, cursor)
    return callables


_TYPESCRIPT_RUNNER_CHAIN_MODIFIERS = {
    "only",
    "skip",
    "todo",
    "skipIf",
    "runIf",
    "concurrent",
    "sequential",
}
_TYPESCRIPT_RUNNER_CALLABLE_MODIFIERS = {"skipIf", "runIf"}


def _is_typescript_runner_chain(
    tokens: list[tuple[str, str]],
    index: int,
    runner_bindings: set[str],
) -> bool:
    """Verify ``tokens[index]`` is a supported modifier call rooted on a runner binding."""
    if (
        tokens[index][0] != "identifier"
        or tokens[index][1] not in _TYPESCRIPT_RUNNER_CHAIN_MODIFIERS
    ):
        return False
    cursor = index - 1
    if cursor < 1 or tokens[cursor] != ("punctuation", "."):
        return False
    while cursor >= 1 and tokens[cursor] == ("punctuation", "."):
        cursor -= 1
        had_call = False
        if cursor >= 0 and tokens[cursor] == ("punctuation", ")"):
            depth = 0
            opening: int | None = None
            for scan in range(cursor, -1, -1):
                if tokens[scan] == ("punctuation", ")"):
                    depth += 1
                elif tokens[scan] == ("punctuation", "("):
                    depth -= 1
                    if depth == 0:
                        opening = scan
                        break
            if opening is None or opening == 0:
                return False
            cursor = opening - 1
            had_call = True
        if cursor < 0 or tokens[cursor][0] != "identifier":
            return False
        segment = tokens[cursor][1]
        if had_call:
            if segment not in _TYPESCRIPT_RUNNER_CALLABLE_MODIFIERS:
                return False
            cursor -= 1
            continue
        if segment in runner_bindings and (
            cursor == 0 or tokens[cursor - 1] != ("punctuation", ".")
        ):
            return True
        if (
            segment not in _TYPESCRIPT_RUNNER_CHAIN_MODIFIERS
            or segment in _TYPESCRIPT_RUNNER_CALLABLE_MODIFIERS
        ):
            return False
        cursor -= 1
    return False


def _typescript_collection_control_error(
    tokens: list[tuple[str, str]],
    runtime_callable_ranges: set[tuple[int, int]],
    test_bindings: set[str],
    suite_bindings: set[str],
    path: Path,
    hook_bindings: set[str] | None = None,
) -> str | None:
    """Fail closed when static evidence cannot model module collection control."""
    unsupported = {"await", "export", "return", "throw"}
    hooks = hook_bindings or set()
    pure_local_callables = _typescript_pure_local_callables(
        tokens, test_bindings | suite_bindings | hooks
    )
    for index, (kind, value) in enumerate(tokens):
        if any(start < index < end for start, end in runtime_callable_ranges):
            continue
        if kind == "identifier" and value in unsupported:
            return f"TypeScript collection-time {value} is unsupported for {path.name}"
        if (
            (kind, value) in {("punctuation", "&"), ("punctuation", "|")}
            and index + 1 < len(tokens)
            and tokens[index + 1] == (kind, value)
        ):
            return f"TypeScript collection-time short-circuit expression is unsupported for {path.name}"
        if (kind, value) == ("punctuation", "?"):
            return f"TypeScript collection-time ternary expression is unsupported for {path.name}"
        if (
            (kind, value) == ("identifier", "process")
            and tokens[index + 1 : index + 4]
            == [
                ("punctuation", "."),
                ("identifier", "exit"),
                ("punctuation", "("),
            ]
        ):
            return f"TypeScript collection-time process.exit is unsupported for {path.name}"
        if (
            kind == "identifier"
            and index + 1 < len(tokens)
            and tokens[index + 1] == ("punctuation", "(")
        ):
            allowed_call = value in test_bindings | suite_bindings | hooks | pure_local_callables | {
                "catch",
                "for",
                "if",
                "switch",
                "while",
            }
            function_declaration = index > 0 and tokens[index - 1] == (
                "identifier",
                "function",
            )
            runner_chain = _is_typescript_runner_chain(
                tokens, index, test_bindings | suite_bindings
            )
            if not (allowed_call or function_declaration or runner_chain):
                return f"TypeScript collection-time call expression is unsupported for {path.name}"
        if (
            (kind, value) == ("punctuation", "(")
            and index > 0
            and tokens[index - 1] == ("punctuation", ")")
        ):
            return f"TypeScript collection-time invocation is unsupported for {path.name}"
    return None


def _typescript_test_names_resolution(path: Path) -> tuple[set[str], str | None]:
    if path.suffix not in TYPESCRIPT_SUFFIXES or re.search(r"\.(?:test|spec)\.[^.]+$", path.name) is None:
        return set(), None
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return set(), f"cannot read TypeScript test source {path.name}"
    parsed_text, parser_error = _typescript_parser_output(path, text)
    if parsed_text is None:
        return set(), parser_error
    tokens = _typescript_tokens(parsed_text)
    if tokens is None:
        return set(), f"TypeScript tokenization failed for {path.name}"
    test_bindings, suite_bindings = _typescript_runner_bindings(tokens)
    hook_bindings = _typescript_hook_bindings(tokens)
    shadowed_ranges = _typescript_shadowed_function_ranges(
        tokens, test_bindings | suite_bindings
    )
    test_bindings -= _typescript_shadowed_bindings(tokens, test_bindings)
    suite_bindings -= _typescript_shadowed_bindings(tokens, suite_bindings)
    hook_bindings -= _typescript_shadowed_bindings(tokens, hook_bindings)
    callable_ranges = _typescript_callable_body_ranges(tokens)
    suite_callback_ranges = set(_typescript_suite_callback_ranges(tokens, suite_bindings))
    runtime_callable_ranges = set(callable_ranges) - suite_callback_ranges
    collection_control_error = _typescript_collection_control_error(
        tokens,
        runtime_callable_ranges,
        test_bindings,
        suite_bindings,
        path,
        hook_bindings=hook_bindings,
    )
    if collection_control_error is not None:
        return set(), collection_control_error
    disabled_ranges = _typescript_disabled_suite_ranges(tokens, suite_bindings)
    dead_branch_ranges, control_flow_resolved = _typescript_dead_branch_ranges(
        tokens, runtime_callable_ranges
    )
    if not control_flow_resolved:
        return set(), f"TypeScript registration control flow is unresolved for {path.name}"
    disabled_ranges.extend(dead_branch_ranges)
    focused_suite_ranges = {
        body_range
        for body_range in _typescript_focused_suite_ranges(tokens, suite_bindings)
        if not any(
            d_start <= body_range[0] and body_range[1] <= d_end
            for d_start, d_end in disabled_ranges
        )
    }
    registrations: list[tuple[str, bool]] = []
    index = 0
    while index < len(tokens):
        kind, value = tokens[index]
        if kind != "identifier" or value not in test_bindings:
            index += 1
            continue
        if any(start < index < end for start, end in disabled_ranges):
            index += 1
            continue
        if any(start < index < end for _, start, end in shadowed_ranges):
            index += 1
            continue
        containing_callables = {
            body_range
            for body_range in callable_ranges
            if body_range[0] < index < body_range[1]
        }
        if containing_callables - suite_callback_ranges:
            index += 1
            continue
        if index > 0 and tokens[index - 1] == ("punctuation", "."):
            index += 1
            continue
        cursor = index + 1
        focused_test = False
        if cursor < len(tokens) and tokens[cursor] == ("punctuation", "."):
            if cursor + 1 >= len(tokens) or tokens[cursor + 1] != ("identifier", "only"):
                index += 1
                continue
            focused_test = True
            cursor += 2
        if cursor + 1 < len(tokens) and tokens[cursor] == ("punctuation", "("):
            name_kind, name = tokens[cursor + 1]
            if name_kind == "string":
                inside_focused_suite = any(
                    start < index < end for start, end in focused_suite_ranges
                )
                registrations.append((name, focused_test or inside_focused_suite))
        index += 1
    focus_active = bool(focused_suite_ranges) or any(focused for _, focused in registrations)
    names = {
        name
        for name, focused in registrations
        if focused or not focus_active
    }
    return names, None


def _typescript_test_names(path: Path) -> set[str]:
    names, _ = _typescript_test_names_resolution(path)
    return names


def _typescript_test_selector_resolution(
    root: Path, path: Path, selector: str
) -> tuple[bool, str | None]:
    names, error = _typescript_test_names_resolution(path)
    if error is not None or selector not in names:
        return False, error
    runner_matches, runner_error = _typescript_package_runner_matches_source(root, path)
    if not runner_matches:
        return False, runner_error
    package_runner = _typescript_package_runner(root, path)
    if package_runner is None:
        return False, f"TypeScript test package has no supported test runner for {path.name}"
    resolved, execution_error = _typescript_exact_test_result(
        root, path, selector, package_runner[0]
    )
    if not resolved:
        return False, execution_error
    return True, None


def _typescript_test_selector_exists(root: Path, path: Path, selector: str) -> bool:
    resolved, _ = _typescript_test_selector_resolution(root, path, selector)
    return resolved


def _safe_file(root: Path, base: Path, reference: str) -> Path | None:
    if not reference or Path(reference).is_absolute():
        return None
    return _contained_regular_file(root, base / reference, reference)


def _cargo_workspace_manifests(root: Path) -> list[tuple[Path, dict[str, Any]]]:
    """Return regular, in-repository package manifests declared by the workspace."""
    root_manifest = _contained_regular_file(root, root / "Cargo.toml", "Cargo.toml")
    if root_manifest is None:
        return []
    try:
        root_document = tomllib.loads(root_manifest.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, tomllib.TOMLDecodeError):
        return []

    manifests = [root_manifest]
    workspace = root_document.get("workspace")
    members = workspace.get("members") if isinstance(workspace, dict) else None
    if isinstance(members, list):
        for member in members:
            if not isinstance(member, str) or Path(member).is_absolute() or ".." in Path(member).parts:
                continue
            for member_path in root.glob(member):
                manifests.append(member_path / "Cargo.toml")

    packages: list[tuple[Path, dict[str, Any]]] = []
    for manifest in dict.fromkeys(manifests):
        safe_manifest = _contained_regular_file(root, manifest, str(manifest))
        if safe_manifest is None:
            continue
        try:
            document = tomllib.loads(safe_manifest.read_text(encoding="utf-8"))
        except (OSError, UnicodeError, tomllib.TOMLDecodeError):
            continue
        if isinstance(document.get("package"), dict):
            packages.append((safe_manifest, document))
    return packages


def _cargo_package_manifest(root: Path, package: str) -> tuple[Path, dict[str, Any]] | None:
    for manifest, document in _cargo_workspace_manifests(root):
        package_table = document["package"]
        if package_table.get("name") == package:
            return manifest, document
    return None


def _cargo_test_source(root: Path, package: str, target: str) -> Path | None:
    package_entry = _cargo_package_manifest(root, package)
    if package_entry is None:
        return None
    manifest, document = package_entry
    manifest_dir = manifest.parent
    configured_tests = document.get("test")
    if isinstance(configured_tests, list):
        for entry in configured_tests:
            if not isinstance(entry, dict) or entry.get("name") != target:
                continue
            if entry.get("harness", True) is not True:
                return None
            configured_path = entry.get("path", f"tests/{target}.rs")
            if isinstance(configured_path, str):
                source = _safe_file(root, manifest_dir, configured_path)
                if source is not None:
                    return source
    for relative in (f"tests/{target}.rs", f"tests/{target}/main.rs"):
        source = _safe_file(root, manifest_dir, relative)
        if source is not None:
            return source
    return None


def _cargo_target_for_source(root: Path, source: Path) -> tuple[str, str] | None:
    try:
        resolved_source = source.resolve()
    except OSError:
        return None
    for manifest, document in _cargo_workspace_manifests(root):
        package_table = document["package"]
        package = package_table.get("name")
        if not isinstance(package, str) or not package:
            continue
        configured_tests = document.get("test")
        if isinstance(configured_tests, list):
            for entry in configured_tests:
                if not isinstance(entry, dict):
                    continue
                target = entry.get("name")
                if not isinstance(target, str):
                    continue
                configured_path = entry.get("path", f"tests/{target}.rs")
                if not isinstance(configured_path, str):
                    continue
                candidate = _safe_file(root, manifest.parent, configured_path)
                if candidate is not None:
                    try:
                        configured_source = candidate.resolve()
                    except OSError:
                        configured_source = None
                    if configured_source == resolved_source:
                        if entry.get("harness", True) is not True:
                            return None
                        return package, target
        tests_dir = manifest.parent / "tests"
        try:
            relative = resolved_source.relative_to(tests_dir.resolve())
        except (OSError, ValueError):
            continue
        if len(relative.parts) == 1 and relative.suffix == ".rs":
            return package, relative.stem
        if len(relative.parts) == 2 and relative.name == "main.rs":
            return package, relative.parts[0]
    return None


def _cargo_listing_timeout_seconds() -> int:
    value = os.environ.get("TERMINALQ_CARGO_LIST_TIMEOUT_SECONDS", "120")
    try:
        timeout = int(value)
    except ValueError:
        return 120
    return timeout if 1 <= timeout <= 600 else 120


@contextlib.contextmanager
def _isolated_cargo_target(root: Path):
    """Yield a checker-owned, nofollow-validated Cargo target directory."""
    root_path = Path(os.path.abspath(root))
    cache = _RUNNER_EXECUTION_CACHE.get()
    cache_key = ("cargo-target", str(root_path))
    state = cache.get(cache_key) if cache is not None else None
    temporary: tempfile.TemporaryDirectory[str] | None = None
    target: Path | None = None
    owned = False

    if (
        isinstance(state, tuple)
        and len(state) == 2
        and isinstance(state[0], tempfile.TemporaryDirectory)
        and isinstance(state[1], Path)
    ):
        temporary, target = state
    else:
        try:
            root_metadata = os.lstat(root_path)
            if stat.S_ISLNK(root_metadata.st_mode) or not stat.S_ISDIR(root_metadata.st_mode):
                yield None
                return
            temporary = tempfile.TemporaryDirectory(
                prefix=".terminalq-cargo-target-", dir=root_path
            )
            target = Path(temporary.name)
            target_metadata = os.lstat(target)
            if (
                stat.S_ISLNK(target_metadata.st_mode)
                or not stat.S_ISDIR(target_metadata.st_mode)
                or target.parent != root_path
            ):
                temporary.cleanup()
                yield None
                return
        except OSError:
            if temporary is not None:
                temporary.cleanup()
            yield None
            return
        if cache is None:
            owned = True
        else:
            cache[cache_key] = (temporary, target)

    try:
        assert target is not None
        metadata = os.lstat(target)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            target = None
    except OSError:
        target = None
    try:
        yield target
    finally:
        if owned and temporary is not None:
            temporary.cleanup()


def _cleanup_runner_execution_cache(cache: dict[tuple[str, str], Any]) -> None:
    for key, state in list(cache.items()):
        if (
            key[0] == "cargo-target"
            and isinstance(state, tuple)
            and state
            and isinstance(state[0], tempfile.TemporaryDirectory)
        ):
            cache.pop(key, None)
            try:
                state[0].cleanup()
            except OSError:
                pass


@contextlib.contextmanager
def _isolated_cargo_working_directory(root: Path):
    """Yield a cwd whose ancestor chain has no candidate-writable directory.

    Cargo reads ``.cargo/config.toml`` hierarchically from its invocation cwd
    and every parent. A temporary directory under a user-writable temp root is
    still unsafe: candidate build scripts can write ``.cargo/config.toml`` into
    that shared ancestor and inject a fake ``[target.*] runner`` for later
    invocations. Use the non-writable filesystem root instead, whose only
    ancestor is itself and cannot receive candidate Cargo configuration.
    """
    try:
        resolved_root = root.resolve()
        isolated = Path("/")
        resolved_isolated = isolated.resolve()
        if resolved_root == resolved_isolated:
            yield None
            return
        metadata = os.lstat(isolated)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            yield None
            return
        if os.access(isolated, os.W_OK):
            yield None
            return
        for ancestor in (isolated, *isolated.parents):
            for config_name in ("config.toml", "config"):
                if os.path.lexists(ancestor / ".cargo" / config_name):
                    yield None
                    return
        yield isolated
    except OSError:
        yield None
        return


_RUST_HOST_TRIPLE: str | None = None


def _platform_host_target_triple() -> str | None:
    machine = platform.machine().lower()
    arch = {
        "x86_64": "x86_64",
        "amd64": "x86_64",
        "aarch64": "aarch64",
        "arm64": "aarch64",
        "i386": "i686",
        "i686": "i686",
        "armv7l": "armv7",
    }.get(machine)
    if arch is None:
        return None
    if sys.platform.startswith("linux"):
        return f"{arch}-unknown-linux-gnu"
    if sys.platform == "darwin":
        return f"{arch}-apple-darwin"
    if sys.platform.startswith("win"):
        return f"{arch}-pc-windows-msvc"
    return None


def _rust_host_target_triple() -> str | None:
    global _RUST_HOST_TRIPLE
    if _RUST_HOST_TRIPLE is not None:
        return _RUST_HOST_TRIPLE
    triple: str | None = None
    try:
        completed = subprocess.run(
            ["rustc", "-vV"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if completed.returncode == 0:
            for line in completed.stdout.splitlines():
                if line.startswith("host:"):
                    candidate = line.split(":", 1)[1].strip()
                    if re.fullmatch(r"[A-Za-z0-9_.-]+", candidate):
                        triple = candidate
                        break
    except (OSError, subprocess.SubprocessError):
        triple = None
    if triple is None:
        triple = _platform_host_target_triple()
    if triple is not None:
        _RUST_HOST_TRIPLE = triple
    return triple


def _cargo_configuration_arguments(environment: dict[str, str]) -> list[str]:
    """Force trusted runner, compiler and gate environment over Cargo config."""
    arguments: list[str] = []
    env_binary = shutil.which("env") or "/usr/bin/env"
    triple = _rust_host_target_triple()
    if triple is not None:
        arguments.extend(
            [
                "--config",
                f"target.{triple}.runner={json.dumps(env_binary)}",
                "--config",
                f"target.{triple}.rustflags=[]",
            ]
        )
    rustc = shutil.which("rustc")
    if rustc is not None:
        arguments.extend(["--config", f"build.rustc={json.dumps(rustc)}"])
    rustdoc = shutil.which("rustdoc")
    if rustdoc is not None:
        arguments.extend(["--config", f"build.rustdoc={json.dumps(rustdoc)}"])
    for key in ("build.rustc-wrapper", "build.rustc-workspace-wrapper"):
        arguments.extend(["--config", f"{key}={json.dumps(env_binary)}"])
    arguments.extend(["--config", "build.rustflags=[]"])
    for variable in (
        "PATH",
        "TERMINALQ_TRACEABILITY_ROOT",
        "TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS",
    ):
        value = environment.get(variable)
        if isinstance(value, str) and value:
            arguments.extend(
                [
                    "--config",
                    f"env.{variable}.value={json.dumps(value)}",
                    "--config",
                    f"env.{variable}.force=true",
                ]
            )
    return arguments


def _cargo_listed_tests(
    root_text: str, package: str, target: str, ignored_only: bool
) -> tuple[frozenset[str] | None, str | None]:
    """Ask the compiled libtest harness for exact test names.

    Cargo/rustc performs the Rust parsing, so comments, lifetimes, attributes,
    modules, and disabled tests have their real language semantics rather than
    being approximated with a source regex. The invocation runs outside the
    candidate repository so repository Cargo config cannot select a runner.
    """
    root_path = Path(os.path.abspath(root_text))
    with _isolated_cargo_target(root_path) as target_directory:
        if target_directory is None:
            return None, f"cargo test target directory is unsafe for package {package!r}"
        with _isolated_cargo_working_directory(root_path) as cargo_cwd:
            if cargo_cwd is None:
                return None, f"cargo test working directory is unsafe for package {package!r}"
            environment = os.environ.copy()
            environment["CARGO_NET_OFFLINE"] = "true"
            environment["CARGO_TARGET_DIR"] = str(target_directory)
            command = [
                "cargo",
                "test",
                *_cargo_configuration_arguments(environment),
                "--locked",
                "--manifest-path",
                str(root_path / "Cargo.toml"),
                "-p",
                package,
                "--test",
                target,
                "--",
                "--list",
            ]
            if ignored_only:
                command.append("--ignored")
            timeout = _cargo_listing_timeout_seconds()
            try:
                completed = subprocess.run(
                    command,
                    cwd=cargo_cwd,
                    env=environment,
                    capture_output=True,
                    text=True,
                    timeout=timeout,
                    check=False,
                )
            except subprocess.TimeoutExpired:
                return None, (
                    f"cargo test listing timed out after {timeout} seconds for "
                    f"package {package!r} target {target!r}"
                )
            except OSError as exc:
                return None, f"cargo test listing could not start: {exc.__class__.__name__}"
            except subprocess.SubprocessError as exc:
                return None, f"cargo test listing failed: {exc.__class__.__name__}"
    if completed.returncode != 0:
        return None, (
            f"cargo test listing exited {completed.returncode} for "
            f"package {package!r} target {target!r}"
        )
    names = {
        line.removesuffix(": test")
        for line in completed.stdout.splitlines()
        if line.endswith(": test")
    }
    return frozenset(names), None


def _cargo_active_tests(
    root: Path, package: str, target: str
) -> tuple[set[str] | None, str | None]:
    all_tests, all_error = _cargo_listed_tests(str(root.resolve()), package, target, False)
    if all_tests is None:
        return None, all_error
    ignored_tests, ignored_error = _cargo_listed_tests(str(root.resolve()), package, target, True)
    if ignored_tests is None:
        return None, ignored_error
    return set(all_tests - ignored_tests), None


def _rust_test_selector_resolution(
    root: Path, source: Path, selector: str
) -> tuple[bool, str | None]:
    target = _cargo_target_for_source(root, source)
    if target is None:
        return False, None
    package, target_name = target
    active_tests, error = _cargo_active_tests(root, package, target_name)
    if active_tests is None:
        return False, error
    if selector not in active_tests:
        return False, None
    if not _rust_exact_test_passes(root, source, selector):
        return False, f"Rust test did not pass under libtest runner for {source.name}"
    return True, None


def _rust_test_selector_exists(root: Path, source: Path, selector: str) -> bool:
    resolved, _ = _rust_test_selector_resolution(root, source, selector)
    return resolved


def _rust_source_views(text: str) -> tuple[str, str] | None:
    """Return comment-free and structure-only Rust source views.

    Lifetimes such as ``'a`` are intentionally left as code; only a complete
    character literal is consumed as a quoted token.
    """
    comment_free = list(text)
    structural = list(text)

    def blank(target: list[str], start: int, end: int) -> None:
        for offset in range(start, end):
            if target[offset] not in {"\n", "\r"}:
                target[offset] = " "

    index = 0
    while index < len(text):
        if text.startswith("//", index):
            end = text.find("\n", index + 2)
            end = len(text) if end < 0 else end
            blank(comment_free, index, end)
            blank(structural, index, end)
            index = end
            continue
        if text.startswith("/*", index):
            depth = 1
            cursor = index + 2
            while cursor < len(text) and depth:
                if text.startswith("/*", cursor):
                    depth += 1
                    cursor += 2
                elif text.startswith("*/", cursor):
                    depth -= 1
                    cursor += 2
                else:
                    cursor += 1
            if depth:
                return None
            blank(comment_free, index, cursor)
            blank(structural, index, cursor)
            index = cursor
            continue

        raw = re.match(r"(?:br|r)(?P<hashes>#{0,16})\"", text[index:])
        if raw is not None:
            hashes = raw.group("hashes")
            close = '"' + hashes
            end = text.find(close, index + raw.end())
            if end < 0:
                return None
            end += len(close)
            blank(structural, index, end)
            index = end
            continue

        if text[index] == '"':
            cursor = index + 1
            while cursor < len(text):
                if text[cursor] == "\\":
                    cursor += 2
                    continue
                if text[cursor] == '"':
                    cursor += 1
                    break
                cursor += 1
            else:
                return None
            blank(structural, index, cursor)
            index = cursor
            continue

        if text[index] == "'":
            char_end = _rust_scan_char(text, index)
            if char_end is not None:
                blank(structural, index, char_end)
                index = char_end
                continue

        index += 1
    return "".join(comment_free), "".join(structural)


def _rust_selected_test_body(text: str, selector: str) -> str | None:
    views = _rust_source_views(text)
    if views is None:
        return None
    comment_free, structural = views
    leaf = selector.rsplit("::", 1)[-1]
    if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", leaf) is None:
        return None
    matches = list(re.finditer(rf"\bfn\s+{re.escape(leaf)}\s*\(", structural))
    if len(matches) != 1:
        return None
    opening = structural.find("{", matches[0].end())
    if opening < 0:
        return None
    depth = 0
    closing: int | None = None
    for index in range(opening, len(structural)):
        if structural[index] == "{":
            depth += 1
        elif structural[index] == "}":
            depth -= 1
            if depth == 0:
                closing = index
                break
    if closing is None:
        return None
    return comment_free[opening + 1 : closing]


def _controlled_runner_environment(root: Path | None = None) -> dict[str, str]:
    environment = os.environ.copy()
    environment.pop("NODE_OPTIONS", None)
    environment.pop("NODE_PATH", None)
    environment["CARGO_NET_OFFLINE"] = "true"
    if root is not None:
        environment["TERMINALQ_TRACEABILITY_ROOT"] = str(root)
    evidence = _ACTIVE_PYTEST_EVIDENCE.get()
    controlled = evidence.get("controlled_results") if isinstance(evidence, dict) else {}
    environment["TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS"] = json.dumps(
        controlled if isinstance(controlled, dict) else {}, sort_keys=True
    )
    return environment


def _cached_runner_execution(kind: str, key: str, execute: Any) -> bool:
    cache = _RUNNER_EXECUTION_CACHE.get()
    cache_key = (kind, key)
    if cache is not None and cache_key in cache:
        return cache[cache_key]
    result = bool(execute())
    if cache is not None:
        cache[cache_key] = result
    return result


def _rust_exact_test_passes(root: Path, source: Path, selector: str) -> bool:
    target = _cargo_target_for_source(root, source)
    if target is None:
        return False
    package, target_name = target

    def execute() -> bool:
        timeout = _cargo_listing_timeout_seconds()
        resolved_root = Path(os.path.abspath(root))
        with _isolated_cargo_target(resolved_root) as target_directory:
            if target_directory is None:
                return False
            with _isolated_cargo_working_directory(resolved_root) as cargo_cwd:
                if cargo_cwd is None:
                    return False
                environment = _controlled_runner_environment(resolved_root)
                environment["CARGO_TARGET_DIR"] = str(target_directory)
                try:
                    completed = subprocess.run(
                        [
                            "cargo",
                            "test",
                            *_cargo_configuration_arguments(environment),
                            "--locked",
                            "--manifest-path",
                            str(resolved_root / "Cargo.toml"),
                            "-p",
                            package,
                            "--test",
                            target_name,
                            selector,
                            "--",
                            "--exact",
                        ],
                        cwd=cargo_cwd,
                        env=environment,
                        capture_output=True,
                        text=True,
                        timeout=timeout,
                        check=False,
                    )
                except (OSError, subprocess.SubprocessError):
                    return False
        output = completed.stdout + "\n" + completed.stderr
        return (
            completed.returncode == 0
            and re.search(r"(?m)^running 1 test$", output) is not None
            and re.search(
                rf"(?m)^test {re.escape(selector)}(?: - should panic)? \.\.\. ok$",
                output,
            )
            is not None
            and re.search(
                r"test result: ok\.\s+1 passed;\s+0 failed;\s+0 ignored", output
            )
            is not None
        )

    return _cached_runner_execution("rust", f"{source}:{selector}", execute)


def _typescript_runner_modules(tokens: list[tuple[str, str]]) -> set[str]:
    modules: set[str] = set()
    for index, token in enumerate(tokens[:-1]):
        if token == ("identifier", "from") and tokens[index + 1][0] == "string":
            module = tokens[index + 1][1]
            if module in TYPESCRIPT_TEST_RUNNERS:
                modules.add(module)
    return modules


def _test_script_runner_module(script: str) -> str | None:
    if re.search(r"(?:&&|\|\||[;|><])", script):
        return None
    try:
        tokens = shlex.split(script)
    except ValueError:
        return None
    if not tokens or any(token in {"--help", "-h", "--version", "-v"} for token in tokens[1:]):
        return None
    executable = Path(tokens[0]).name
    if executable == "vitest" and tokens in (["vitest"], ["vitest", "run"], ["vitest", "--run"]):
        return "vitest"
    if executable == "jest" and tokens == ["jest"]:
        return "@jest/globals"
    if executable == "node" and tokens == [tokens[0], "--test"]:
        return "node:test"
    return None


def _typescript_package_runner_details(
    root: Path, source: Path
) -> tuple[str, Path, list[str]] | None:
    for directory in (source.parent, *source.parents):
        try:
            directory.relative_to(root)
        except ValueError:
            break
        package_json = _contained_regular_file(root, directory / "package.json", "package.json")
        if package_json is None:
            if directory == root:
                break
            continue
        try:
            document = json.loads(
                package_json.read_text(encoding="utf-8"),
                object_pairs_hook=_unique_json_object,
                parse_constant=_reject_json_constant,
            )
        except (OSError, UnicodeError, ValueError):
            return None
        scripts = document.get("scripts") if isinstance(document, dict) else None
        script = scripts.get("test") if isinstance(scripts, dict) else None
        module = _test_script_runner_module(script) if isinstance(script, str) else None
        if module is None:
            return None
        try:
            script_tokens = shlex.split(script)
        except ValueError:
            return None
        return module, package_json, script_tokens[1:]
    return None


def _typescript_package_runner(root: Path, source: Path) -> tuple[str, Path] | None:
    details = _typescript_package_runner_details(root, source)
    if details is None:
        return None
    module, package_json, _ = details
    return module, package_json


def _typescript_package_runner_matches_source(
    root: Path, source: Path
) -> tuple[bool, str | None]:
    package_runner = _typescript_package_runner(root, source)
    if package_runner is None:
        return False, f"TypeScript test package has no supported test runner for {source.name}"
    expected_runner, _ = package_runner
    try:
        source_text = source.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return False, f"cannot read TypeScript test source {source.name}"
    parsed_source, parser_error = _typescript_parser_output(source, source_text)
    if parsed_source is None:
        return False, parser_error
    source_tokens = _typescript_tokens(parsed_source)
    if source_tokens is None:
        return False, f"TypeScript tokenization failed for {source.name}"
    imported_runners = _typescript_runner_modules(source_tokens)
    if imported_runners != {expected_runner}:
        return False, f"TypeScript test runner does not match package test script for {source.name}"
    return True, None


def _typescript_selected_test_body(
    path: Path, selector: str
) -> tuple[list[tuple[str, str]], str, set[str]] | None:
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return None
    parsed, error = _typescript_parser_output(path, text)
    if parsed is None or error is not None:
        return None
    tokens = _typescript_tokens(parsed)
    if tokens is None:
        return None
    test_bindings, suite_bindings = _typescript_runner_bindings(tokens)
    disabled_ranges = _typescript_disabled_suite_ranges(tokens, suite_bindings)
    modules = _typescript_runner_modules(tokens)
    if len(modules) != 1:
        return None
    read_bindings = _typescript_fs_read_bindings(tokens)
    read_bindings -= _typescript_shadowed_bindings(tokens, read_bindings)
    candidates: list[list[tuple[str, str]]] = []
    for index, token in enumerate(tokens):
        if token[0] != "identifier" or token[1] not in test_bindings:
            continue
        if any(start < index < end for start, end in disabled_ranges):
            continue
        cursor = index + 1
        if cursor + 1 < len(tokens) and tokens[cursor : cursor + 2] == [
            ("punctuation", "."),
            ("identifier", "only"),
        ]:
            cursor += 2
        if cursor >= len(tokens) or tokens[cursor] != ("punctuation", "("):
            continue
        close_call = _matching_typescript_token(tokens, cursor, "(", ")")
        if close_call is None or cursor + 1 >= close_call:
            continue
        if tokens[cursor + 1] != ("string", selector):
            continue
        arrow = next(
            (
                offset
                for offset in range(cursor + 2, close_call - 1)
                if tokens[offset : offset + 2]
                == [("punctuation", "="), ("punctuation", ">")]
            ),
            None,
        )
        if arrow is None:
            continue
        body_open = arrow + 2
        if body_open >= close_call or tokens[body_open] != ("punctuation", "{"):
            continue
        body_close = _matching_typescript_token(tokens, body_open, "{", "}")
        if body_close is None or body_close > close_call:
            continue
        candidates.append(tokens[body_open + 1 : body_close])
    if len(candidates) != 1:
        return None
    return candidates[0], next(iter(modules)), read_bindings


def _typescript_runner_timeout_seconds() -> int:
    value = os.environ.get("TERMINALQ_TYPESCRIPT_RUNNER_TIMEOUT_SECONDS", "120")
    try:
        timeout = int(value)
    except ValueError:
        return 120
    return timeout if 1 <= timeout <= 600 else 120


def _typescript_installed_runner(
    root: Path, package_json: Path, module: str
) -> tuple[bool, Path | None, str | None]:
    package_name = TYPESCRIPT_RUNNER_PACKAGES.get(module)
    if package_name is None:
        return True, None, None
    package_label = package_json.parent.name
    try:
        package_document = json.loads(
            package_json.read_text(encoding="utf-8"),
            object_pairs_hook=_unique_json_object,
            parse_constant=_reject_json_constant,
        )
    except (OSError, UnicodeError, ValueError):
        return False, None, f"TypeScript package manifest is invalid for {package_label}"
    if not isinstance(package_document, dict):
        return False, None, f"TypeScript package manifest is invalid for {package_label}"
    declared = False
    for field in ("dependencies", "devDependencies"):
        table = package_document.get(field)
        if (
            isinstance(table, dict)
            and isinstance(table.get(package_name), str)
            and table[package_name].strip()
        ):
            declared = True
            break
    if not declared:
        return (
            False,
            None,
            f"TypeScript runner {package_name} is not declared for {package_label}",
        )
    installed_dir = package_json.parent / "node_modules" / package_name
    installed_manifest = _contained_regular_file(
        root, installed_dir / "package.json", f"installed {package_name} manifest"
    )
    if installed_manifest is None:
        for directory in package_json.parent.parents:
            try:
                directory.relative_to(root)
            except ValueError:
                break
            candidate_dir = directory / "node_modules" / package_name
            candidate_manifest = _contained_regular_file(
                root,
                candidate_dir / "package.json",
                f"installed {package_name} manifest",
            )
            if candidate_manifest is not None:
                installed_dir = candidate_dir
                installed_manifest = candidate_manifest
                break
    if installed_manifest is None:
        return (
            False,
            None,
            f"TypeScript runner {package_name} is not installed for {package_label}",
        )
    try:
        installed_document = json.loads(
            installed_manifest.read_text(encoding="utf-8"),
            object_pairs_hook=_unique_json_object,
            parse_constant=_reject_json_constant,
        )
    except (OSError, UnicodeError, ValueError):
        return (
            False,
            None,
            f"TypeScript runner {package_name} manifest is invalid for {package_label}",
        )
    if (
        not isinstance(installed_document, dict)
        or installed_document.get("name") != package_name
    ):
        return (
            False,
            None,
            f"TypeScript runner {package_name} manifest is invalid for {package_label}",
        )
    bin_value = installed_document.get("bin")
    bin_path: str | None = None
    if isinstance(bin_value, str):
        bin_path = bin_value
    elif isinstance(bin_value, dict):
        candidate = bin_value.get(package_name)
        if isinstance(candidate, str):
            bin_path = candidate
    if not bin_path:
        return (
            False,
            None,
            f"TypeScript runner {package_name} has no executable entry for {package_label}",
        )
    bin_file = _safe_file(root, installed_dir, bin_path)
    if bin_file is None:
        return (
            False,
            None,
            f"TypeScript runner {package_name} executable is unsafe for {package_label}",
        )
    return True, bin_file, None


_TYPESCRIPT_GATE_LOADER = """import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { pathToFileURL } from "node:url";

const shim = process.env.TERMINALQ_GATE_TS_SHIM;
const originalSource = process.env.TERMINALQ_GATE_TS_ORIGINAL_SOURCE;
const transformedSource = process.env.TERMINALQ_GATE_TS_TRANSFORMED_SOURCE;
delete process.env.TERMINALQ_GATE_TS_SHIM;
delete process.env.TERMINALQ_GATE_TS_ORIGINAL_SOURCE;
delete process.env.TERMINALQ_GATE_TS_TRANSFORMED_SOURCE;
if (typeof shim !== "string" || !shim) {
  throw new Error("gate TypeScript shim is unavailable");
}
const shimUrl = pathToFileURL(path.resolve(shim)).href;
const originalUrl =
  typeof originalSource === "string" && originalSource
    ? pathToFileURL(path.resolve(originalSource)).href
    : "";
const transformedCode =
  originalUrl && typeof transformedSource === "string" && transformedSource
    ? fs.readFileSync(transformedSource, "utf8")
    : null;
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "vitest" || specifier === "@jest/globals") {
      return { url: shimUrl, shortCircuit: true };
    }
    if (originalUrl && specifier === originalUrl) {
      return { url: originalUrl, format: "module", shortCircuit: true };
    }
    return nextResolve(specifier, context);
  },
  load(url, context, nextLoad) {
    if (originalUrl && transformedCode !== null && url === originalUrl) {
      return { format: "module", source: transformedCode, shortCircuit: true };
    }
    return nextLoad(url, context);
  },
});
"""

_TYPESCRIPT_GATE_SHIM = """import { isDeepStrictEqual } from "node:util";

const registry = (globalThis.__terminalqGateTests ??= []);
const suites = (globalThis.__terminalqGateSuites ??= []);
let skipDepth = 0;
let onlyDepth = 0;

function fullName(name) {
  const prefix = suites.join(" ");
  return prefix ? `${prefix} ${name}` : name;
}

function registerTest(name, fn, baseMode) {
  let mode = baseMode;
  if (skipDepth > 0 && (mode === "test" || mode === "only")) {
    mode = "skip";
  } else if (onlyDepth > 0 && mode === "test") {
    mode = "only";
  }
  registry.push({
    name,
    fn,
    mode,
    fullName: fullName(name),
    suitePath: [...suiteIds],
  });
}

export function test(name, fn) {
  registerTest(name, fn, "test");
}
export const it = test;
test.skip = (name, fn) => {
  registerTest(name, fn, "skip");
};
test.todo = (name) => {
  registerTest(name, undefined, "todo");
};
test.only = (name, fn) => {
  registerTest(name, fn, "only");
};
test.skipIf = (condition) => (condition ? test.skip : test);
test.runIf = (condition) => (condition ? test : test.skip);
test.only.skip = test.skip;
test.skip.only = test.skip;
test.only.skipIf = (condition) => (condition ? test.skip : test.only);
test.only.runIf = (condition) => (condition ? test.only : test.skip);
test.skip.skipIf = () => test.skip;
test.skip.runIf = () => test.skip;
test.concurrent = test;
test.sequential = test;

const suiteIds = (globalThis.__terminalqGateSuiteIds ??= []);
let nextSuiteId = 1;

function runSuite(name, fn, { skipped = false, focused = false } = {}) {
  const suiteId = nextSuiteId++;
  suites.push(name);
  suiteIds.push(suiteId);
  if (skipped) {
    skipDepth += 1;
  }
  if (focused) {
    onlyDepth += 1;
  }
  try {
    if (typeof fn === "function") {
      fn();
    }
  } finally {
    if (focused) {
      onlyDepth -= 1;
    }
    if (skipped) {
      skipDepth -= 1;
    }
    suiteIds.pop();
    suites.pop();
  }
}

export function describe(name, fn) {
  runSuite(name, fn);
}
describe.skip = (name, fn) => {
  runSuite(name, fn, { skipped: true });
};
describe.only = (name, fn) => {
  runSuite(name, fn, { focused: true });
};
describe.skipIf = (condition) => (condition ? describe.skip : describe);
describe.runIf = (condition) => (condition ? describe : describe.skip);
describe.only.skip = describe.skip;
describe.skip.only = describe.skip;
describe.only.skipIf = (condition) => (condition ? describe.skip : describe.only);
describe.only.runIf = (condition) => (condition ? describe.only : describe.skip);
describe.skip.skipIf = () => describe.skip;
describe.skip.runIf = () => describe.skip;
describe.concurrent = describe;
describe.sequential = describe;

function failure(message) {
  throw new Error(message);
}

function makeMatchers(actual, negated) {
  const check = (condition, message) => {
    if (negated ? condition : !condition) {
      failure(message);
    }
  };
  return {
    toBe(expected) {
      check(Object.is(actual, expected), `expected ${String(actual)} to be ${String(expected)}`);
    },
    toEqual(expected) {
      check(isDeepStrictEqual(actual, expected), "expected values to be deeply equal");
    },
    toStrictEqual(expected) {
      check(isDeepStrictEqual(actual, expected), "expected values to be strictly equal");
    },
    toContain(expected) {
      let contained = false;
      if (typeof actual === "string") {
        contained = actual.includes(String(expected));
      } else if (Array.isArray(actual)) {
        contained = actual.some((item) => isDeepStrictEqual(item, expected));
      }
      check(contained, "expected value to contain the target");
    },
    toMatch(expected) {
      const pattern = expected instanceof RegExp ? expected : new RegExp(String(expected));
      check(pattern.test(String(actual)), "expected value to match the pattern");
    },
    toHaveLength(expected) {
      check(actual != null && actual.length === expected, "expected value to have the requested length");
    },
    toBeTruthy() {
      check(Boolean(actual), "expected value to be truthy");
    },
    toBeFalsy() {
      check(!actual, "expected value to be falsy");
    },
    toBeNull() {
      check(actual === null, "expected value to be null");
    },
    toBeUndefined() {
      check(actual === undefined, "expected value to be undefined");
    },
    toBeDefined() {
      check(actual !== undefined, "expected value to be defined");
    },
    toThrow(expected) {
      let thrown = null;
      try {
        actual();
      } catch (error) {
        thrown = error;
      }
      let matched = thrown !== null;
      if (matched && expected instanceof RegExp) {
        matched = expected.test(thrown instanceof Error ? thrown.message : String(thrown));
      } else if (matched && typeof expected === "string") {
        matched = String(thrown instanceof Error ? thrown.message : thrown).includes(expected);
      }
      check(matched, "expected callable to throw");
    },
    toBeGreaterThan(expected) {
      check(actual > expected, `expected ${String(actual)} to be greater than ${String(expected)}`);
    },
    toBeLessThan(expected) {
      check(actual < expected, `expected ${String(actual)} to be less than ${String(expected)}`);
    },
    toHaveProperty(name) {
      const parts = String(name).split(".");
      let current = actual;
      for (const part of parts) {
        if (current == null || !(part in Object(current))) {
          check(false, `expected value to have property ${String(name)}`);
          return;
        }
        current = current[part];
      }
      check(true, "");
    },
  };
}

export function expect(actual) {
  const positive = makeMatchers(actual, false);
  positive.not = makeMatchers(actual, true);
  return positive;
}

export function assert(value, message = "assertion failed") {
  if (!value) {
    failure(message);
  }
}
assert.ok = assert;
assert.equal = (left, right, message = "values are not equal") => {
  if (left != right) {
    failure(message);
  }
};
assert.strictEqual = (left, right, message = "values are not strictly equal") => {
  if (!Object.is(left, right)) {
    failure(message);
  }
};
assert.deepEqual = (left, right, message = "values are not deeply equal") => {
  if (!isDeepStrictEqual(left, right)) {
    failure(message);
  }
};
assert.fail = (message = "assertion failed") => {
  failure(message);
};

export function beforeEach(fn) {
  if (skipDepth === 0) {
    (globalThis.__terminalqGateBeforeEach ??= []).push({
      fn,
      suitePath: [...suiteIds],
    });
  }
}
export function afterEach(fn) {
  if (skipDepth === 0) {
    (globalThis.__terminalqGateAfterEach ??= []).push({
      fn,
      suitePath: [...suiteIds],
    });
  }
}
export function beforeAll(fn) {
  if (skipDepth === 0) {
    (globalThis.__terminalqGateBeforeAll ??= []).push({
      fn,
      suitePath: [...suiteIds],
    });
  }
}
export function afterAll(fn) {
  if (skipDepth === 0) {
    (globalThis.__terminalqGateAfterAll ??= []).push({
      fn,
      suitePath: [...suiteIds],
    });
  }
}
export const jest = {};
"""

_TYPESCRIPT_GATE_RUNNER = """import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const writeFileSync = fs.writeFileSync;

const sourceArgument = process.argv[2];
const selector = process.argv[3];
const moduleKind = process.argv[4] ?? "";
const originalSource = process.argv[5] ?? sourceArgument;
const reportPath = process.env.TERMINALQ_GATE_TS_REPORT;
delete process.env.TERMINALQ_GATE_TS_REPORT;
delete process.env.TERMINALQ_GATE_TS_SHIM;
process.argv = [process.argv[0], process.argv[1]];

const source = path.resolve(process.cwd(), sourceArgument);
const original = path.resolve(process.cwd(), originalSource);
const registry = (globalThis.__terminalqGateTests ??= []);
let importError = "";
let passed = false;
let failureMessage = "";
let matchedFullName = selector;

if (!reportPath || !sourceArgument || !selector || !moduleKind) {
  process.exit(2);
}

try {
  await import(pathToFileURL(source).href);
} catch (error) {
  importError = error instanceof Error ? error.message : String(error);
}

const allMatches = registry.filter((entry) => entry.name === selector);
const focusActive = registry.some((entry) => entry.mode === "only");
const activeMatches = allMatches.filter((entry) =>
  focusActive ? entry.mode === "only" : entry.mode === "test"
);
if (!importError && activeMatches.length === 1) {
  const entry = activeMatches[0];
  matchedFullName = entry.fullName || selector;
  if (typeof entry.fn !== "function") {
    failureMessage = "selected test is disabled or has no implementation";
  } else {
    try {
      const targetSuitePath = Array.isArray(entry.suitePath) ? entry.suitePath : [];
      const matchesSuite = (hook) => {
        const hookPath = Array.isArray(hook?.suitePath) ? hook.suitePath : [];
        return (
          hookPath.length <= targetSuitePath.length &&
          hookPath.every((id, index) => targetSuitePath[index] === id)
        );
      };
      const beforeAll = (globalThis.__terminalqGateBeforeAll ?? [])
        .filter(matchesSuite)
        .sort((a, b) => (a.suitePath?.length ?? 0) - (b.suitePath?.length ?? 0));
      const afterAll = (globalThis.__terminalqGateAfterAll ?? [])
        .filter(matchesSuite)
        .reverse()
        .sort((a, b) => (b.suitePath?.length ?? 0) - (a.suitePath?.length ?? 0));
      const beforeEach = (globalThis.__terminalqGateBeforeEach ?? [])
        .filter(matchesSuite)
        .sort((a, b) => (a.suitePath?.length ?? 0) - (b.suitePath?.length ?? 0));
      const afterEach = (globalThis.__terminalqGateAfterEach ?? [])
        .filter(matchesSuite)
        .reverse()
        .sort((a, b) => (b.suitePath?.length ?? 0) - (a.suitePath?.length ?? 0));
      try {
        for (const hook of beforeAll) {
          await hook.fn();
        }
        try {
          for (const hook of beforeEach) {
            await hook.fn();
          }
          await entry.fn();
          passed = true;
        } finally {
          for (const hook of afterEach) {
            await hook.fn();
          }
        }
      } finally {
        for (const hook of afterAll) {
          await hook.fn();
        }
      }
    } catch (error) {
      passed = false;
      failureMessage = error instanceof Error ? error.message : String(error);
    }
  }
} else if (!importError) {
  if (activeMatches.length === 0) {
    failureMessage =
      allMatches.length > 0
        ? "selected test is disabled or has no implementation"
        : "selected test was not registered";
  } else {
    failureMessage = "selected test was registered more than once";
  }
}

const report = {
  success: passed,
  numTotalTests: 1,
  numPassedTests: passed ? 1 : 0,
  numFailedTests: passed ? 0 : 1,
  numPendingTests: 0,
  testResults: [
    {
      name: original,
      status: passed ? "passed" : "failed",
      message: passed ? "" : importError || failureMessage || "controlled failure",
      assertionResults: [
        {
          title: selector,
          fullName: matchedFullName,
          status: passed ? "passed" : "failed",
          failureMessages: passed ? [] : [importError || failureMessage || "controlled failure"],
        },
      ],
    },
  ],
};
writeFileSync(reportPath, JSON.stringify(report));
process.exitCode = passed ? 0 : 1;
"""


def _typescript_runner_report_passes(
    report_path: Path, source: Path, package_dir: Path, selector: str
) -> bool:
    try:
        metadata = os.lstat(report_path)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            return False
        report = json.loads(
            report_path.read_text(encoding="utf-8"),
            object_pairs_hook=_unique_json_object,
            parse_constant=_reject_json_constant,
        )
    except (OSError, UnicodeError, ValueError):
        return False
    if not isinstance(report, dict) or report.get("success") is not True:
        return False
    if report.get("numFailedTests") != 0 or report.get("numPassedTests") != 1:
        return False
    suites = report.get("testResults")
    if not isinstance(suites, list) or not suites:
        return False
    source_real = os.path.realpath(source)
    matched_source = False
    passed_assertions: list[tuple[Any, Any]] = []
    for suite in suites:
        if not isinstance(suite, dict) or suite.get("status") == "failed":
            return False
        name = suite.get("name")
        if isinstance(name, str):
            candidate = Path(name)
            if not candidate.is_absolute():
                candidate = package_dir / candidate
            try:
                if os.path.realpath(candidate) == source_real:
                    matched_source = True
            except OSError:
                pass
        assertions = suite.get("assertionResults")
        if not isinstance(assertions, list) or not assertions:
            return False
        for assertion in assertions:
            if not isinstance(assertion, dict):
                return False
            status = assertion.get("status")
            if status == "failed":
                return False
            if status == "passed":
                passed_assertions.append(
                    (assertion.get("title"), assertion.get("fullName"))
                )
            elif status not in {"skipped", "pending", "todo", "disabled"}:
                return False
    if not matched_source or len(passed_assertions) != 1:
        return False
    title, full_name = passed_assertions[0]
    if title != selector or not isinstance(full_name, str):
        return False
    if full_name != selector and re.search(
        rf"(?:^| ){re.escape(selector)}$", full_name
    ) is None:
        return False
    return True


def _typescript_node_test_passes(root: Path, source: Path, selector: str) -> bool:
    node = shutil.which("node")
    if node is None:
        return False

    def execute() -> bool:
        try:
            completed = subprocess.run(
                [
                    node,
                    "--test",
                    "--test-reporter=tap",
                    f"--test-name-pattern=^{re.escape(selector)}$",
                    str(source),
                ],
                cwd=root,
                env=_controlled_runner_environment(root),
                capture_output=True,
                text=True,
                timeout=_typescript_runner_timeout_seconds(),
                check=False,
            )
        except (OSError, subprocess.SubprocessError):
            return False
        output = completed.stdout + "\n" + completed.stderr
        return (
            completed.returncode == 0
            and re.search(r"(?m)^# pass 1$", output) is not None
            and re.search(r"(?m)^# fail 0$", output) is not None
            and re.search(r"(?m)^# skipped 0$", output) is not None
        )

    return execute()


def _typescript_exact_test_result(
    root: Path, source: Path, selector: str, module: str
) -> tuple[bool, str | None]:
    details = _typescript_package_runner_details(root, source)
    if details is None or details[0] != module:
        return False, f"TypeScript test did not pass under package runner for {source.name}"
    _, package_json, script_args = details
    if module == "node:test":
        def execute() -> bool:
            return _typescript_node_test_passes(root, source, selector)

        passed = _cached_runner_execution(
            "typescript", f"{module}:{package_json}:{source}:{selector}", execute
        )
        if not passed:
            return False, f"TypeScript test did not pass under package runner for {source.name}"
        return True, None

    installed, bin_file, install_error = _typescript_installed_runner(
        root, package_json, module
    )
    if not installed or bin_file is None:
        return False, install_error or (
            f"TypeScript runner {module} is not installed for {package_json.parent.name}"
        )
    node = shutil.which("node")
    if node is None:
        return False, f"TypeScript runner node executable is unavailable for {source.name}"
    package_dir = package_json.parent
    try:
        source.resolve().relative_to(package_dir.resolve())
    except (OSError, ValueError):
        return False, f"TypeScript test source is outside package for {source.name}"

    def execute() -> bool:
        if module not in {"vitest", "@jest/globals"}:
            return False
        try:
            with tempfile.TemporaryDirectory(
                prefix=".terminalq-typescript-runner-"
            ) as directory:
                runner_root = Path(directory)
                loader = runner_root / "gate_loader.mjs"
                shim = runner_root / "gate_shim.mjs"
                runner = runner_root / "gate_runner.mjs"
                loader.write_text(_TYPESCRIPT_GATE_LOADER, encoding="utf-8")
                shim.write_text(_TYPESCRIPT_GATE_SHIM, encoding="utf-8")
                runner.write_text(_TYPESCRIPT_GATE_RUNNER, encoding="utf-8")
                report = runner_root / "report.json"
                runner_environment = _controlled_runner_environment(root)
                runner_environment.pop("TERMINALQ_GATE_TS_ORIGINAL_SOURCE", None)
                runner_environment.pop("TERMINALQ_GATE_TS_TRANSFORMED_SOURCE", None)
                if source.suffix in {".jsx", ".tsx"}:
                    try:
                        raw_source = source.read_text(encoding="utf-8")
                    except (OSError, UnicodeError):
                        return False
                    parsed_source, parser_error = _typescript_parser_output(
                        source, raw_source
                    )
                    if parsed_source is None or parser_error is not None:
                        return False
                    transformed_source = runner_root / "candidate.mjs"
                    try:
                        transformed_source.write_text(parsed_source, encoding="utf-8")
                    except OSError:
                        return False
                    runner_environment["TERMINALQ_GATE_TS_ORIGINAL_SOURCE"] = str(source)
                    runner_environment["TERMINALQ_GATE_TS_TRANSFORMED_SOURCE"] = str(
                        transformed_source
                    )
                command = [
                    node,
                    "--no-warnings",
                    "--import",
                    str(loader),
                    str(runner),
                    str(source),
                    selector,
                    module,
                    str(source),
                ]
                runner_environment["TERMINALQ_GATE_TS_SHIM"] = str(shim)
                runner_environment["TERMINALQ_GATE_TS_REPORT"] = str(report)
                completed = subprocess.run(
                    command,
                    cwd=package_dir,
                    env=runner_environment,
                    capture_output=True,
                    text=True,
                    timeout=_typescript_runner_timeout_seconds(),
                    check=False,
                )
                if completed.returncode != 0:
                    return False
                return _typescript_runner_report_passes(
                    report, source, package_dir, selector
                )
        except (OSError, UnicodeError, subprocess.SubprocessError):
            return False

    passed = _cached_runner_execution(
        "typescript", f"{module}:{package_json}:{source}:{selector}", execute
    )
    if not passed:
        return False, f"TypeScript test did not pass under package runner for {source.name}"
    return True, None


def _typescript_exact_test_passes(root: Path, source: Path, selector: str, module: str) -> bool:
    passed, _ = _typescript_exact_test_result(root, source, selector, module)
    return passed


def _fixture_proof_values(fixture_reference: str, required_fields: set[str]) -> set[str]:
    values = set(required_fields)
    if "#" in fixture_reference:
        fragment = fixture_reference.rsplit("#", 1)[1]
        if fragment:
            values.add(fragment)
    return values


RUST_MULTI_PUNCTUATION = (
    "<<=",
    ">>=",
    "...",
    "..=",
    "::",
    "->",
    "=>",
    "==",
    "!=",
    "<=",
    ">=",
    "&&",
    "||",
    "+=",
    "-=",
    "*=",
    "/=",
    "%=",
    "&=",
    "|=",
    "^=",
    "<<",
    ">>",
    "..",
)


def _rust_scan_string(text: str, index: int, quote: str = '"') -> int | None:
    """Return the index just past a Rust string literal starting at quote."""
    cursor = index + 1
    while cursor < len(text):
        if text[cursor] == "\\":
            cursor += 2
            continue
        if text[cursor] == quote:
            return cursor + 1
        cursor += 1
    return None


def _rust_scan_char(text: str, index: int) -> int | None:
    """Return the index just past a Rust character literal, or None for a lifetime."""
    if index + 1 >= len(text):
        return None
    if text[index + 1] == "\\":
        if index + 2 >= len(text):
            return None
        escape = text[index + 2]
        if escape == "u" and index + 3 < len(text) and text[index + 3] == "{":
            closing = text.find("}", index + 4)
            if closing < 0 or closing + 1 >= len(text) or text[closing + 1] != "'":
                return None
            return closing + 2
        if escape == "x":
            if index + 5 < len(text) and text[index + 5] == "'":
                return index + 6
            return None
        return index + 4 if index + 3 < len(text) and text[index + 3] == "'" else None
    if index + 2 < len(text) and text[index + 2] == "'" and text[index + 1] not in {"\n", "\r", "'"}:
        return index + 3
    return None


def _rust_tokens(text: str) -> list[tuple[str, str]] | None:
    """Tokenize Rust syntax without exposing contents of string literals as code.

    Returning ``None`` is fail-closed for unterminated comments or literals,
    because malformed source cannot provide trustworthy fixture evidence.
    """
    tokens: list[tuple[str, str]] = []
    index = 0
    length = len(text)
    while index < length:
        character = text[index]
        if character.isspace():
            index += 1
            continue
        if text.startswith("//", index):
            end = text.find("\n", index + 2)
            index = length if end < 0 else end
            continue
        if text.startswith("/*", index):
            depth = 1
            cursor = index + 2
            while cursor < length and depth:
                if text.startswith("/*", cursor):
                    depth += 1
                    cursor += 2
                elif text.startswith("*/", cursor):
                    depth -= 1
                    cursor += 2
                else:
                    cursor += 1
            if depth:
                return None
            index = cursor
            continue
        raw = re.match(r"(?:b|c)?r(?P<hashes>#{0,16})\"", text[index:])
        if raw is not None:
            hashes = raw.group("hashes")
            close = '"' + hashes
            content_start = index + raw.end()
            end = text.find(close, content_start)
            if end < 0:
                return None
            tokens.append(("string", text[content_start:end]))
            index = end + len(close)
            continue
        string_prefix = None
        if character in {"b", "c"} and index + 1 < length and text[index + 1] == '"':
            string_prefix = 1
        elif character == '"':
            string_prefix = 0
        if string_prefix is not None:
            quote_index = index + string_prefix
            end = _rust_scan_string(text, quote_index)
            if end is None:
                return None
            tokens.append(("string", text[quote_index + 1 : end - 1]))
            index = end
            continue
        if character == "b" and index + 1 < length and text[index + 1] == "'":
            end = _rust_scan_char(text, index + 1)
            if end is None:
                return None
            tokens.append(("char", text[index + 2 : end - 1]))
            index = end
            continue
        if character == "'":
            char_end = _rust_scan_char(text, index)
            if char_end is not None:
                tokens.append(("char", text[index + 1 : char_end - 1]))
                index = char_end
                continue
        if character.isalpha() or character == "_":
            end = index + 1
            while end < length and (text[end].isalnum() or text[end] == "_"):
                end += 1
            tokens.append(("identifier", text[index:end]))
            index = end
            continue
        if character.isdigit():
            end = index + 1
            while end < length and (text[end].isalnum() or text[end] in {"_", "."}):
                end += 1
            tokens.append(("number", text[index:end]))
            index = end
            continue
        matched = next(
            (punctuation for punctuation in RUST_MULTI_PUNCTUATION if text.startswith(punctuation, index)),
            None,
        )
        if matched is not None:
            tokens.append(("punctuation", matched))
            index += len(matched)
            continue
        tokens.append(("punctuation", character))
        index += 1
    return tokens


def _rust_call_argument(
    expression: list[tuple[str, str]], open_index: int
) -> list[tuple[str, str]] | None:
    if open_index >= len(expression) or expression[open_index] != ("punctuation", "("):
        return None
    depth = 0
    for index in range(open_index, len(expression)):
        token = expression[index]
        if token == ("punctuation", "("):
            depth += 1
        elif token == ("punctuation", ")"):
            depth -= 1
            if depth == 0:
                return expression[open_index + 1 : index]
    return None


def _rust_split_reference_expression(
    expression: list[tuple[str, str]], state: dict[str, str]
) -> bool:
    if len(expression) != 14:
        return False
    name_token = expression[0]
    split_separator = expression[4]
    return (
        name_token[0] == "identifier"
        and state.get(name_token[1]) == "reference"
        and expression[1:4]
        == [
            ("punctuation", "."),
            ("identifier", "split"),
            ("punctuation", "("),
        ]
        and split_separator[0] in {"string", "char"}
        and split_separator[1] == "#"
        and expression[5:]
        == [
            ("punctuation", ")"),
            ("punctuation", "."),
            ("identifier", "next"),
            ("punctuation", "("),
            ("punctuation", ")"),
            ("punctuation", "."),
            ("identifier", "unwrap"),
            ("punctuation", "("),
            ("punctuation", ")"),
        ]
    )


RUST_FIXTURE_UNSUPPORTED_IDENTIFIERS = {
    "if",
    "else",
    "match",
    "loop",
    "while",
    "for",
    "break",
    "continue",
    "return",
    "panic",
    "unreachable",
    "todo",
    "unimplemented",
}

RUST_FIXTURE_SHADOWED_BINDINGS = {
    "read_to_string",
    "include_str",
    "std",
    "fs",
}


def _rust_fixture_body_straight_line(tokens: list[tuple[str, str]]) -> bool:
    """Accept only straight-line, single-scope Rust fixture bodies.

    Branch-sensitive or block-scoped provenance is deliberately unsupported:
    Rust control flow can guard reassignments and shadow outer bindings, so a
    flat token scan cannot prove which value an assertion actually consumed.
    Failing closed keeps fixture evidence honest rather than guessing.
    """
    for kind, value in tokens:
        if kind == "punctuation" and value in {"{", "}", "?"}:
            return False
        if kind == "identifier" and value in RUST_FIXTURE_UNSUPPORTED_IDENTIFIERS:
            return False
    return True


def _rust_root_expression(expression: list[tuple[str, str]]) -> bool:
    """Recognize the gate-injected repository root path binding exactly."""
    return expression == [
        ("identifier", "std"),
        ("punctuation", "::"),
        ("identifier", "path"),
        ("punctuation", "::"),
        ("identifier", "PathBuf"),
        ("punctuation", "::"),
        ("identifier", "from"),
        ("punctuation", "("),
        ("identifier", "std"),
        ("punctuation", "::"),
        ("identifier", "env"),
        ("punctuation", "::"),
        ("identifier", "var"),
        ("punctuation", "("),
        ("string", "TERMINALQ_TRACEABILITY_ROOT"),
        ("punctuation", ")"),
        ("punctuation", "."),
        ("identifier", "unwrap"),
        ("punctuation", "("),
        ("punctuation", ")"),
        ("punctuation", ")"),
    ]


def _rust_should_panic_attribute(text: str, selector: str) -> bool:
    """Detect a should_panic attribute attached to the selected test function."""
    leaf = selector.rsplit("::", 1)[-1]
    if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", leaf) is None:
        return True
    tokens = _rust_tokens(text)
    if tokens is None:
        return True
    fn_indices = [
        index
        for index in range(len(tokens) - 2)
        if tokens[index] == ("identifier", "fn")
        and tokens[index + 1] == ("identifier", leaf)
        and tokens[index + 2] == ("punctuation", "(")
    ]
    if len(fn_indices) != 1:
        return True
    cursor = fn_indices[0] - 1
    # Skip optional FunctionQualifiers: const? async? (safe|unsafe)? (extern Abi?)?
    if (
        cursor >= 1
        and tokens[cursor][0] == "string"
        and tokens[cursor - 1] == ("identifier", "extern")
    ):
        cursor -= 2
    elif cursor >= 0 and tokens[cursor] == ("identifier", "extern"):
        cursor -= 1
    if cursor >= 0 and tokens[cursor] in {
        ("identifier", "unsafe"),
        ("identifier", "safe"),
    }:
        cursor -= 1
    if cursor >= 0 and tokens[cursor] == ("identifier", "async"):
        cursor -= 1
    if cursor >= 0 and tokens[cursor] == ("identifier", "const"):
        cursor -= 1
    # Skip optional Visibility: pub | pub(...)
    if cursor >= 0 and tokens[cursor] == ("punctuation", ")"):
        depth = 0
        open_paren: int | None = None
        scan = cursor
        while scan >= 0:
            if tokens[scan] == ("punctuation", ")"):
                depth += 1
            elif tokens[scan] == ("punctuation", "("):
                depth -= 1
                if depth == 0:
                    open_paren = scan
                    break
            scan -= 1
        if open_paren is None:
            return True
        if open_paren >= 1 and tokens[open_paren - 1] == ("identifier", "pub"):
            inner = tokens[open_paren + 1 : cursor]
            if not inner or any(
                token[0] != "identifier" and token != ("punctuation", "::")
                for token in inner
            ):
                return True
            cursor = open_paren - 2
        else:
            return True
    elif cursor >= 0 and tokens[cursor] == ("identifier", "pub"):
        cursor -= 1
    # Collect stacked outer attributes #[...] immediately preceding the selected fn.
    attributes: list[list[tuple[str, str]]] = []
    ended_at_inner_attribute = False
    while cursor >= 0 and tokens[cursor] == ("punctuation", "]"):
        depth = 0
        open_bracket: int | None = None
        scan = cursor
        while scan >= 0:
            if tokens[scan] == ("punctuation", "]"):
                depth += 1
            elif tokens[scan] == ("punctuation", "["):
                depth -= 1
                if depth == 0:
                    open_bracket = scan
                    break
            scan -= 1
        if open_bracket is None:
            return True
        if open_bracket >= 2 and tokens[open_bracket - 2 : open_bracket] == [
            ("punctuation", "#"),
            ("punctuation", "!"),
        ]:
            ended_at_inner_attribute = True
            cursor = open_bracket - 3
            break
        if open_bracket >= 1 and tokens[open_bracket - 1] == ("punctuation", "#"):
            attr_tokens = tokens[open_bracket + 1 : cursor]
            if not attr_tokens:
                return True
            delimiters = {"(": ")", "[": "]", "{": "}"}
            stack: list[str] = []
            for kind, value in attr_tokens:
                if kind != "punctuation":
                    continue
                if value in delimiters:
                    stack.append(value)
                elif value in delimiters.values():
                    if not stack or delimiters[stack.pop()] != value:
                        return True
            if stack:
                return True
            attributes.append(attr_tokens)
            cursor = open_bracket - 2
            continue
        return True
    if (
        not ended_at_inner_attribute
        and cursor >= 0
        and tokens[cursor]
        not in {("punctuation", "{"), ("punctuation", "}"), ("punctuation", ";")}
    ):
        return True
    return any(
        token == ("identifier", "should_panic")
        for attr_tokens in attributes
        for token in attr_tokens
    )


def _rust_trusted_path_expression(
    expression: list[tuple[str, str]], state: dict[str, str]
) -> bool:
    if len(expression) == 1 and expression[0][0] == "identifier":
        return state.get(expression[0][1]) == "path"
    if (
        len(expression) == 5
        and expression[0][0] == "identifier"
        and state.get(expression[0][1]) == "path"
        and expression[1:]
        == [
            ("punctuation", "."),
            ("identifier", "clone"),
            ("punctuation", "("),
            ("punctuation", ")"),
        ]
    ):
        return True
    if (
        len(expression) > 3
        and expression[0][0] == "identifier"
        and state.get(expression[0][1]) == "root"
        and expression[1] == ("punctuation", ".")
        and expression[2] == ("identifier", "join")
        and expression[3] == ("punctuation", "(")
    ):
        inner = _rust_call_argument(expression, 3)
        if inner is not None and _rust_split_reference_expression(inner, state):
            closing = 3 + len(inner) + 1
            return closing == len(expression) - 1
    return False


def _rust_trusted_read_argument(
    argument: list[tuple[str, str]],
    state: dict[str, str],
    fixture_path: str,
) -> bool:
    if len(argument) == 1:
        kind, value = argument[0]
        if kind == "string" and value == fixture_path:
            return True
        if kind == "identifier" and state.get(value) == "path":
            return True
    return False


def _rust_file_source_expression(
    expression: list[tuple[str, str]],
    state: dict[str, str],
    fixture_path: str,
) -> bool:
    allowed_prefix = [
        ("identifier", "std"),
        ("punctuation", "::"),
        ("identifier", "fs"),
        ("punctuation", "::"),
    ]
    read_indices = [
        index
        for index in range(len(expression) - 1)
        if expression[index] == ("identifier", "read_to_string")
        and expression[index + 1] == ("punctuation", "(")
    ]
    include_indices = [
        index
        for index in range(len(expression) - 2)
        if expression[index] == ("identifier", "include_str")
        and expression[index + 1 : index + 3]
        == [("punctuation", "!"), ("punctuation", "(")]
    ]
    if len(read_indices) + len(include_indices) != 1:
        return False
    if read_indices:
        index = read_indices[0]
        if expression[:index] != allowed_prefix:
            return False
        argument = _rust_call_argument(expression, index + 1)
        if argument is None:
            return False
        closing = index + 1 + len(argument) + 1
        suffix = expression[closing + 1 :]
        if suffix not in (
            [
                ("punctuation", "."),
                ("identifier", "unwrap"),
                ("punctuation", "("),
                ("punctuation", ")"),
            ],
            [
                ("punctuation", "."),
                ("identifier", "expect"),
                ("punctuation", "("),
                ("string", "fixture read failure"),
                ("punctuation", ")"),
            ],
        ):
            return False
        return _rust_trusted_read_argument(argument, state, fixture_path)
    index = include_indices[0]
    if expression[:index]:
        return False
    argument = _rust_call_argument(expression, index + 2)
    if argument is None:
        return False
    closing = index + 2 + len(argument) + 1
    if expression[closing + 1 :]:
        return False
    return _rust_trusted_read_argument(argument, state, fixture_path)


def _rust_runtime_source_expression(expression: list[tuple[str, str]]) -> bool:
    return expression == [
        ("identifier", "std"),
        ("punctuation", "::"),
        ("identifier", "env"),
        ("punctuation", "::"),
        ("identifier", "var"),
        ("punctuation", "("),
        ("string", "TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS"),
        ("punctuation", ")"),
        ("punctuation", "."),
        ("identifier", "unwrap"),
        ("punctuation", "("),
        ("punctuation", ")"),
    ]


def _rust_binding_events(
    tokens: list[tuple[str, str]]
) -> list[tuple[int, int, str, list[tuple[str, str]]]]:
    """Collect ordered let/reassignment events with their statement spans."""
    events: list[tuple[int, int, str, list[tuple[str, str]]]] = []
    index = 0
    while index < len(tokens):
        token = tokens[index]
        declaration = False
        name_index = index
        if token == ("identifier", "let"):
            declaration = True
            name_index = index + 1
            if name_index < len(tokens) and tokens[name_index] == ("identifier", "mut"):
                name_index += 1
            if (
                name_index + 1 >= len(tokens)
                or tokens[name_index][0] != "identifier"
                or tokens[name_index + 1] != ("punctuation", "=")
            ):
                index += 1
                continue
        elif (
            token[0] == "identifier"
            and token[1] not in {"let", "mut", "const", "static", "type", "fn", "struct", "enum"}
            and index + 1 < len(tokens)
            and tokens[index + 1] == ("punctuation", "=")
            and (index == 0 or tokens[index - 1] not in {("punctuation", "."), ("punctuation", ":")})
        ):
            name_index = index
        else:
            index += 1
            continue
        expression_start = name_index + 2
        depth = 0
        expression_end = expression_start
        while expression_end < len(tokens):
            current = tokens[expression_end]
            if current[0] == "punctuation" and current[1] in {"(", "[", "{"}:
                depth += 1
            elif current[0] == "punctuation" and current[1] in {")", "]", "}"}:
                if depth == 0:
                    break
                depth -= 1
            if depth == 0 and current == ("punctuation", ";"):
                break
            expression_end += 1
        if expression_end >= len(tokens) or tokens[expression_end] != ("punctuation", ";"):
            if not declaration:
                index += 1
                continue
            # A malformed declaration cannot prove provenance; fail closed.
            events.append((index, len(tokens), tokens[name_index][1], []))
            break
        events.append(
            (
                index,
                expression_end,
                tokens[name_index][1],
                tokens[expression_start:expression_end],
            )
        )
        index = expression_end + 1
    return events


def _rust_asserted_fixture_values(
    body: str, fixture_reference: str
) -> tuple[set[str], set[str], bool]:
    """Return assertions over unambiguous mapped-file and controlled-result reads.

    Evidence is consumed from a small fail-closed, straight-line Rust subset:
    nested blocks, control flow, and early exits are rejected so branch-guarded
    reassignments or shadowed bindings cannot masquerade as executed reads.
    String literal contents never become code tokens and later untrusted
    reassignments invalidate earlier provenance bindings.
    """
    tokens = _rust_tokens(body)
    if tokens is None:
        return set(), set(), False
    if not _rust_fixture_body_straight_line(tokens):
        return set(), set(), False
    fixture_path = fixture_reference.split("#", 1)[0]
    events = _rust_binding_events(tokens)
    if any(name in RUST_FIXTURE_SHADOWED_BINDINGS for _, _, name, _ in events):
        return set(), set(), False
    events_by_start: dict[int, tuple[int, str, list[tuple[str, str]]]] = {
        start: (end, name, expression)
        for start, end, name, expression in events
    }
    state: dict[str, str] = {}
    file_asserted: set[str] = set()
    runtime_asserted: set[str] = set()
    consumes_file = False
    index = 0
    while index < len(tokens):
        event = events_by_start.get(index)
        if event is not None:
            end, name, expression = event
            category: str | None = None
            if (
                len(expression) == 1
                and expression[0][0] == "string"
                and expression[0][1] in {fixture_reference, fixture_path}
            ):
                category = "reference"
            elif _rust_root_expression(expression):
                category = "root"
            elif (
                len(expression) == 1
                and expression[0][0] == "identifier"
                and state.get(expression[0][1]) == "root"
            ):
                category = "root"
            elif _rust_trusted_path_expression(expression, state):
                category = "path"
            elif _rust_file_source_expression(expression, state, fixture_path):
                category = "file"
                consumes_file = True
            elif _rust_runtime_source_expression(expression):
                category = "runtime"
            if category is None:
                state.pop(name, None)
            else:
                state[name] = category
            index = end + 1
            continue
        if tokens[index] == ("punctuation", ";"):
            index += 1
            continue
        if (
            index + 9 < len(tokens)
            and tokens[index : index + 3]
            == [
                ("identifier", "assert"),
                ("punctuation", "!"),
                ("punctuation", "("),
            ]
            and tokens[index + 3][0] == "identifier"
            and tokens[index + 4 : index + 6]
            == [
                ("punctuation", "."),
                ("identifier", "contains"),
            ]
            and tokens[index + 6] == ("punctuation", "(")
            and tokens[index + 7][0] == "string"
            and tokens[index + 8] == ("punctuation", ")")
            and tokens[index + 9] == ("punctuation", ")")
        ):
            source = tokens[index + 3]
            value = tokens[index + 7][1]
            source_category = state.get(source[1])
            if source_category == "file":
                file_asserted.add(value)
            elif source_category == "runtime":
                runtime_asserted.add(value)
            index += 10
            if index < len(tokens) and tokens[index] == ("punctuation", ";"):
                index += 1
            continue
        return set(), set(), False
    return file_asserted, runtime_asserted, consumes_file


TYPESCRIPT_READ_NAMES = {"readFile", "readFileSync", "readTextFile"}
TYPESCRIPT_DECLARATION_KEYWORDS = {"const", "let", "var"}
TYPESCRIPT_CONTROLLED_RESULTS_PREFIX = [
    ("identifier", "process"),
    ("punctuation", "."),
    ("identifier", "env"),
    ("punctuation", "."),
    ("identifier", "TERMINALQ_TRACEABILITY_CONTROLLED_RESULTS"),
]


TYPESCRIPT_FIXTURE_UNSUPPORTED_IDENTIFIERS = {
    "if",
    "else",
    "for",
    "while",
    "switch",
    "case",
    "default",
    "try",
    "catch",
    "finally",
    "return",
    "throw",
    "await",
    "yield",
    "do",
    "break",
    "continue",
    "function",
    "class",
    "void",
}


def _typescript_fixture_body_straight_line(tokens: list[tuple[str, str]]) -> bool:
    """Accept only straight-line, single-scope TypeScript fixture bodies."""
    for kind, value in tokens:
        if kind == "punctuation" and value in {"{", "}", "&", "|"}:
            return False
        if kind == "identifier" and value in TYPESCRIPT_FIXTURE_UNSUPPORTED_IDENTIFIERS:
            return False
    return True


def _typescript_fixture_statements(
    tokens: list[tuple[str, str]],
) -> list[list[tuple[str, str]]] | None:
    statements: list[list[tuple[str, str]]] = []
    current: list[tuple[str, str]] = []
    depth = 0
    for token in tokens:
        if token in (("punctuation", "("), ("punctuation", "[")):
            depth += 1
        elif token in (("punctuation", ")"), ("punctuation", "]")):
            depth -= 1
            if depth < 0:
                return None
        if token == ("punctuation", ";") and depth == 0:
            if current:
                statements.append(current)
                current = []
            continue
        current.append(token)
    if depth != 0:
        return None
    if current:
        statements.append(current)
    return statements


def _typescript_expression_category(
    expression: list[tuple[str, str]],
    state: dict[str, str],
    fixture_reference: str,
    fixture_path: str,
    trusted_read_bindings: set[str],
) -> str | None:
    if expression in (
        [("string", fixture_reference)],
        [("string", fixture_path)],
    ):
        return "reference"

    def fixture_argument(argument: list[tuple[str, str]]) -> bool:
        if argument in (
            [("string", fixture_reference)],
            [("string", fixture_path)],
        ):
            return True
        if len(argument) == 1 and argument[0][0] == "identifier":
            return state.get(argument[0][1]) == "reference"
        expected_suffix = [
            ("punctuation", "."),
            ("identifier", "split"),
            ("punctuation", "("),
            ("string", "#"),
            ("punctuation", ")"),
            ("punctuation", "["),
            ("number", "0"),
            ("punctuation", "]"),
        ]
        return (
            len(argument) == 1 + len(expected_suffix)
            and argument[0][0] == "identifier"
            and state.get(argument[0][1]) == "reference"
            and argument[1:] == expected_suffix
        )

    if (
        len(expression) >= 2
        and expression[0][0] == "identifier"
        and expression[0][1] in trusted_read_bindings
        and expression[1] == ("punctuation", "(")
    ):
        closing = _matching_typescript_token(expression, 1, "(", ")")
        if closing is None or closing != len(expression) - 1:
            return None
        inner = expression[2:closing]
        arguments: list[list[tuple[str, str]]] = []
        current: list[tuple[str, str]] = []
        depth = 0
        for token in inner:
            if token in (("punctuation", "("), ("punctuation", "[")):
                depth += 1
            elif token in (("punctuation", ")"), ("punctuation", "]")):
                depth -= 1
                if depth < 0:
                    return None
            if token == ("punctuation", ",") and depth == 0:
                arguments.append(current)
                current = []
                continue
            current.append(token)
        if depth != 0:
            return None
        arguments.append(current)
        if not arguments or not fixture_argument(arguments[0]):
            return None
        if any(
            len(argument) != 1 or argument[0][0] != "string"
            for argument in arguments[1:]
        ):
            return None
        return "file"
    if expression[: len(TYPESCRIPT_CONTROLLED_RESULTS_PREFIX)] == TYPESCRIPT_CONTROLLED_RESULTS_PREFIX:
        suffix = expression[len(TYPESCRIPT_CONTROLLED_RESULTS_PREFIX) :]
        if not suffix or (
            len(suffix) == 3
            and suffix[0] == ("punctuation", "?")
            and suffix[1] == ("punctuation", "?")
            and suffix[2][0] == "string"
        ):
            return "runtime"
    return None


def _typescript_contains_assertion_statement(
    statement: list[tuple[str, str]],
) -> tuple[str, str] | None:
    if len(statement) != 11 or statement[:4] != [
        ("identifier", "assert"),
        ("punctuation", "."),
        ("identifier", "ok"),
        ("punctuation", "("),
    ]:
        return None
    if statement[4][0] != "identifier" or statement[5:8] != [
        ("punctuation", "."),
        ("identifier", "includes"),
        ("punctuation", "("),
    ]:
        return None
    if (
        statement[8][0] == "string"
        and statement[9] == ("punctuation", ")")
        and statement[10] == ("punctuation", ")")
    ):
        return statement[4][1], statement[8][1]
    return None


def _typescript_asserted_fixture_values(
    tokens: list[tuple[str, str]],
    fixture_reference: str,
    trusted_read_bindings: set[str],
) -> tuple[set[str], set[str], bool]:
    """Evaluate a fail-closed, straight-line TypeScript fixture body subset."""
    fixture_path = fixture_reference.split("#", 1)[0]
    if not _typescript_fixture_body_straight_line(tokens):
        return set(), set(), False
    statements = _typescript_fixture_statements(tokens)
    if statements is None:
        return set(), set(), False
    state: dict[str, str] = {}
    file_asserted: set[str] = set()
    runtime_asserted: set[str] = set()
    consumes_file = False
    for statement in statements:
        if not statement:
            continue
        first = statement[0]
        if first[0] == "identifier" and first[1] in TYPESCRIPT_DECLARATION_KEYWORDS:
            if (
                len(statement) < 4
                or statement[1][0] != "identifier"
                or statement[2] != ("punctuation", "=")
            ):
                return set(), set(), False
            name = statement[1][1]
            expression = statement[3:]
            depth = 0
            for token in expression:
                if token in (("punctuation", "("), ("punctuation", "[")):
                    depth += 1
                elif token in (("punctuation", ")"), ("punctuation", "]")):
                    depth -= 1
                elif token == ("punctuation", ",") and depth == 0:
                    return set(), set(), False
            category = _typescript_expression_category(
                expression,
                state,
                fixture_reference,
                fixture_path,
                trusted_read_bindings,
            )
            if category is None:
                state.pop(name, None)
            else:
                state[name] = category
                if category == "file":
                    consumes_file = True
            continue
        if first == ("identifier", "assert"):
            assertion = _typescript_contains_assertion_statement(statement)
            if assertion is None:
                return set(), set(), False
            source, value = assertion
            source_category = state.get(source)
            if source_category == "file":
                file_asserted.add(value)
            elif source_category == "runtime":
                runtime_asserted.add(value)
            continue
        if (
            first[0] == "identifier"
            and len(statement) >= 3
            and statement[1] == ("punctuation", "=")
            and statement[2] != ("punctuation", "=")
        ):
            name = first[1]
            expression = statement[2:]
            category = _typescript_expression_category(
                expression,
                state,
                fixture_reference,
                fixture_path,
                trusted_read_bindings,
            )
            if category is None:
                state.pop(name, None)
            else:
                state[name] = category
                if category == "file":
                    consumes_file = True
            continue
        return set(), set(), False
    return file_asserted, runtime_asserted, consumes_file


def _runner_test_proves_fixture(
    root: Path,
    test_reference: str,
    fixture_reference: str,
    required_fields: set[str],
) -> bool:
    """Require exact-body fixture assertions plus a passing native runner result."""
    if "::" not in test_reference:
        return False
    scratch_errors: list[str] = []
    source = _inside_root(root, test_reference, test_reference, scratch_errors)
    if source is None:
        return False
    selectors = test_reference.split("::")[1:]
    proof_values = _fixture_proof_values(fixture_reference, required_fields)
    if source.suffix == ".rs":
        selector = "::".join(selectors)
        resolved, error = _rust_test_selector_resolution(root, source, selector)
        if not resolved or error is not None:
            return False
        try:
            text = source.read_text(encoding="utf-8")
        except (OSError, UnicodeError):
            return False
        if _rust_should_panic_attribute(text, selector):
            return False
        body = _rust_selected_test_body(text, selector)
        if body is None:
            return False
        file_asserted, runtime_asserted, consumes_file = _rust_asserted_fixture_values(
            body, fixture_reference
        )
        runtime_required = {
            value for value in proof_values if value.startswith("actual_")
        }
        file_required = proof_values - runtime_required
        return (
            file_required.issubset(file_asserted)
            and runtime_required.issubset(runtime_asserted)
            and consumes_file
            and _rust_exact_test_passes(root, source, selector)
        )
    if source.suffix in TYPESCRIPT_SUFFIXES and len(selectors) == 1:
        selector = selectors[0]
        resolved, error = _typescript_test_selector_resolution(root, source, selector)
        if not resolved or error is not None:
            return False
        selected = _typescript_selected_test_body(source, selector)
        if selected is None:
            return False
        body_tokens, module, trusted_read_bindings = selected
        file_asserted, runtime_asserted, consumes_file = (
            _typescript_asserted_fixture_values(
                body_tokens, fixture_reference, trusted_read_bindings
            )
        )
        runtime_required = {
            value for value in proof_values if value.startswith("actual_")
        }
        file_required = proof_values - runtime_required
        return (
            file_required.issubset(file_asserted)
            and runtime_required.issubset(runtime_asserted)
            and consumes_file
            and _typescript_exact_test_passes(root, source, selector, module)
        )
    return False


def _cargo_command_resolution(root: Path, reference: str) -> tuple[bool, str | None]:
    try:
        tokens = shlex.split(reference)
    except ValueError:
        return False, None
    if tokens[:2] != ["cargo", "test"]:
        return False, None
    command_tokens = tokens[2:]
    runner_tokens: list[str] = []
    if "--" in command_tokens:
        separator = command_tokens.index("--")
        runner_tokens = command_tokens[separator + 1 :]
        command_tokens = command_tokens[:separator]
    if runner_tokens not in ([], ["--exact"]):
        return False, None

    package: str | None = None
    target: str | None = None
    selectors: list[str] = []
    index = 0
    while index < len(command_tokens):
        token = command_tokens[index]
        if token == "--locked":
            index += 1
            continue
        if token in {"-p", "--package", "--test"}:
            if index + 1 >= len(command_tokens):
                return False, None
            value = command_tokens[index + 1]
            if not value or value.startswith("-"):
                return False, None
            if token in {"-p", "--package"}:
                if package is not None:
                    return False, None
                package = value
            else:
                if target is not None:
                    return False, None
                target = value
            index += 2
            continue
        if token.startswith("-") or selectors:
            return False, None
        selectors.append(token)
        index += 1
    if package is None or target is None or (runner_tokens == ["--exact"] and not selectors):
        return False, None
    source = _cargo_test_source(root, package, target)
    if source is None:
        return False, None
    active_tests, error = _cargo_active_tests(root, package, target)
    if active_tests is None:
        return False, error
    if selectors:
        if selectors[0] not in active_tests:
            return False, None
        selected = [selectors[0]]
    else:
        if not active_tests:
            return False, None
        selected = sorted(active_tests)
    for selector in selected:
        if not _rust_exact_test_passes(root, source, selector):
            return False, f"Rust test did not pass under libtest runner for {source.name}"
    return True, None


def _cargo_command_resolves(root: Path, reference: str) -> bool:
    resolved, _ = _cargo_command_resolution(root, reference)
    return resolved


def _npm_test_script_is_runner(script: str) -> bool:
    return _test_script_runner_module(script) is not None


def _npm_command_resolution(root: Path, reference: str) -> tuple[bool, str | None]:
    try:
        tokens = shlex.split(reference)
    except ValueError:
        return False, None
    if len(tokens) < 6 or tokens[:2] != ["npm", "--prefix"]:
        return False, None
    prefix = tokens[2]
    if tokens[3:5] == ["run", "test"]:
        remainder = tokens[5:]
    elif tokens[3] == "test":
        remainder = tokens[4:]
    else:
        return False, None
    if len(remainder) < 2 or remainder[0] != "--":
        return False, None
    target_reference = remainder[1]
    selector: str | None = None
    if len(remainder) == 4 and remainder[2] in {"-t", "--testNamePattern", "--test-name-pattern"}:
        selector = remainder[3]
    elif len(remainder) != 2:
        return False, None

    package_json = _safe_file(root, root, str(Path(prefix) / "package.json"))
    if package_json is None:
        return False, None
    try:
        package_document = json.loads(
            package_json.read_text(encoding="utf-8"),
            object_pairs_hook=_unique_json_object,
            parse_constant=_reject_json_constant,
        )
    except (OSError, UnicodeError, ValueError):
        return False, None
    scripts = package_document.get("scripts") if isinstance(package_document, dict) else None
    test_script = scripts.get("test") if isinstance(scripts, dict) else None
    if not isinstance(test_script, str) or not _npm_test_script_is_runner(test_script):
        return False, None
    source = _safe_file(root, package_json.parent, target_reference)
    if source is None or source.suffix not in TYPESCRIPT_SUFFIXES:
        return False, None
    if re.search(r"\.(?:test|spec)\.[^.]+$", source.name) is None:
        return False, None
    test_names, parser_error = _typescript_test_names_resolution(source)
    try:
        source_text = source.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return False, parser_error
    parsed_source, source_parser_error = _typescript_parser_output(source, source_text)
    source_tokens = _typescript_tokens(parsed_source) if parsed_source is not None else None
    expected_runner = _test_script_runner_module(test_script)
    imported_runners = _typescript_runner_modules(source_tokens) if source_tokens is not None else set()
    if (
        source_parser_error is not None
        or expected_runner is None
        or imported_runners != {expected_runner}
    ):
        return False, source_parser_error
    resolved = selector in test_names if selector is not None else bool(test_names)
    if resolved and expected_runner is not None:
        selected_names = [selector] if selector is not None else sorted(test_names)
        for name in selected_names:
            if not isinstance(name, str):
                resolved = False
                break
            passed, runner_error = _typescript_exact_test_result(
                root, source, name, expected_runner
            )
            if not passed:
                return False, runner_error or (
                    f"TypeScript test did not pass under package runner for {source.name}"
                )
    return resolved, parser_error


def _npm_command_resolves(root: Path, reference: str) -> bool:
    resolved, _ = _npm_command_resolution(root, reference)
    return resolved


def _validate_test(root: Path, reference: str, errors: list[str], row_label: str) -> None:
    resolution_error: str | None = None
    if reference.startswith("cargo "):
        resolved, resolution_error = _cargo_command_resolution(root, reference)
    elif reference.startswith("npm "):
        resolved, resolution_error = _npm_command_resolution(root, reference)
    elif "::" in reference:
        path = _inside_root(root, reference, f"{row_label} test {reference}", errors)
        if path is None:
            return
        selectors = reference.split("::")[1:]
        relative_parts = Path(reference.split("::", 1)[0]).parts
        if path.suffix == ".py":
            resolved = "tests" in relative_parts and _python_test_selector_exists(
                root, path, selectors
            )
        elif path.suffix == ".rs":
            selector = "::".join(selectors)
            if selector:
                resolved, resolution_error = _rust_test_selector_resolution(
                    root, path, selector
                )
            else:
                resolved = False
        elif path.suffix in TYPESCRIPT_SUFFIXES:
            if len(selectors) == 1:
                resolved, resolution_error = _typescript_test_selector_resolution(
                    root, path, selectors[0]
                )
            else:
                resolved = False
        else:
            resolved = False
    else:
        resolved = False
    if resolution_error is not None:
        _error(errors, f"{row_label}: {resolution_error}")
    if not resolved:
        _error(errors, f"{row_label}: unresolved executable test {reference}")


def _validate_invariant(root: Path, reference: str, errors: list[str], row_label: str) -> None:
    value = reference.removeprefix("invariant:")
    if "#" not in value or not value.split("#", 1)[1]:
        _error(errors, f"{row_label}: documented invariant must include a heading anchor: {reference}")
        return
    path = _inside_root(root, value, f"{row_label} invariant {reference}", errors)
    if path is None:
        return
    if not path.is_file():
        _error(errors, f"{row_label}: unresolved documented invariant {reference}")
        return
    anchor = value.split("#", 1)[1]
    text = _read_utf8(path, f"{row_label} invariant {reference}", errors)
    if text is None:
        _error(errors, f"{row_label}: unresolved documented invariant {reference}")
        return
    if anchor not in _heading_anchors(text):
        _error(errors, f"{row_label}: unresolved documented invariant {reference}")


def _validate_candidate_scope(
    scope: TaskScope,
    criteria: dict[str, dict[str, list[str]]],
    task_features: dict[str, dict[str, str]],
    task_requirements: dict[str, dict[str, set[str]]],
    errors: list[str],
) -> None:
    for prd, task in sorted(scope):
        qualified_task = f"{prd}:{task}"
        available = criteria.get(prd, {}).get(task)
        if available is None:
            _error(errors, f"candidate scope references unknown task {qualified_task}")
            continue
        feature = task_features.get(prd, {}).get(task)
        if feature is None:
            _error(errors, f"candidate scope task {qualified_task} has no owning feature")
            continue
        if not available:
            _error(errors, f"candidate scope task {qualified_task} has no acceptance criteria")
        if not task_requirements.get(prd, {}).get(task):
            _error(errors, f"candidate scope task {qualified_task} has no requirement obligations")


def _candidate_obligations(
    scope: TaskScope,
    criteria: dict[str, dict[str, list[str]]],
    task_requirements: dict[str, dict[str, set[str]]],
) -> tuple[set[RequirementKey], set[CriterionKey]]:
    shipping_requirements: set[RequirementKey] = set()
    shipping_criteria: set[CriterionKey] = set()
    for prd, task in scope:
        shipping_requirements.update(
            (prd, requirement)
            for requirement in task_requirements.get(prd, {}).get(task, set())
        )
        shipping_criteria.update(
            (prd, task, index)
            for index in range(1, len(criteria.get(prd, {}).get(task, [])) + 1)
        )
    return shipping_requirements, shipping_criteria


def check_traceability(
    root: Path, matrix: Path | None = None, scope_path: Path | None = None
) -> tuple[list[str], dict[str, int]]:
    """Return all traceability discrepancies and a compact validation summary."""
    root = Path(os.path.abspath(root))
    errors: list[str] = []
    matrix_path = matrix or root / "contracts" / "contract-matrix.md"
    if not matrix_path.is_absolute():
        matrix_path = root / matrix_path
    candidate_scope_path = scope_path or root / "contracts" / "traceability-scope.yaml"
    if not candidate_scope_path.is_absolute():
        candidate_scope_path = root / candidate_scope_path
    _, scope = load_candidate_scope(candidate_scope_path, root, errors)
    rows = parse_matrix(root, matrix_path, errors)
    requirements, criteria, requirement_features, task_features, task_requirements = parse_prds(
        root, scope, errors
    )
    _validate_candidate_scope(scope, criteria, task_features, task_requirements, errors)
    shipping_requirements, shipping_criteria = _candidate_obligations(
        scope, criteria, task_requirements
    )
    operations, events = load_contract_references(root, errors)
    covered: set[RequirementKey] = set()
    covered_criteria: set[CriterionKey] = set()
    python_references = [
        reference
        for row in rows
        for reference in _split_references(row["executable test"])
        if "::" in reference
        and reference.split("::", 1)[0].removeprefix("./").endswith(".py")
    ]
    controlled_results = _prepare_controlled_results(root, rows)
    evidence_token = _ACTIVE_PYTEST_EVIDENCE.set(
        _run_python_evidence(root, python_references, controlled_results)
    )
    runner_cache: dict[tuple[str, str], Any] = {}
    runner_cache_token = _RUNNER_EXECUTION_CACHE.set(runner_cache)

    try:
        for row in rows:
            line = row["_line"]
            row_label = f"{matrix_path.name}:{line}"
            prd_value = row["prd"].removeprefix("PRD-")
            requirement = row["requirement"]
            qualified_requirement = f"{prd_value}:{requirement}"
            scope_key = (prd_value, requirement)
            if prd_value not in requirements:
                _error(errors, f"{row_label}: unresolved PRD {row['prd']!r} for {qualified_requirement}")
            elif requirement not in requirements[prd_value]:
                _error(errors, f"{row_label}: unresolved requirement {qualified_requirement}")
            elif scope_key not in shipping_requirements:
                _error(errors, f"{row_label}: out-of-scope requirement {qualified_requirement}")
            else:
                covered.add(scope_key)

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
                criterion_key = (prd_value, task, criterion_index)
                if criterion_key not in shipping_criteria:
                    _error(errors, f"{row_label}: out-of-scope acceptance criterion {prd_value}:{reference}")
                    continue
                requirement_feature = requirement_features.get(prd_value, {}).get(requirement)
                task_feature = task_features.get(prd_value, {}).get(task)
                task_obligations = task_requirements.get(prd_value, {}).get(task, set())
                if requirement in task_obligations and requirement_feature is not None and task_feature == requirement_feature:
                    covered_criteria.add(criterion_key)
                elif requirement not in task_obligations:
                    _error(
                        errors,
                        f"{row_label}: {prd_value}:{task} does not declare {requirement} as a requirement obligation",
                    )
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
            test_refs = _split_references(row["executable test"])
            if not test_refs:
                _error(errors, f"{row_label}: {qualified_requirement} lacks an executable test mapping")
            for reference in fixture_refs:
                _validate_fixture(
                    root,
                    reference,
                    acceptance_refs,
                    contract_refs,
                    test_refs,
                    errors,
                    row_label,
                )

            for reference in test_refs:
                _validate_test(root, reference, errors, row_label)
    finally:
        _cleanup_runner_execution_cache(runner_cache)
        _RUNNER_EXECUTION_CACHE.reset(runner_cache_token)
        _ACTIVE_PYTEST_EVIDENCE.reset(evidence_token)
    for prd, requirement in sorted(shipping_requirements):
        if (prd, requirement) not in covered:
            _error(
                errors,
                f"shipping requirement {prd}:{requirement} is missing from {matrix_path.name}",
            )
    for prd, task, criterion_index in sorted(shipping_criteria):
        if (prd, task, criterion_index) not in covered_criteria:
            _error(
                errors,
                f"shipping acceptance criterion {prd}:{task}:{criterion_index} "
                f"is missing from {matrix_path.name}",
            )

    summary = {
        "requirements": len(shipping_requirements),
        "criteria": len(shipping_criteria),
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
    parser.add_argument(
        "--scope",
        type=Path,
        help=(
            "Candidate scope path, absolute or relative to --root "
            "(default: contracts/traceability-scope.yaml)."
        ),
    )
    args = parser.parse_args(argv)
    errors, summary = check_traceability(args.root, args.matrix, args.scope)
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
