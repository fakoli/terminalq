use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use terminalq_qualification::live::{
    AuthorizationField, Capability, CostAuthorization, DataScope, LOCAL_ANVIL_CAPABILITY,
    LOCAL_ANVIL_DESTINATION, LOCAL_SMOKE_OPT_IN, LOCAL_TEST_BOOK_SCOPE, LiveAuthorization,
    LiveDestination, LiveGateError, LiveVerificationGate, LocalAnvilSmokeAdapter,
    LocalAnvilSmokeRequest, SmokeObservation,
};

#[derive(Default)]
struct RecordingAdapter {
    calls: usize,
    request: Option<(Capability, LiveDestination, DataScope, CostAuthorization)>,
    observed_paid_spend_microunits: u64,
}

impl LocalAnvilSmokeAdapter for RecordingAdapter {
    type Error = &'static str;

    fn verify_local_test_book(
        &mut self,
        request: &LocalAnvilSmokeRequest<'_>,
    ) -> Result<SmokeObservation, Self::Error> {
        self.calls += 1;
        self.request = Some((
            request.capability.clone(),
            request.destination.clone(),
            request.data_scope.clone(),
            request.cost,
        ));
        Ok(SmokeObservation::new(self.observed_paid_spend_microunits))
    }
}

fn loopback_destination() -> LiveDestination {
    LiveDestination::new(
        LOCAL_ANVIL_DESTINATION,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9411),
    )
}

fn complete_authorization() -> LiveAuthorization {
    LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(loopback_destination())
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend)
}

#[test]
fn default_and_invalid_opt_in_never_invoke_a_live_adapter() {
    let authorization = complete_authorization();
    let declared = [Capability::new(LOCAL_ANVIL_CAPABILITY)];

    for gate in [
        LiveVerificationGate::default(),
        LiveVerificationGate::from_opt_in_value(None),
        LiveVerificationGate::from_opt_in_value(Some("true")),
        LiveVerificationGate::from_opt_in_value(Some("local-anvil")),
    ] {
        let mut adapter = RecordingAdapter::default();
        let error = gate
            .run_local_anvil_smoke(&authorization, &declared, &mut adapter)
            .expect_err("live verification must be opt-in");
        assert_eq!(error, LiveGateError::NotOptedIn);
        assert_eq!(
            adapter.calls, 0,
            "refusal must happen before adapter access"
        );
    }
}

#[test]
fn every_authorization_dimension_is_explicit_and_checked_before_adapter_access() {
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let declared = [Capability::new(LOCAL_ANVIL_CAPABILITY)];
    let cases = [
        (
            LiveAuthorization::default()
                .authorize_destination(loopback_destination())
                .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
                .authorize_cost(CostAuthorization::NoPaidSpend),
            AuthorizationField::Capability,
        ),
        (
            LiveAuthorization::default()
                .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
                .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
                .authorize_cost(CostAuthorization::NoPaidSpend),
            AuthorizationField::Destination,
        ),
        (
            LiveAuthorization::default()
                .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
                .authorize_destination(loopback_destination())
                .authorize_cost(CostAuthorization::NoPaidSpend),
            AuthorizationField::DataScope,
        ),
        (
            LiveAuthorization::default()
                .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
                .authorize_destination(loopback_destination())
                .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE)),
            AuthorizationField::Cost,
        ),
    ];

    for (authorization, missing) in cases {
        let mut adapter = RecordingAdapter::default();
        let error = gate
            .run_local_anvil_smoke(&authorization, &declared, &mut adapter)
            .expect_err("incomplete authorization must be refused");
        assert_eq!(error, LiveGateError::MissingAuthorization(missing));
        assert_eq!(
            adapter.calls, 0,
            "refusal must happen before adapter access"
        );
    }
}

#[test]
fn local_smoke_rejects_wrong_capability_destination_scope_and_paid_cost() {
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let declared = [Capability::new(LOCAL_ANVIL_CAPABILITY)];
    let non_loopback = LiveDestination::new(
        LOCAL_ANVIL_DESTINATION,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), 9411),
    );
    let cases = [
        complete_authorization().authorize_capability(Capability::new("hosted-provider")),
        complete_authorization().authorize_destination(non_loopback),
        complete_authorization().authorize_data_scope(DataScope::new("real-portfolio")),
        complete_authorization().authorize_cost(CostAuthorization::PaidSpend {
            maximum_microunits: 1,
        }),
    ];

    for authorization in cases {
        let mut adapter = RecordingAdapter::default();
        let error = gate
            .run_local_anvil_smoke(&authorization, &declared, &mut adapter)
            .expect_err("the local no-spend policy must fail closed");
        assert!(matches!(error, LiveGateError::PolicyViolation(_)));
        assert_eq!(
            adapter.calls, 0,
            "refusal must happen before adapter access"
        );
    }
}

#[test]
fn authorized_local_anvil_smoke_records_only_exercised_capability_as_verified() {
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let authorization = complete_authorization();
    let local = Capability::new(LOCAL_ANVIL_CAPABILITY);
    let declared = [
        local.clone(),
        Capability::new("hosted-model"),
        Capability::new("personal-market-data"),
        Capability::new("hosted-model"),
    ];
    let mut adapter = RecordingAdapter::default();

    let evidence = gate
        .run_local_anvil_smoke(&authorization, &declared, &mut adapter)
        .expect("authorized local smoke");

    assert_eq!(adapter.calls, 1);
    assert_eq!(
        adapter.request,
        Some((
            local.clone(),
            loopback_destination(),
            DataScope::new(LOCAL_TEST_BOOK_SCOPE),
            CostAuthorization::NoPaidSpend,
        ))
    );
    assert_eq!(evidence.verified_capabilities, vec![local]);
    assert_eq!(
        evidence.unverified_capabilities,
        vec![
            Capability::new("hosted-model"),
            Capability::new("personal-market-data"),
        ]
    );
    assert_eq!(evidence.paid_spend_microunits, 0);
}

#[test]
fn smoke_fails_if_adapter_reports_any_paid_spend() {
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let authorization = complete_authorization();
    let declared = [Capability::new(LOCAL_ANVIL_CAPABILITY)];
    let mut adapter = RecordingAdapter {
        observed_paid_spend_microunits: 1,
        ..RecordingAdapter::default()
    };

    let error = gate
        .run_local_anvil_smoke(&authorization, &declared, &mut adapter)
        .expect_err("paid spend invalidates local smoke evidence");

    assert_eq!(error, LiveGateError::PaidSpendObserved { microunits: 1 });
    assert_eq!(adapter.calls, 1);
}
