# Contract Traceability Matrix

This candidate-scoped matrix records the minimal T518 contract-gate evidence for the task-level scope declared in `traceability-scope.yaml`. The broader foundation matrix remains owned by T125 and can be reconciled by the coordinator when that branch lands.

| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |
|---|---|---|---|---|---|
| R001 | terminalq-05-qualification | T518:1; T518:3 | operation:healthGet | scenarios/contract-gates-t518.json#t518-contract-validation | contracts/tests/test_contract_tools.py::RepositoryTraceabilityTests::test_t518_contract_validation_scenario |
| R004 | terminalq-05-qualification | T518:2 | operation:healthGet | scenarios/contract-gates-t518.json#t518-traceability | contracts/tests/test_contract_tools.py::RepositoryTraceabilityTests::test_t518_traceability_scenario |
