# Contract Traceability Matrix

This candidate-scoped matrix records the minimal T518 contract-gate evidence for the task-level scope declared in `traceability-scope.yaml`. The broader foundation matrix remains owned by T125 and can be reconciled by the coordinator when that branch lands.

| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |
|---|---|---|---|---|---|
| R001 | terminalq-05-qualification | T518:1; T518:3 | invariant:prds/terminalq-05-qualification.md#t518-author-contract-validation-and-traceability-gate-scripts | scenarios/contract-gates-t518.json#t518-contract-validation | contracts/tests/test_contract_tools.py::RepositoryTraceabilityTests::test_t518_contract_validation_scenario; contracts/tests/test_contract_tools.py::ContractValidatorTests::test_accepts_valid_contract_and_mapped_example; contracts/tests/test_contract_tools.py::ContractValidatorTests::test_rejects_invalid_openapi_and_names_discrepancy |
| R004 | terminalq-05-qualification | T518:2 | invariant:prds/terminalq-05-qualification.md#t518-author-contract-validation-and-traceability-gate-scripts | scenarios/contract-gates-t518.json#t518-traceability | contracts/tests/test_contract_tools.py::RepositoryTraceabilityTests::test_t518_traceability_scenario; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_accepts_resolved_requirement_mapping; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_rejects_and_names_every_unresolved_reference |
