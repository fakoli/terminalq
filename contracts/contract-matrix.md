# Contract Traceability Matrix

This candidate-scoped matrix records the minimal T518 contract-gate evidence for the task-level scope declared in `traceability-scope.yaml`. The broader foundation matrix remains owned by T125 and can be reconciled by the coordinator when that branch lands.

| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |
|---|---|---|---|---|---|
| R001 | terminalq-05-qualification | T518:1 | operation:healthGet | contracts/examples/health.json | contracts/tests/test_contract_tools.py::ContractValidatorTests::test_rejects_invalid_openapi_and_names_discrepancy; contracts/tests/test_contract_tools.py::ContractValidatorTests::test_rejects_example_file_the_validator_would_otherwise_ignore |
| R002 | terminalq-05-qualification | T518:1 | operation:healthGet | contracts/examples/health.json | contracts/tests/test_contract_tools.py::ContractValidatorTests::test_rejects_invalid_openapi_and_names_discrepancy |
| R003 | terminalq-05-qualification | T518:3 | operation:healthGet | contracts/examples/health.json | contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_accepts_resolved_requirement_mapping; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_rejects_and_names_every_unresolved_reference |
| R004 | terminalq-05-qualification | T518:2 | operation:healthGet | contracts/examples/health.json | contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_rejects_and_names_every_unresolved_reference |
