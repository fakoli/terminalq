#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["pyyaml>=6.0"]
# ///
"""Validate candidate-scoped requirement-to-contract traceability.

The canonical matrix is ``contracts/contract-matrix.md`` and the release
candidate scope is ``contracts/traceability-scope.yaml``. The scope document
has this machine-readable shape::

    version: 1
    candidate: terminalq-v1
    scope:
      - prd: terminalq-05-qualification
        requirement: R004
        acceptance_criteria: [T518:1, T518:2]

Only explicitly scoped requirements and criteria are shipping. Planned, draft,
and other out-of-scope work remains valid PRD content but is not required in
this candidate's matrix.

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
import functools
import json
import os
import re
import shlex
import subprocess
import sys
import tomllib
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

Scope = dict[tuple[str, str], set[tuple[str, int]]]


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
    root: Path, scope: Scope, errors: list[str]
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

    scoped_prds = sorted({prd for prd, _ in scope})
    for prd in scoped_prds:
        path = prd_dir / f"{prd}.md"
        if path.is_symlink() or not path.is_file():
            _error(errors, f"candidate scope references missing PRD: prds/{prd}.md")
            continue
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

        scoped_requirements = {requirement for (scope_prd, requirement) in scope if scope_prd == prd}
        scoped_tasks = {
            task
            for (scope_prd, _), criterion_refs in scope.items()
            if scope_prd == prd
            for task, _ in criterion_refs
        }
        prd_requirement_features: dict[str, str] = {}
        for feature, owned_requirements in feature_requirements.items():
            for requirement in sorted(owned_requirements):
                if requirement not in prd_requirements:
                    if requirement in scoped_requirements:
                        _error(
                            errors,
                            f"prds/{path.name}: feature {feature} references unknown requirement {requirement}",
                        )
                    continue
                previous_owner = prd_requirement_features.get(requirement)
                if previous_owner is not None and previous_owner != feature:
                    if requirement in scoped_requirements:
                        _error(
                            errors,
                            f"prds/{path.name}: requirement {requirement} is owned by both "
                            f"{previous_owner} and {feature}",
                        )
                    continue
                prd_requirement_features[requirement] = feature
        for requirement in sorted(scoped_requirements):
            if requirement in prd_requirements and requirement not in prd_requirement_features:
                _error(errors, f"prds/{path.name}: requirement {requirement} has no owning feature")
        for task in sorted(scoped_tasks & set(task_criteria)):
            feature = prd_task_features.get(task)
            if feature is None:
                _error(errors, f"prds/{path.name}: task {task} has no owning feature")
            elif feature not in declared_features:
                _error(errors, f"prds/{path.name}: task {task} references unknown feature {feature}")

        requirements[prd] = prd_requirements
        criteria[prd] = task_criteria
        requirement_features[prd] = prd_requirement_features
        task_features[prd] = prd_task_features
    return requirements, criteria, requirement_features, task_features


def _load_yaml(path: Path, label: str, errors: list[str]) -> dict[str, Any]:
    if not path.is_file():
        _error(errors, f"missing required contract artifact: {path}")
        return {}
    try:
        value = yaml.load(path.read_text(encoding="utf-8"), Loader=UniqueKeySafeLoader)
    except yaml.YAMLError as exc:
        message = " ".join(str(exc).split())[:300]
        _error(errors, f"{label}: invalid YAML: {message}")
        return {}
    if not isinstance(value, dict):
        _error(errors, f"{label}: document root must be a mapping")
        return {}
    return value


def load_candidate_scope(path: Path, root: Path, errors: list[str]) -> tuple[str, Scope]:
    """Load the explicit release-candidate scope without inferring planned work."""
    try:
        path.resolve().relative_to(root.resolve())
    except (OSError, ValueError):
        _error(errors, f"candidate scope escapes repository root: {path}")
        return "", {}
    if path.is_symlink():
        _error(errors, f"candidate scope must not be a symbolic link: {path}")
        return "", {}
    before_load_errors = len(errors)
    document = _load_yaml(path, path.name, errors)
    if not document:
        if len(errors) == before_load_errors:
            _error(errors, f"{path.name}: must declare version, candidate, and scope")
        return "", {}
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
        return candidate, {}

    scope: Scope = {}
    entry_keys = {"prd", "requirement", "acceptance_criteria"}
    for index, entry in enumerate(entries, start=1):
        label = f"{path.name}:scope[{index}]"
        if not isinstance(entry, dict):
            _error(errors, f"{label}: entry must be a mapping")
            continue
        if set(entry) != entry_keys:
            _error(errors, f"{label}: expected exactly these keys: {', '.join(sorted(entry_keys))}")
        prd = entry.get("prd")
        requirement = entry.get("requirement")
        raw_criteria = entry.get("acceptance_criteria")
        if not isinstance(prd, str) or PRD_SCOPE_PATTERN.fullmatch(prd) is None:
            _error(errors, f"{label}: prd must be a PRD filename stem")
            continue
        if not isinstance(requirement, str) or re.fullmatch(r"R[0-9]+", requirement) is None:
            _error(errors, f"{label}: requirement must use the R001 form")
            continue
        if not isinstance(raw_criteria, list) or not raw_criteria:
            _error(errors, f"{label}: acceptance_criteria must be a non-empty list")
            continue
        key = (prd, requirement)
        if key in scope:
            _error(errors, f"{label}: duplicate scoped requirement {prd}:{requirement}")
            continue
        criterion_refs: set[tuple[str, int]] = set()
        for raw_reference in raw_criteria:
            if not isinstance(raw_reference, str):
                _error(errors, f"{label}: acceptance criterion references must be strings")
                continue
            match = ACCEPTANCE_REFERENCE_PATTERN.fullmatch(raw_reference)
            if match is None:
                _error(errors, f"{label}: invalid acceptance criterion reference {raw_reference!r}")
                continue
            task, raw_index = match.groups()
            criterion = (task, int(raw_index))
            if criterion in criterion_refs:
                _error(errors, f"{label}: duplicate acceptance criterion {raw_reference}")
                continue
            criterion_refs.add(criterion)
        if criterion_refs:
            scope[key] = criterion_refs
    return candidate, scope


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


def _typescript_tokens(text: str) -> list[tuple[str, str]]:
    """Tokenize enough TypeScript syntax to resolve static test call expressions."""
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
                return tokens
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
                return tokens
            tokens.append(("template" if dynamic_template else "string", "".join(value)))
            continue
        if character.isalpha() or character in {"_", "$"}:
            end = index + 1
            while end < len(text) and (text[end].isalnum() or text[end] in {"_", "$"}):
                end += 1
            tokens.append(("identifier", text[index:end]))
            index = end
            continue
        if character == "/":
            index += 1
            in_character_class = False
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
                    break
                index += 1
            tokens.append(("regex", ""))
            continue
        tokens.append(("punctuation", character))
        index += 1
    return tokens


def _typescript_test_names(path: Path) -> set[str]:
    if path.suffix not in TYPESCRIPT_SUFFIXES or re.search(r"\.(?:test|spec)\.[^.]+$", path.name) is None:
        return set()
    try:
        tokens = _typescript_tokens(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError):
        return set()
    names: set[str] = set()
    index = 0
    while index < len(tokens):
        kind, value = tokens[index]
        if kind != "identifier" or value not in {"test", "it"}:
            index += 1
            continue
        if index > 0 and tokens[index - 1] == ("punctuation", "."):
            index += 1
            continue
        cursor = index + 1
        if cursor < len(tokens) and tokens[cursor] == ("punctuation", "."):
            if cursor + 1 >= len(tokens) or tokens[cursor + 1][0] != "identifier":
                index += 1
                continue
            modifier = tokens[cursor + 1][1]
            if modifier in {"skip", "todo"} or modifier != "only":
                index += 1
                continue
            cursor += 2
        if cursor + 1 < len(tokens) and tokens[cursor] == ("punctuation", "("):
            name_kind, name = tokens[cursor + 1]
            if name_kind == "string":
                names.add(name)
        index += 1
    return names


def _typescript_test_selector_exists(path: Path, selector: str) -> bool:
    return selector in _typescript_test_names(path)


def _safe_file(root: Path, base: Path, reference: str) -> Path | None:
    if not reference or Path(reference).is_absolute():
        return None
    candidate = base / reference
    try:
        resolved = candidate.resolve()
        resolved.relative_to(root.resolve())
        relative = candidate.relative_to(root)
    except (OSError, ValueError):
        return None
    current = root
    for part in relative.parts:
        current /= part
        if current.is_symlink():
            return None
    return resolved if resolved.is_file() else None


def _cargo_workspace_manifests(root: Path) -> list[tuple[Path, dict[str, Any]]]:
    """Return regular, in-repository package manifests declared by the workspace."""
    root_manifest = root / "Cargo.toml"
    if root_manifest.is_symlink() or not root_manifest.is_file():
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
        if manifest.is_symlink() or not manifest.is_file():
            continue
        try:
            manifest.resolve().relative_to(root.resolve())
            document = tomllib.loads(manifest.read_text(encoding="utf-8"))
        except (OSError, ValueError, UnicodeError, tomllib.TOMLDecodeError):
            continue
        if isinstance(document.get("package"), dict):
            packages.append((manifest, document))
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
                configured_path = entry.get("path")
                if not isinstance(target, str) or not isinstance(configured_path, str):
                    continue
                candidate = _safe_file(root, manifest.parent, configured_path)
                if candidate == resolved_source:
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


@functools.lru_cache(maxsize=128)
def _cargo_listed_tests(root_text: str, package: str, target: str, ignored_only: bool) -> frozenset[str] | None:
    """Ask the compiled libtest harness for exact test names.

    Cargo/rustc performs the Rust parsing, so comments, lifetimes, attributes,
    modules, and disabled tests have their real language semantics rather than
    being approximated with a source regex.
    """
    command = [
        "cargo",
        "test",
        "--locked",
        "-p",
        package,
        "--test",
        target,
        "--",
        "--list",
    ]
    if ignored_only:
        command.append("--ignored")
    environment = os.environ.copy()
    environment["CARGO_NET_OFFLINE"] = "true"
    try:
        completed = subprocess.run(
            command,
            cwd=root_text,
            env=environment,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0:
        return None
    names = {
        line.removesuffix(": test")
        for line in completed.stdout.splitlines()
        if line.endswith(": test")
    }
    return frozenset(names)


def _cargo_active_tests(root: Path, package: str, target: str) -> set[str]:
    all_tests = _cargo_listed_tests(str(root.resolve()), package, target, False)
    ignored_tests = _cargo_listed_tests(str(root.resolve()), package, target, True)
    if all_tests is None or ignored_tests is None:
        return set()
    return set(all_tests - ignored_tests)


def _rust_test_selector_exists(root: Path, source: Path, selector: str) -> bool:
    target = _cargo_target_for_source(root, source)
    if target is None:
        return False
    package, target_name = target
    return selector in _cargo_active_tests(root, package, target_name)


def _cargo_command_resolves(root: Path, reference: str) -> bool:
    try:
        tokens = shlex.split(reference)
    except ValueError:
        return False
    if tokens[:2] != ["cargo", "test"]:
        return False
    command_tokens = tokens[2:]
    runner_tokens: list[str] = []
    if "--" in command_tokens:
        separator = command_tokens.index("--")
        runner_tokens = command_tokens[separator + 1 :]
        command_tokens = command_tokens[:separator]
    if runner_tokens not in ([], ["--exact"]):
        return False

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
                return False
            value = command_tokens[index + 1]
            if not value or value.startswith("-"):
                return False
            if token in {"-p", "--package"}:
                if package is not None:
                    return False
                package = value
            else:
                if target is not None:
                    return False
                target = value
            index += 2
            continue
        if token.startswith("-") or selectors:
            return False
        selectors.append(token)
        index += 1
    if package is None or target is None or (runner_tokens == ["--exact"] and not selectors):
        return False
    if _cargo_test_source(root, package, target) is None:
        return False
    active_tests = _cargo_active_tests(root, package, target)
    return selectors[0] in active_tests if selectors else bool(active_tests)


def _npm_test_script_is_runner(script: str) -> bool:
    try:
        tokens = shlex.split(script)
    except ValueError:
        return False
    if not tokens:
        return False
    executable = Path(tokens[0]).name
    if executable in {"vitest", "jest", "mocha", "ava"}:
        return True
    if executable in {"node", "tsx"} and "--test" in tokens[1:]:
        return True
    return False


def _npm_command_resolves(root: Path, reference: str) -> bool:
    try:
        tokens = shlex.split(reference)
    except ValueError:
        return False
    if len(tokens) < 6 or tokens[:2] != ["npm", "--prefix"]:
        return False
    prefix = tokens[2]
    if tokens[3:5] == ["run", "test"]:
        remainder = tokens[5:]
    elif tokens[3] == "test":
        remainder = tokens[4:]
    else:
        return False
    if len(remainder) < 2 or remainder[0] != "--":
        return False
    target_reference = remainder[1]
    selector: str | None = None
    if len(remainder) == 4 and remainder[2] in {"-t", "--testNamePattern", "--test-name-pattern"}:
        selector = remainder[3]
    elif len(remainder) != 2:
        return False

    package_json = _safe_file(root, root, str(Path(prefix) / "package.json"))
    if package_json is None:
        return False
    try:
        package_document = json.loads(package_json.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, ValueError):
        return False
    scripts = package_document.get("scripts") if isinstance(package_document, dict) else None
    test_script = scripts.get("test") if isinstance(scripts, dict) else None
    if not isinstance(test_script, str) or not _npm_test_script_is_runner(test_script):
        return False
    source = _safe_file(root, package_json.parent, target_reference)
    if source is None or source.suffix not in TYPESCRIPT_SUFFIXES:
        return False
    if re.search(r"\.(?:test|spec)\.[^.]+$", source.name) is None:
        return False
    test_names = _typescript_test_names(source)
    return selector in test_names if selector is not None else bool(test_names)


def _validate_test(root: Path, reference: str, errors: list[str], row_label: str) -> None:
    if reference.startswith("cargo "):
        resolved = _cargo_command_resolves(root, reference)
    elif reference.startswith("npm "):
        resolved = _npm_command_resolves(root, reference)
    elif "::" in reference:
        path = _inside_root(root, reference, f"{row_label} test", errors)
        if path is None:
            return
        if not path.is_file():
            resolved = False
        else:
            selectors = reference.split("::")[1:]
            relative_parts = Path(reference.split("::", 1)[0]).parts
            if path.suffix == ".py":
                resolved = "tests" in relative_parts and _python_test_selector_exists(path, selectors)
            elif path.suffix == ".rs":
                selector = "::".join(selectors)
                resolved = bool(selector) and _rust_test_selector_exists(root, path, selector)
            elif path.suffix in TYPESCRIPT_SUFFIXES:
                resolved = len(selectors) == 1 and _typescript_test_selector_exists(path, selectors[0])
            else:
                resolved = False
    else:
        resolved = False
    if not resolved:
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


def _validate_candidate_scope(
    scope: Scope,
    requirements: dict[str, set[str]],
    criteria: dict[str, dict[str, list[str]]],
    requirement_features: dict[str, dict[str, str]],
    task_features: dict[str, dict[str, str]],
    errors: list[str],
) -> None:
    for (prd, requirement), criterion_refs in sorted(scope.items()):
        qualified_requirement = f"{prd}:{requirement}"
        if prd not in requirements or requirement not in requirements[prd]:
            _error(errors, f"candidate scope references unknown requirement {qualified_requirement}")
            continue
        requirement_feature = requirement_features.get(prd, {}).get(requirement)
        for task, criterion_index in sorted(criterion_refs):
            reference = f"{task}:{criterion_index}"
            available = criteria.get(prd, {}).get(task, [])
            if criterion_index > len(available):
                _error(errors, f"candidate scope references unknown acceptance criterion {prd}:{reference}")
                continue
            task_feature = task_features.get(prd, {}).get(task)
            if requirement_feature is not None and task_feature != requirement_feature:
                if task_feature is None:
                    _error(errors, f"candidate scope acceptance criterion {prd}:{reference} has no owning feature")
                else:
                    _error(
                        errors,
                        f"candidate scope: {qualified_requirement} is owned by {requirement_feature}, but "
                        f"{prd}:{task} belongs to {task_feature}",
                    )


def check_traceability(
    root: Path, matrix: Path | None = None, scope_path: Path | None = None
) -> tuple[list[str], dict[str, int]]:
    """Return all traceability discrepancies and a compact validation summary."""
    root = root.resolve()
    errors: list[str] = []
    matrix_path = matrix or root / "contracts" / "contract-matrix.md"
    if not matrix_path.is_absolute():
        matrix_path = root / matrix_path
    candidate_scope_path = scope_path or root / "contracts" / "traceability-scope.yaml"
    if not candidate_scope_path.is_absolute():
        candidate_scope_path = root / candidate_scope_path
    _, scope = load_candidate_scope(candidate_scope_path, root, errors)
    rows = parse_matrix(matrix_path, errors)
    requirements, criteria, requirement_features, task_features = parse_prds(root, scope, errors)
    _validate_candidate_scope(scope, requirements, criteria, requirement_features, task_features, errors)
    operations, events = load_contract_references(root, errors)
    covered: set[tuple[str, str]] = set()
    covered_criteria: set[tuple[str, str, str, int]] = set()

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
        elif scope_key not in scope:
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
            if (task, criterion_index) not in scope.get(scope_key, set()):
                _error(errors, f"{row_label}: out-of-scope acceptance criterion {prd_value}:{reference}")
                continue
            requirement_feature = requirement_features.get(prd_value, {}).get(requirement)
            task_feature = task_features.get(prd_value, {}).get(task)
            if requirement_feature is not None and task_feature == requirement_feature:
                covered_criteria.add((prd_value, requirement, task, criterion_index))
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

    for (prd, requirement), criterion_refs in sorted(scope.items()):
        if (prd, requirement) not in covered:
            _error(errors, f"shipping requirement {prd}:{requirement} is missing from contract-matrix.md")
        for task, criterion_index in sorted(criterion_refs):
            if (prd, requirement, task, criterion_index) not in covered_criteria:
                _error(
                    errors,
                    f"shipping acceptance criterion {prd}:{task}:{criterion_index} "
                    "is missing from contract-matrix.md",
                )

    summary = {
        "requirements": len(scope),
        "criteria": sum(len(values) for values in scope.values()),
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
