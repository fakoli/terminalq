//! TDD verification suite for T406:
//! - Monotonic policy-epoch `RevocationBus` with immediate (`<= 1s`)
//!   invalidation of dependent grants, pending disclosures and cached entries
//!   upon service binding revocation, account disconnection, room member
//!   removal, grant expiry and policy version advances.
//! - Pre-execution, pre-delivery and pre-persistence reauthorization gates for
//!   queued and in-flight work, plus partial-failure isolation during bot
//!   handoffs so expired authorizations block only dependent operations without
//!   discarding unrelated permitted work.
//! - `AuthPartitionedCache` binding `(account_ref,
//!   effective_auth_context_digest, policy_version)` so cross-principal,
//!   cross-scope, cross-room, cross-binding or stale-epoch cache hits are
//!   impossible.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::policy::ServiceScope;
use terminalq_domain::room::RoomId;
use terminalq_runtime::auth_cache::{
    AuthCacheKey, AuthPartitionedCache, CacheAccessDescriptor, CacheError, CacheLookup,
    DEFAULT_MAX_CACHE_ENTRIES, EffectiveAuthContext, EffectiveAuthContextDigest,
    EffectiveAuthContextSpec,
};
use terminalq_runtime::revocation_bus::{
    AccountRef, AuthorizationGrantSpec, BotHandoffOutcome, BotHandoffStep, DisclosureAudienceScope,
    DisclosureStatus, GrantStatus, MAX_REVOCATION_PROPAGATION_WINDOW, PendingDisclosureSpec,
    ReauthorizationStage, RevocationBus, RevocationError, RevocationEvent, RevocationReason,
    ServiceBindingRegistration, WorkAuthorization, execute_bot_handoff_with_clock,
};

fn ts(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, min, sec)
        .single()
        .expect("valid UTC timestamp")
}

fn principal_id(raw: &str) -> PrincipalId {
    PrincipalId::parse(raw).expect("valid principal id")
}

fn human_principal(raw: &str, name: &str) -> Principal {
    Principal::new(principal_id(raw), PrincipalKind::Human, name).expect("valid human principal")
}

fn bot_principal(raw: &str, name: &str) -> Principal {
    Principal::new(principal_id(raw), PrincipalKind::Bot, name).expect("valid bot principal")
}

fn bot_id(raw: &str) -> BotId {
    BotId::parse(raw).expect("valid bot id")
}

fn room_id(raw: &str) -> RoomId {
    RoomId::parse(raw).expect("valid room id")
}

fn account_ref(raw: &str) -> AccountRef {
    AccountRef::parse(raw).expect("valid account_ref")
}

fn scopes(items: &[&str]) -> BTreeSet<ServiceScope> {
    items
        .iter()
        .map(|s| ServiceScope::parse(*s).expect("valid service scope"))
        .collect()
}

fn sha256_hex(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

#[tokio::test]
async fn revoke_service_binding_propagates_within_1s_and_invalidates_dependents() {
    let bus = RevocationBus::new();
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), DEFAULT_MAX_CACHE_ENTRIES).expect("cache");
    let mut rx = bus.subscribe();

    let alice = principal_id("prn_owner_alice");
    let analyst = bot_id("bot_portfolio_analyst");
    let room = room_id("rm_alpha_desk");
    let acct_core = account_ref("synth-acct-core-01");
    let acct_watch = account_ref("synth-watch-01");
    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t1 = ts(2026, 12, 26, 10, 1, 0);
    let exp = ts(2026, 12, 26, 11, 0, 0);

    bus.register_service_binding(ServiceBindingRegistration {
        binding_id: "bnd_portfolio_001".to_string(),
        owner_principal_id: alice.clone(),
        account_ref: acct_core.clone(),
        policy_version: 1,
    })
    .expect("register portfolio binding");
    bus.register_service_binding(ServiceBindingRegistration {
        binding_id: "bnd_watchlist_001".to_string(),
        owner_principal_id: alice.clone(),
        account_ref: acct_watch.clone(),
        policy_version: 1,
    })
    .expect("register watchlist binding");

    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_portfolio_001".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(analyst.clone()),
        room_id: Some(room.clone()),
        binding_id: Some("bnd_portfolio_001".to_string()),
        account_ref: acct_core.clone(),
        scopes: scopes(&["portfolio.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: exp,
    })
    .expect("register portfolio grant");
    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_watchlist_001".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(analyst.clone()),
        room_id: Some(room.clone()),
        binding_id: Some("bnd_watchlist_001".to_string()),
        account_ref: acct_watch.clone(),
        scopes: scopes(&["watchlist.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: exp,
    })
    .expect("register watchlist grant");

    bus.register_pending_disclosure(PendingDisclosureSpec {
        disclosure_id: "dsc_portfolio_001".to_string(),
        owner_principal_id: alice.clone(),
        requester_bot_id: analyst.clone(),
        destination_room_id: room.clone(),
        source_binding_id: Some("bnd_portfolio_001".to_string()),
        account_ref: None,
        source_grant_id: Some("grt_portfolio_001".to_string()),
        audience_scope: DisclosureAudienceScope::RoomMembers,
        content_sha256: sha256_hex('a'),
        policy_version: 1,
        created_at: t0,
        expires_at: exp,
    })
    .expect("register portfolio disclosure");
    bus.register_pending_disclosure(PendingDisclosureSpec {
        disclosure_id: "dsc_watchlist_001".to_string(),
        owner_principal_id: alice.clone(),
        requester_bot_id: analyst.clone(),
        destination_room_id: room.clone(),
        source_binding_id: Some("bnd_watchlist_001".to_string()),
        account_ref: None,
        source_grant_id: Some("grt_watchlist_001".to_string()),
        audience_scope: DisclosureAudienceScope::RoomMembers,
        content_sha256: sha256_hex('b'),
        policy_version: 1,
        created_at: t0,
        expires_at: exp,
    })
    .expect("register watchlist disclosure");

    let portfolio_desc = CacheAccessDescriptor::new(
        acct_core.clone(),
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice.clone(),
            acting_bot_id: Some(analyst.clone()),
            room_id: Some(room.clone()),
            binding_id: Some("bnd_portfolio_001".to_string()),
            grant_id: Some("grt_portfolio_001".to_string()),
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("portfolio context"),
        1,
        "portfolio:positions",
    )
    .expect("portfolio descriptor");
    let watchlist_desc = CacheAccessDescriptor::new(
        acct_watch.clone(),
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice.clone(),
            acting_bot_id: Some(analyst.clone()),
            room_id: Some(room.clone()),
            binding_id: Some("bnd_watchlist_001".to_string()),
            grant_id: Some("grt_watchlist_001".to_string()),
            effective_scopes: scopes(&["watchlist.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("watchlist context"),
        1,
        "watchlist:symbols",
    )
    .expect("watchlist descriptor");

    cache
        .put(
            &portfolio_desc,
            "private-holdings-snapshot".to_string(),
            t0,
            Duration::from_secs(300),
        )
        .expect("store portfolio cache");
    cache
        .put(
            &watchlist_desc,
            "watchlist-symbols-snapshot".to_string(),
            t0,
            Duration::from_secs(300),
        )
        .expect("store watchlist cache");
    assert_eq!(cache.len(), 2);

    let start = Instant::now();
    let receipt = bus
        .revoke_service_binding("bnd_portfolio_001", t1)
        .expect("revoke portfolio binding");
    let event = tokio::time::timeout(MAX_REVOCATION_PROPAGATION_WINDOW, rx.recv())
        .await
        .expect("event must arrive within <=1s")
        .expect("broadcast channel open");
    let elapsed = start.elapsed();

    assert!(elapsed <= MAX_REVOCATION_PROPAGATION_WINDOW);
    assert!(receipt.within_propagation_sla());
    assert_eq!(receipt.revocation_epoch, 2);
    assert_eq!(bus.epoch(), 2);
    assert_eq!(
        receipt.invalidated_grant_ids,
        vec!["grt_portfolio_001".to_string()]
    );
    assert_eq!(
        receipt.invalidated_disclosure_ids,
        vec!["dsc_portfolio_001".to_string()]
    );
    assert_eq!(receipt.invalidated_cache_entries, 1);
    assert!(matches!(
        event,
        RevocationEvent::ServiceBindingRevoked {
            ref binding_id,
            epoch: 2,
            ..
        } if binding_id == "bnd_portfolio_001"
    ));

    // Very next call on revoked binding is immediately blocked everywhere.
    assert!(matches!(
        cache.get(&portfolio_desc, t1),
        CacheLookup::Revoked(RevocationReason::ServiceBindingRevoked {
            ref binding_id,
            epoch: 2,
        }) if binding_id == "bnd_portfolio_001"
    ));
    assert!(matches!(
        cache.put(
            &portfolio_desc,
            "stale".to_string(),
            t1,
            Duration::from_secs(60)
        ),
        Err(CacheError::Revoked {
            reason: RevocationReason::ServiceBindingRevoked { .. }
        })
    ));
    let grant = bus.get_grant("grt_portfolio_001").expect("grant present");
    assert!(matches!(
        grant.status,
        GrantStatus::Revoked { epoch: 2, .. }
    ));
    let disclosure = bus
        .get_disclosure("dsc_portfolio_001")
        .expect("disclosure present");
    assert!(matches!(
        disclosure.status,
        DisclosureStatus::Invalidated { epoch: 2, .. }
    ));

    let work = WorkAuthorization {
        operation_id: "op_next_call".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(analyst.clone()),
        room_id: Some(room.clone()),
        binding_id: Some("bnd_portfolio_001".to_string()),
        account_ref: Some(acct_core),
        grant_id: Some("grt_portfolio_001".to_string()),
        required_scopes: scopes(&["portfolio.read"]),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 1,
    };
    let denied = bus
        .reauthorize_pre_execution(&work, t1)
        .expect_err("next call must fail closed");
    assert_eq!(denied.stage, ReauthorizationStage::PreExecution);
    assert!(matches!(
        denied.reason,
        RevocationReason::ServiceBindingRevoked { .. }
    ));

    // Unrelated binding, grant, disclosure and cache entry remain active.
    assert_eq!(
        cache.get(&watchlist_desc, t1),
        CacheLookup::Hit("watchlist-symbols-snapshot".to_string())
    );
    assert_eq!(
        bus.get_grant("grt_watchlist_001")
            .expect("watchlist grant")
            .status,
        GrantStatus::Active
    );
    assert_eq!(
        bus.get_disclosure("dsc_watchlist_001")
            .expect("watchlist disclosure")
            .status,
        DisclosureStatus::Pending
    );
}

#[test]
fn disconnect_account_cascades_across_bindings_grants_disclosures_and_caches() {
    let bus = RevocationBus::new();
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), DEFAULT_MAX_CACHE_ENTRIES).expect("cache");

    let alice = principal_id("prn_owner_alice");
    let bob = principal_id("prn_owner_bob");
    let analyst = bot_id("bot_portfolio_analyst");
    let room = room_id("rm_alpha_desk");
    let shared_acct_name = account_ref("synth-acct-core-01");
    let other_acct = account_ref("synth-watch-01");
    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t1 = ts(2026, 12, 26, 10, 2, 0);
    let exp = ts(2026, 12, 26, 12, 0, 0);

    // Alice has two bindings on synth-acct-core-01 and one on synth-watch-01.
    for (bid, owner, acct) in [
        ("bnd_alice_core_a", &alice, &shared_acct_name),
        ("bnd_alice_core_b", &alice, &shared_acct_name),
        ("bnd_alice_watch", &alice, &other_acct),
        ("bnd_bob_core", &bob, &shared_acct_name),
    ] {
        bus.register_service_binding(ServiceBindingRegistration {
            binding_id: bid.to_string(),
            owner_principal_id: owner.clone(),
            account_ref: acct.clone(),
            policy_version: 1,
        })
        .expect("register binding");
    }

    for (gid, owner, bid, acct, sc) in [
        (
            "grt_alice_core_a",
            &alice,
            "bnd_alice_core_a",
            &shared_acct_name,
            "portfolio.read",
        ),
        (
            "grt_alice_core_b",
            &alice,
            "bnd_alice_core_b",
            &shared_acct_name,
            "market_data.read",
        ),
        (
            "grt_alice_watch",
            &alice,
            "bnd_alice_watch",
            &other_acct,
            "watchlist.read",
        ),
        (
            "grt_bob_core",
            &bob,
            "bnd_bob_core",
            &shared_acct_name,
            "portfolio.read",
        ),
    ] {
        bus.register_grant(AuthorizationGrantSpec {
            grant_id: gid.to_string(),
            owner_principal_id: owner.clone(),
            acting_bot_id: Some(analyst.clone()),
            room_id: Some(room.clone()),
            binding_id: Some(bid.to_string()),
            account_ref: acct.clone(),
            scopes: scopes(&[sc]),
            policy_version: 1,
            issued_at: t0,
            expires_at: exp,
        })
        .expect("register grant");
    }

    bus.register_pending_disclosure(PendingDisclosureSpec {
        disclosure_id: "dsc_alice_core".to_string(),
        owner_principal_id: alice.clone(),
        requester_bot_id: analyst.clone(),
        destination_room_id: room.clone(),
        source_binding_id: Some("bnd_alice_core_a".to_string()),
        account_ref: None,
        source_grant_id: Some("grt_alice_core_a".to_string()),
        audience_scope: DisclosureAudienceScope::RoomMembers,
        content_sha256: sha256_hex('c'),
        policy_version: 1,
        created_at: t0,
        expires_at: exp,
    })
    .expect("register disclosure");

    let mk_desc = |owner: &PrincipalId, bid: &str, gid: &str, acct: &AccountRef, sc: &str| {
        CacheAccessDescriptor::new(
            acct.clone(),
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: owner.clone(),
                acting_bot_id: Some(analyst.clone()),
                room_id: Some(room.clone()),
                binding_id: Some(bid.to_string()),
                grant_id: Some(gid.to_string()),
                effective_scopes: scopes(&[sc]),
                audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
            })
            .expect("ctx"),
            1,
            "summary",
        )
        .expect("desc")
    };

    let d_alice_a = mk_desc(
        &alice,
        "bnd_alice_core_a",
        "grt_alice_core_a",
        &shared_acct_name,
        "portfolio.read",
    );
    let d_alice_b = mk_desc(
        &alice,
        "bnd_alice_core_b",
        "grt_alice_core_b",
        &shared_acct_name,
        "market_data.read",
    );
    let d_alice_w = mk_desc(
        &alice,
        "bnd_alice_watch",
        "grt_alice_watch",
        &other_acct,
        "watchlist.read",
    );
    let d_bob = mk_desc(
        &bob,
        "bnd_bob_core",
        "grt_bob_core",
        &shared_acct_name,
        "portfolio.read",
    );

    for (desc, val) in [
        (&d_alice_a, "alice-core-a"),
        (&d_alice_b, "alice-core-b"),
        (&d_alice_w, "alice-watch"),
        (&d_bob, "bob-core"),
    ] {
        cache
            .put(desc, val.to_string(), t0, Duration::from_secs(300))
            .expect("put");
    }

    let receipt = bus
        .disconnect_account(&alice, shared_acct_name.clone(), t1)
        .expect("disconnect alice core account");
    assert!(receipt.within_propagation_sla());
    assert_eq!(receipt.revocation_epoch, 2);
    assert_eq!(receipt.invalidated_cache_entries, 2);
    assert_eq!(
        receipt.invalidated_grant_ids,
        vec![
            "grt_alice_core_a".to_string(),
            "grt_alice_core_b".to_string()
        ]
    );
    assert_eq!(
        receipt.invalidated_disclosure_ids,
        vec!["dsc_alice_core".to_string()]
    );

    // Both Alice bindings on disconnected account are blocked immediately.
    assert!(matches!(
        cache.get(&d_alice_a, t1),
        CacheLookup::Revoked(RevocationReason::ServiceBindingRevoked { .. })
            | CacheLookup::Revoked(RevocationReason::AccountDisconnected { .. })
    ));
    assert!(matches!(
        cache.get(&d_alice_b, t1),
        CacheLookup::Revoked(RevocationReason::ServiceBindingRevoked { .. })
            | CacheLookup::Revoked(RevocationReason::AccountDisconnected { .. })
    ));
    assert!(matches!(
        bus.get_disclosure("dsc_alice_core")
            .expect("disclosure")
            .status,
        DisclosureStatus::Invalidated { epoch: 2, .. }
    ));

    // Registering a new grant on Alice's disconnected account fails closed.
    assert!(matches!(
        bus.register_grant(AuthorizationGrantSpec {
            grant_id: "grt_alice_reopen".to_string(),
            owner_principal_id: alice.clone(),
            acting_bot_id: None,
            room_id: None,
            binding_id: None,
            account_ref: shared_acct_name,
            scopes: scopes(&["portfolio.read"]),
            policy_version: 1,
            issued_at: t1,
            expires_at: exp,
        }),
        Err(RevocationError::AlreadyRevoked(
            RevocationReason::AccountDisconnected { .. }
        ))
    ));

    // Alice's other account AND Bob's independently owned account remain unaffected.
    assert_eq!(
        cache.get(&d_alice_w, t1),
        CacheLookup::Hit("alice-watch".to_string())
    );
    assert_eq!(
        cache.get(&d_bob, t1),
        CacheLookup::Hit("bob-core".to_string())
    );
}

#[test]
fn remove_room_member_invalidates_member_grants_room_disclosures_and_caches() {
    let bus = RevocationBus::new();
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), DEFAULT_MAX_CACHE_ENTRIES).expect("cache");

    let alice = principal_id("prn_owner_alice");
    let bob = principal_id("prn_member_bob");
    let analyst = bot_id("bot_portfolio_analyst");
    let room_alpha = room_id("rm_alpha_desk");
    let room_beta = room_id("rm_beta_desk");
    let acct = account_ref("synth-acct-core-01");
    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t1 = ts(2026, 12, 26, 10, 1, 0);
    let exp = ts(2026, 12, 26, 12, 0, 0);

    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_bob_alpha".to_string(),
        owner_principal_id: bob.clone(),
        acting_bot_id: Some(analyst.clone()),
        room_id: Some(room_alpha.clone()),
        binding_id: None,
        account_ref: acct.clone(),
        scopes: scopes(&["market_data.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: exp,
    })
    .expect("bob alpha grant");
    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_bob_beta".to_string(),
        owner_principal_id: bob.clone(),
        acting_bot_id: Some(analyst.clone()),
        room_id: Some(room_beta.clone()),
        binding_id: None,
        account_ref: acct.clone(),
        scopes: scopes(&["market_data.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: exp,
    })
    .expect("bob beta grant");

    // Alice has a pending disclosure targeting room_alpha's members.
    bus.register_pending_disclosure(PendingDisclosureSpec {
        disclosure_id: "dsc_alpha_room".to_string(),
        owner_principal_id: alice.clone(),
        requester_bot_id: analyst.clone(),
        destination_room_id: room_alpha.clone(),
        source_binding_id: None,
        account_ref: Some(acct.clone()),
        source_grant_id: None,
        audience_scope: DisclosureAudienceScope::RoomMembers,
        content_sha256: sha256_hex('d'),
        policy_version: 1,
        created_at: t0,
        expires_at: exp,
    })
    .expect("alice room disclosure");

    let bob_alpha_desc = CacheAccessDescriptor::new(
        acct.clone(),
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: bob.clone(),
            acting_bot_id: Some(analyst.clone()),
            room_id: Some(room_alpha.clone()),
            binding_id: None,
            grant_id: Some("grt_bob_alpha".to_string()),
            effective_scopes: scopes(&["market_data.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("ctx"),
        1,
        "quote:aapl",
    )
    .expect("desc");
    let bob_beta_desc = CacheAccessDescriptor::new(
        acct.clone(),
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: bob.clone(),
            acting_bot_id: Some(analyst.clone()),
            room_id: Some(room_beta.clone()),
            binding_id: None,
            grant_id: Some("grt_bob_beta".to_string()),
            effective_scopes: scopes(&["market_data.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("ctx"),
        1,
        "quote:aapl",
    )
    .expect("desc");
    let alice_room_audience_desc = CacheAccessDescriptor::new(
        acct.clone(),
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice.clone(),
            acting_bot_id: Some(analyst.clone()),
            room_id: Some(room_alpha.clone()),
            binding_id: None,
            grant_id: None,
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: Some(DisclosureAudienceScope::RoomMembers),
        })
        .expect("ctx"),
        1,
        "room_summary",
    )
    .expect("desc");
    let alice_private_desc = CacheAccessDescriptor::new(
        acct,
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice.clone(),
            acting_bot_id: Some(analyst),
            room_id: Some(room_alpha.clone()),
            binding_id: None,
            grant_id: None,
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("ctx"),
        1,
        "private_summary",
    )
    .expect("desc");

    let fetch_epoch_before_removal = cache
        .authorize_fetch(&alice_room_audience_desc, t0)
        .expect("authorize before removal");
    cache
        .put(
            &bob_alpha_desc,
            "bob-alpha".to_string(),
            t0,
            Duration::from_secs(300),
        )
        .expect("put bob alpha");
    cache
        .put(
            &bob_beta_desc,
            "bob-beta".to_string(),
            t0,
            Duration::from_secs(300),
        )
        .expect("put bob beta");
    cache
        .put(
            &alice_room_audience_desc,
            "alice-room-shared".to_string(),
            t0,
            Duration::from_secs(300),
        )
        .expect("put alice room shared");
    cache
        .put(
            &alice_private_desc,
            "alice-private".to_string(),
            t0,
            Duration::from_secs(300),
        )
        .expect("put alice private");

    let receipt = bus
        .remove_room_member(&room_alpha, &bob, t1)
        .expect("remove bob from room_alpha");
    assert!(receipt.within_propagation_sla());
    assert_eq!(receipt.revocation_epoch, 2);
    assert_eq!(
        receipt.invalidated_grant_ids,
        vec!["grt_bob_alpha".to_string()]
    );
    assert_eq!(
        receipt.invalidated_disclosure_ids,
        vec!["dsc_alpha_room".to_string()]
    );
    // Purges Bob's room_alpha entry + Alice's RoomMembers entry in room_alpha.
    assert_eq!(receipt.invalidated_cache_entries, 2);

    // Bob is blocked immediately in room_alpha.
    assert!(matches!(
        cache.get(&bob_alpha_desc, t1),
        CacheLookup::Revoked(RevocationReason::RoomMemberRemoved {
            ref room_id,
            ref principal_id,
            epoch: 2,
        }) if room_id == "rm_alpha_desk" && principal_id == "prn_member_bob"
    ));

    // Alice's room-audience disclosure is invalidated because room membership changed (R006).
    assert!(matches!(
        bus.get_disclosure("dsc_alpha_room")
            .expect("disclosure")
            .status,
        DisclosureStatus::Invalidated { epoch: 2, .. }
    ));

    // Stale in-flight room-audience write started before Bob's removal is blocked.
    assert!(matches!(
        cache.put_from_fetch(
            &alice_room_audience_desc,
            fetch_epoch_before_removal,
            "stale-room-summary".to_string(),
            t1,
            Duration::from_secs(60),
        ),
        Err(CacheError::Revoked {
            reason: RevocationReason::StaleAuthorizationEpoch { .. }
        })
    ));

    // Bob's unrelated work in room_beta and Alice's OwnerOnly private cache survive.
    assert_eq!(
        cache.get(&bob_beta_desc, t1),
        CacheLookup::Hit("bob-beta".to_string())
    );
    assert_eq!(
        cache.get(&alice_private_desc, t1),
        CacheLookup::Hit("alice-private".to_string())
    );
}

#[test]
fn grant_expiry_blocks_immediately_and_sweep_advances_epoch_within_1s() {
    let bus = RevocationBus::new();
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), DEFAULT_MAX_CACHE_ENTRIES).expect("cache");

    let alice = principal_id("prn_owner_alice");
    let analyst = bot_id("bot_portfolio_analyst");
    let room = room_id("rm_alpha_desk");
    let acct = account_ref("synth-acct-core-01");
    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t_before = ts(2026, 12, 26, 10, 0, 9);
    let t_exp = ts(2026, 12, 26, 10, 0, 10);

    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_short_001".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(analyst.clone()),
        room_id: Some(room.clone()),
        binding_id: None,
        account_ref: acct.clone(),
        scopes: scopes(&["portfolio.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: t_exp,
    })
    .expect("short grant");

    bus.register_pending_disclosure(PendingDisclosureSpec {
        disclosure_id: "dsc_short_001".to_string(),
        owner_principal_id: alice.clone(),
        requester_bot_id: analyst.clone(),
        destination_room_id: room.clone(),
        source_binding_id: None,
        account_ref: Some(acct.clone()),
        source_grant_id: Some("grt_short_001".to_string()),
        audience_scope: DisclosureAudienceScope::RoomMembers,
        content_sha256: sha256_hex('e'),
        policy_version: 1,
        created_at: t0,
        expires_at: ts(2026, 12, 26, 11, 0, 0),
    })
    .expect("disclosure");

    let desc = CacheAccessDescriptor::new(
        acct,
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice,
            acting_bot_id: Some(analyst),
            room_id: Some(room),
            binding_id: None,
            grant_id: Some("grt_short_001".to_string()),
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("ctx"),
        1,
        "portfolio:summary",
    )
    .expect("desc");

    // Store with 300s TTL (longer than the 10s grant).
    cache
        .put(
            &desc,
            "fresh-summary".to_string(),
            t0,
            Duration::from_secs(300),
        )
        .expect("put");
    assert_eq!(
        cache.get(&desc, t_before),
        CacheLookup::Hit("fresh-summary".to_string())
    );

    // At t_exp (even before calling sweep), the very next call is blocked immediately.
    assert!(matches!(
        cache.get(&desc, t_exp),
        CacheLookup::Revoked(RevocationReason::GrantExpired {
            ref grant_id, ..
        }) if grant_id == "grt_short_001"
    ));

    // Sweeping expired grants advances revocation epoch and invalidates dependent disclosures.
    let receipts = bus.sweep_expired_grants(t_exp).expect("sweep");
    assert_eq!(receipts.len(), 1);
    assert!(receipts[0].within_propagation_sla());
    assert_eq!(receipts[0].revocation_epoch, 2);
    assert_eq!(
        receipts[0].invalidated_disclosure_ids,
        vec!["dsc_short_001".to_string()]
    );
    assert!(matches!(
        bus.get_grant("grt_short_001").expect("grant").status,
        GrantStatus::Expired { epoch: 2 }
    ));
    assert!(matches!(
        bus.get_disclosure("dsc_short_001")
            .expect("disclosure")
            .status,
        DisclosureStatus::Invalidated { epoch: 2, .. }
    ));
}

#[test]
fn queued_and_inflight_work_reauthorize_at_pre_execution_pre_delivery_and_pre_persistence() {
    let bus = RevocationBus::new();
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), DEFAULT_MAX_CACHE_ENTRIES).expect("cache");

    let alice = principal_id("prn_owner_alice");
    let analyst = bot_id("bot_portfolio_analyst");
    let room = room_id("rm_alpha_desk");
    let acct = account_ref("synth-acct-core-01");
    let t1 = ts(2026, 12, 26, 10, 1, 0);
    let t2 = ts(2026, 12, 26, 10, 2, 0);

    bus.register_service_binding(ServiceBindingRegistration {
        binding_id: "bnd_queued_001".to_string(),
        owner_principal_id: alice.clone(),
        account_ref: acct.clone(),
        policy_version: 1,
    })
    .expect("binding 1");
    bus.register_service_binding(ServiceBindingRegistration {
        binding_id: "bnd_inflight_001".to_string(),
        owner_principal_id: alice.clone(),
        account_ref: acct.clone(),
        policy_version: 1,
    })
    .expect("binding 2");

    // 1. Queued work revoked before execution starts -> blocked at PreExecution.
    let queued_ticket = bus.enqueue_work(WorkAuthorization {
        operation_id: "op_queued_001".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(analyst.clone()),
        room_id: Some(room.clone()),
        binding_id: Some("bnd_queued_001".to_string()),
        account_ref: Some(acct.clone()),
        grant_id: None,
        required_scopes: scopes(&["portfolio.read"]),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 0,
    });
    bus.revoke_service_binding("bnd_queued_001", t1)
        .expect("revoke queued binding");
    let denied_exec = queued_ticket
        .begin_execution(&bus, t1)
        .expect_err("queued work must fail PreExecution after revocation");
    assert_eq!(denied_exec.stage, ReauthorizationStage::PreExecution);
    assert!(matches!(
        denied_exec.reason,
        RevocationReason::ServiceBindingRevoked { .. }
    ));

    // 2. In-flight work passes PreExecution, then is revoked mid-flight -> blocked at PreDelivery & PrePersistence.
    let inflight_ticket = bus.enqueue_work(WorkAuthorization {
        operation_id: "op_inflight_001".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(analyst.clone()),
        room_id: Some(room.clone()),
        binding_id: Some("bnd_inflight_001".to_string()),
        account_ref: Some(acct.clone()),
        grant_id: None,
        required_scopes: scopes(&["portfolio.read"]),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 0,
    });
    let (guard, pre_exec_proof) = inflight_ticket
        .begin_execution(&bus, t1)
        .expect("in-flight work should start while authorized");
    assert_eq!(pre_exec_proof.stage, ReauthorizationStage::PreExecution);

    let inflight_cache_desc = CacheAccessDescriptor::new(
        acct,
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice,
            acting_bot_id: Some(analyst),
            room_id: Some(room),
            binding_id: Some("bnd_inflight_001".to_string()),
            grant_id: None,
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("ctx"),
        1,
        "inflight:positions",
    )
    .expect("desc");
    let fetch_epoch = cache
        .authorize_fetch(&inflight_cache_desc, t1)
        .expect("fetch authorized before revocation");

    // Revoke binding while work is in flight.
    bus.revoke_service_binding("bnd_inflight_001", t2)
        .expect("revoke in-flight binding");

    let denied_delivery = guard
        .authorize_delivery(&bus, t2)
        .expect_err("in-flight result must not be delivered after revocation");
    assert_eq!(denied_delivery.stage, ReauthorizationStage::PreDelivery);
    assert!(matches!(
        denied_delivery.reason,
        RevocationReason::ServiceBindingRevoked { .. }
    ));

    let denied_persist = guard
        .authorize_persistence(&bus, t2)
        .expect_err("in-flight result must not be persisted after revocation");
    assert_eq!(denied_persist.stage, ReauthorizationStage::PrePersistence);
    assert!(matches!(
        denied_persist.reason,
        RevocationReason::ServiceBindingRevoked { .. }
    ));

    // In-flight cache write must also fail closed and never populate revoked entry.
    assert!(matches!(
        cache.put_from_fetch(
            &inflight_cache_desc,
            fetch_epoch,
            "revoked-inflight-result".to_string(),
            t2,
            Duration::from_secs(60),
        ),
        Err(CacheError::Revoked {
            reason: RevocationReason::ServiceBindingRevoked { .. }
        })
    ));
    assert!(cache.is_empty());
}

#[test]
fn bot_handoff_expired_authorization_blocks_only_dependent_operations() {
    let bus = RevocationBus::new();
    let alice = principal_id("prn_owner_alice");
    let bot_a = bot_id("bot_portfolio_analyst");
    let bot_b = bot_id("bot_report_writer");
    let room = room_id("rm_alpha_desk");
    let acct_portfolio = account_ref("synth-acct-core-01");
    let acct_watch = account_ref("synth-watch-01");
    let acct_mkt = account_ref("synth-mkt-feed-01");

    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t_start = ts(2026, 12, 26, 10, 0, 4);
    let t_exp_short = ts(2026, 12, 26, 10, 0, 5);
    let t_finish = ts(2026, 12, 26, 10, 0, 6);
    let t_long_exp = ts(2026, 12, 26, 11, 0, 0);

    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_expiring".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(bot_a.clone()),
        room_id: Some(room.clone()),
        binding_id: None,
        account_ref: acct_portfolio.clone(),
        scopes: scopes(&["portfolio.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: t_exp_short,
    })
    .expect("expiring grant");
    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_watch_long".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(bot_b.clone()),
        room_id: Some(room.clone()),
        binding_id: None,
        account_ref: acct_watch.clone(),
        scopes: scopes(&["watchlist.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: t_long_exp,
    })
    .expect("watch grant");
    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_market_long".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(bot_b.clone()),
        room_id: Some(room.clone()),
        binding_id: None,
        account_ref: acct_mkt.clone(),
        scopes: scopes(&["market_data.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: t_long_exp,
    })
    .expect("market grant");

    let epoch = bus.epoch();
    let steps = vec![
        // 1. Starts valid at t_start (10:00:04), expires at 10:00:05 before delivery at 10:00:06.
        BotHandoffStep {
            operation_id: "op_private_portfolio".to_string(),
            depends_on: vec![],
            authorization: WorkAuthorization {
                operation_id: "op_private_portfolio".to_string(),
                owner_principal_id: alice.clone(),
                acting_bot_id: Some(bot_a),
                room_id: Some(room.clone()),
                binding_id: None,
                account_ref: Some(acct_portfolio),
                grant_id: Some("grt_expiring".to_string()),
                required_scopes: scopes(&["portfolio.read"]),
                disclosure_id: None,
                expected_content_sha256: None,
                expected_audience_scope: None,
                policy_version: 1,
                enqueued_epoch: epoch,
            },
            payload: "fetch-private-portfolio",
        },
        // 2. Depends explicitly on op_private_portfolio -> blocked by dependency, never executed.
        BotHandoffStep {
            operation_id: "op_derived_allocation".to_string(),
            depends_on: vec!["op_private_portfolio".to_string()],
            authorization: WorkAuthorization {
                operation_id: "op_derived_allocation".to_string(),
                owner_principal_id: alice.clone(),
                acting_bot_id: Some(bot_b.clone()),
                room_id: Some(room.clone()),
                binding_id: None,
                account_ref: Some(acct_watch.clone()),
                grant_id: Some("grt_watch_long".to_string()),
                required_scopes: scopes(&["watchlist.read"]),
                disclosure_id: None,
                expected_content_sha256: None,
                expected_audience_scope: None,
                policy_version: 1,
                enqueued_epoch: epoch,
            },
            payload: "combine-portfolio-and-watchlist",
        },
        // 3. Unrelated permitted watchlist work -> must succeed completely!
        BotHandoffStep {
            operation_id: "op_unrelated_watchlist".to_string(),
            depends_on: vec![],
            authorization: WorkAuthorization {
                operation_id: "op_unrelated_watchlist".to_string(),
                owner_principal_id: alice.clone(),
                acting_bot_id: Some(bot_b.clone()),
                room_id: Some(room.clone()),
                binding_id: None,
                account_ref: Some(acct_watch),
                grant_id: Some("grt_watch_long".to_string()),
                required_scopes: scopes(&["watchlist.read"]),
                disclosure_id: None,
                expected_content_sha256: None,
                expected_audience_scope: None,
                policy_version: 1,
                enqueued_epoch: epoch,
            },
            payload: "fetch-watchlist",
        },
        // 4. Unrelated permitted market-data work -> must succeed completely!
        BotHandoffStep {
            operation_id: "op_unrelated_market".to_string(),
            depends_on: vec![],
            authorization: WorkAuthorization {
                operation_id: "op_unrelated_market".to_string(),
                owner_principal_id: alice,
                acting_bot_id: Some(bot_b),
                room_id: Some(room),
                binding_id: None,
                account_ref: Some(acct_mkt),
                grant_id: Some("grt_market_long".to_string()),
                required_scopes: scopes(&["market_data.read"]),
                disclosure_id: None,
                expected_content_sha256: None,
                expected_audience_scope: None,
                policy_version: 1,
                enqueued_epoch: epoch,
            },
            payload: "fetch-market-snapshot",
        },
    ];

    let mut executed = Vec::new();
    let report = execute_bot_handoff_with_clock(
        &bus,
        steps,
        |_| t_start,
        |step, _proof| {
            executed.push(step.operation_id.clone());
            (format!("done:{}", step.payload), t_finish, t_finish)
        },
    );

    assert_eq!(
        report.completed_ids(),
        vec!["op_unrelated_watchlist", "op_unrelated_market"]
    );
    assert_eq!(
        report.blocked_ids(),
        vec!["op_private_portfolio", "op_derived_allocation"]
    );
    // Dependent step never executed; unrelated steps executed and completed.
    assert!(!executed.contains(&"op_derived_allocation".to_string()));
    assert!(executed.contains(&"op_unrelated_watchlist".to_string()));
    assert!(executed.contains(&"op_unrelated_market".to_string()));

    assert!(matches!(
        &report.outcomes[0],
        BotHandoffOutcome::Blocked {
            operation_id,
            denial,
        } if operation_id == "op_private_portfolio"
            && denial.stage == ReauthorizationStage::PreDelivery
            && matches!(denial.reason, RevocationReason::GrantExpired { .. })
    ));
    assert!(matches!(
        &report.outcomes[1],
        BotHandoffOutcome::BlockedByDependency {
            operation_id,
            failed_dependency_id,
        } if operation_id == "op_derived_allocation"
            && failed_dependency_id == "op_private_portfolio"
    ));
    assert!(matches!(
        &report.outcomes[2],
        BotHandoffOutcome::Completed { output, .. } if output == "done:fetch-watchlist"
    ));
    assert!(matches!(
        &report.outcomes[3],
        BotHandoffOutcome::Completed { output, .. } if output == "done:fetch-market-snapshot"
    ));
}

#[test]
fn disclosure_requires_human_owner_approval_and_invalidates_on_content_or_audience_change() {
    let bus = RevocationBus::new();
    let alice = human_principal("prn_owner_alice", "Alice");
    let bob = human_principal("prn_member_bob", "Bob");
    let bot = bot_principal("prn_bot_analyst", "Analyst Bot");
    let bot_ident = bot_id("bot_portfolio_analyst");
    let room_a = room_id("rm_alpha_desk");
    let room_b = room_id("rm_beta_desk");
    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t1 = ts(2026, 12, 26, 10, 1, 0);
    let exp = ts(2026, 12, 26, 11, 0, 0);
    let digest_v1 = sha256_hex('1');
    let digest_v2 = sha256_hex('2');

    // Register disclosure 1: test bot self-approval & non-owner rejection, then content change invalidation.
    bus.register_pending_disclosure(PendingDisclosureSpec {
        disclosure_id: "dsc_content_check".to_string(),
        owner_principal_id: alice.id().clone(),
        requester_bot_id: bot_ident.clone(),
        destination_room_id: room_a.clone(),
        source_binding_id: None,
        account_ref: None,
        source_grant_id: None,
        audience_scope: DisclosureAudienceScope::RoomMembers,
        content_sha256: digest_v1.clone(),
        policy_version: 1,
        created_at: t0,
        expires_at: exp,
    })
    .expect("register disclosure 1");

    // Unapproved pending disclosure cannot be delivered.
    let delivery_req = WorkAuthorization {
        operation_id: "op_deliver_1".to_string(),
        owner_principal_id: alice.id().clone(),
        acting_bot_id: Some(bot_ident.clone()),
        room_id: Some(room_a.clone()),
        binding_id: None,
        account_ref: None,
        grant_id: None,
        required_scopes: BTreeSet::new(),
        disclosure_id: Some("dsc_content_check".to_string()),
        expected_content_sha256: Some(digest_v1.clone()),
        expected_audience_scope: Some(DisclosureAudienceScope::RoomMembers),
        policy_version: 1,
        enqueued_epoch: 1,
    };
    assert!(matches!(
        bus.reauthorize_pre_delivery(&delivery_req, t1),
        Err(ref d) if matches!(d.reason, RevocationReason::DisclosureNotApproved { .. })
    ));

    // Bot cannot approve; Bob cannot approve Alice's disclosure.
    assert_eq!(
        bus.approve_disclosure(
            "dsc_content_check",
            &bot,
            &digest_v1,
            DisclosureAudienceScope::RoomMembers,
            &room_a,
            t1,
        ),
        Err(RevocationError::BotSelfApprovalForbidden)
    );
    assert_eq!(
        bus.approve_disclosure(
            "dsc_content_check",
            &bob,
            &digest_v1,
            DisclosureAudienceScope::RoomMembers,
            &room_a,
            t1,
        ),
        Err(RevocationError::UnauthorizedApprover)
    );

    // Content mismatch immediately invalidates approval.
    assert!(matches!(
        bus.approve_disclosure(
            "dsc_content_check",
            &alice,
            &digest_v2,
            DisclosureAudienceScope::RoomMembers,
            &room_a,
            t1,
        ),
        Err(RevocationError::AlreadyRevoked(
            RevocationReason::DisclosureContentChanged { .. }
        ))
    ));
    assert!(matches!(
        bus.get_disclosure("dsc_content_check")
            .expect("disclosure")
            .status,
        DisclosureStatus::Invalidated { .. }
    ));

    // Register disclosure 2: valid owner approval, then audience change blocked & single-use enforced.
    bus.register_pending_disclosure(PendingDisclosureSpec {
        disclosure_id: "dsc_valid_once".to_string(),
        owner_principal_id: alice.id().clone(),
        requester_bot_id: bot_ident.clone(),
        destination_room_id: room_a.clone(),
        source_binding_id: None,
        account_ref: None,
        source_grant_id: None,
        audience_scope: DisclosureAudienceScope::RoomMembers,
        content_sha256: digest_v1.clone(),
        policy_version: 1,
        created_at: t0,
        expires_at: exp,
    })
    .expect("register disclosure 2");

    bus.approve_disclosure(
        "dsc_valid_once",
        &alice,
        &digest_v1,
        DisclosureAudienceScope::RoomMembers,
        &room_a,
        t1,
    )
    .expect("owner approves exact content and audience");

    // Trying to deliver to room_b (changed audience destination) fails closed.
    assert!(matches!(
        bus.consume_approved_disclosure(
            "dsc_valid_once",
            alice.id(),
            &digest_v1,
            DisclosureAudienceScope::RoomMembers,
            &room_b,
            t1,
        ),
        Err(ref d) if matches!(d.reason, RevocationReason::DisclosureAudienceChanged { .. })
    ));

    // Exact match succeeds once, then second replay is rejected (single-use).
    let consumed = bus
        .consume_approved_disclosure(
            "dsc_valid_once",
            alice.id(),
            &digest_v1,
            DisclosureAudienceScope::RoomMembers,
            &room_a,
            t1,
        )
        .expect("single-use delivery succeeds");
    assert!(matches!(consumed.status, DisclosureStatus::Consumed { .. }));
    assert!(matches!(
        bus.consume_approved_disclosure(
            "dsc_valid_once",
            alice.id(),
            &digest_v1,
            DisclosureAudienceScope::RoomMembers,
            &room_a,
            t1,
        ),
        Err(ref d) if matches!(d.reason, RevocationReason::DisclosureNotApproved { .. })
    ));
}

#[test]
fn auth_partitioned_cache_prevents_cross_principal_cross_scope_and_stale_epoch_hits() {
    let bus = RevocationBus::new();
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), DEFAULT_MAX_CACHE_ENTRIES).expect("cache");

    let alice = principal_id("prn_owner_alice");
    let bob = principal_id("prn_member_bob");
    let bot_a = bot_id("bot_portfolio_analyst");
    let bot_b = bot_id("bot_report_writer");
    let room_a = room_id("rm_alpha_desk");
    let room_b = room_id("rm_beta_desk");
    let acct_1 = account_ref("synth-acct-core-01");
    let acct_2 = account_ref("synth-acct-core-02");
    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t1 = ts(2026, 12, 26, 10, 1, 0);

    let base_desc = CacheAccessDescriptor::new(
        acct_1.clone(),
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice.clone(),
            acting_bot_id: Some(bot_a.clone()),
            room_id: Some(room_a.clone()),
            binding_id: Some("bnd_portfolio_001".to_string()),
            grant_id: None,
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("base ctx"),
        1,
        "portfolio:positions",
    )
    .expect("base desc");

    let stored_key = cache
        .put(
            &base_desc,
            "alice-secret-holdings".to_string(),
            t0,
            Duration::from_secs(300),
        )
        .expect("store base entry");

    // Verify key explicitly binds (account_ref, effective_auth_context_digest, policy_version).
    let (k_acct, k_digest, k_ver) = stored_key.auth_partition_tuple();
    assert_eq!(k_acct, &acct_1);
    assert_eq!(k_digest.as_str().len(), 64);
    assert_eq!(k_ver, 1);
    assert_eq!(
        cache.get(&base_desc, t0),
        CacheLookup::Hit("alice-secret-holdings".to_string())
    );

    // Every partition variation must produce a distinct key and CacheLookup::Miss.
    let variants = vec![
        // Cross-principal
        CacheAccessDescriptor::new(
            acct_1.clone(),
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: bob,
                acting_bot_id: Some(bot_a.clone()),
                room_id: Some(room_a.clone()),
                binding_id: Some("bnd_portfolio_001".to_string()),
                grant_id: None,
                effective_scopes: scopes(&["portfolio.read"]),
                audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
            })
            .expect("ctx"),
            1,
            "portfolio:positions",
        )
        .expect("cross-principal"),
        // Different account_ref
        CacheAccessDescriptor::new(
            acct_2,
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: alice.clone(),
                acting_bot_id: Some(bot_a.clone()),
                room_id: Some(room_a.clone()),
                binding_id: Some("bnd_portfolio_001".to_string()),
                grant_id: None,
                effective_scopes: scopes(&["portfolio.read"]),
                audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
            })
            .expect("ctx"),
            1,
            "portfolio:positions",
        )
        .expect("different account"),
        // Cross-scope (wider or different scope set)
        CacheAccessDescriptor::new(
            acct_1.clone(),
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: alice.clone(),
                acting_bot_id: Some(bot_a.clone()),
                room_id: Some(room_a.clone()),
                binding_id: Some("bnd_portfolio_001".to_string()),
                grant_id: None,
                effective_scopes: scopes(&["portfolio.read", "watchlist.read"]),
                audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
            })
            .expect("ctx"),
            1,
            "portfolio:positions",
        )
        .expect("cross-scope"),
        // Newer policy_version
        CacheAccessDescriptor::new(
            acct_1.clone(),
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: alice.clone(),
                acting_bot_id: Some(bot_a.clone()),
                room_id: Some(room_a.clone()),
                binding_id: Some("bnd_portfolio_001".to_string()),
                grant_id: None,
                effective_scopes: scopes(&["portfolio.read"]),
                audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
            })
            .expect("ctx"),
            2,
            "portfolio:positions",
        )
        .expect("different policy_version"),
        // Different acting bot
        CacheAccessDescriptor::new(
            acct_1.clone(),
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: alice.clone(),
                acting_bot_id: Some(bot_b),
                room_id: Some(room_a.clone()),
                binding_id: Some("bnd_portfolio_001".to_string()),
                grant_id: None,
                effective_scopes: scopes(&["portfolio.read"]),
                audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
            })
            .expect("ctx"),
            1,
            "portfolio:positions",
        )
        .expect("different bot"),
        // Different room
        CacheAccessDescriptor::new(
            acct_1.clone(),
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: alice.clone(),
                acting_bot_id: Some(bot_a.clone()),
                room_id: Some(room_b),
                binding_id: Some("bnd_portfolio_001".to_string()),
                grant_id: None,
                effective_scopes: scopes(&["portfolio.read"]),
                audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
            })
            .expect("ctx"),
            1,
            "portfolio:positions",
        )
        .expect("different room"),
        // Different binding
        CacheAccessDescriptor::new(
            acct_1.clone(),
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: alice.clone(),
                acting_bot_id: Some(bot_a.clone()),
                room_id: Some(room_a.clone()),
                binding_id: Some("bnd_portfolio_002".to_string()),
                grant_id: None,
                effective_scopes: scopes(&["portfolio.read"]),
                audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
            })
            .expect("ctx"),
            1,
            "portfolio:positions",
        )
        .expect("different binding"),
        // Different audience scope
        CacheAccessDescriptor::new(
            acct_1.clone(),
            EffectiveAuthContext::new(EffectiveAuthContextSpec {
                principal_id: alice.clone(),
                acting_bot_id: Some(bot_a.clone()),
                room_id: Some(room_a.clone()),
                binding_id: Some("bnd_portfolio_001".to_string()),
                grant_id: None,
                effective_scopes: scopes(&["portfolio.read"]),
                audience_scope: Some(DisclosureAudienceScope::RoomMembers),
            })
            .expect("ctx"),
            1,
            "portfolio:positions",
        )
        .expect("different audience"),
    ];

    for variant in &variants {
        assert_ne!(variant.key(), &stored_key);
        assert_eq!(cache.get(variant, t0), CacheLookup::Miss);
    }

    // Advancing Alice's policy_version synchronously purges stale v1 entries and blocks v1 reuse.
    let receipt = bus
        .advance_policy_version(&alice, 2, t1)
        .expect("advance policy version");
    assert!(receipt.within_propagation_sla());
    assert_eq!(receipt.invalidated_cache_entries, 1);
    assert!(cache.is_empty());

    assert!(matches!(
        cache.get(&base_desc, t1),
        CacheLookup::Revoked(RevocationReason::PolicyVersionSuperseded {
            policy_version: 1,
            min_active_policy_version: 2,
            ..
        })
    ));
    assert!(matches!(
        cache.put(
            &base_desc,
            "stale-v1".to_string(),
            t1,
            Duration::from_secs(60)
        ),
        Err(CacheError::Revoked {
            reason: RevocationReason::PolicyVersionSuperseded { .. }
        })
    ));

    // Policy version regression is rejected without advancing epoch.
    let epoch_before = bus.epoch();
    assert_eq!(
        bus.advance_policy_version(&alice, 1, t1),
        Err(RevocationError::PolicyVersionRegression {
            current: 2,
            requested: 1,
        })
    );
    assert_eq!(bus.epoch(), epoch_before);

    // Current policy_version=2 descriptor stores and retrieves cleanly.
    let v2_desc = CacheAccessDescriptor::new(
        acct_1,
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice,
            acting_bot_id: Some(bot_a),
            room_id: Some(room_a),
            binding_id: Some("bnd_portfolio_001".to_string()),
            grant_id: None,
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: Some(DisclosureAudienceScope::OwnerOnly),
        })
        .expect("v2 ctx"),
        2,
        "portfolio:positions",
    )
    .expect("v2 desc");
    cache
        .put(
            &v2_desc,
            "fresh-v2".to_string(),
            t1,
            Duration::from_secs(60),
        )
        .expect("v2 put");
    assert_eq!(
        cache.get(&v2_desc, t1),
        CacheLookup::Hit("fresh-v2".to_string())
    );
}

#[test]
fn cache_validation_ttl_lru_eviction_and_grant_narrowing_fail_closed() {
    let bus = RevocationBus::new();

    // Invalid capacity and key/scope validation fail closed.
    assert_eq!(
        AuthPartitionedCache::<String>::new(Arc::clone(&bus), 0).unwrap_err(),
        CacheError::InvalidCapacity
    );
    assert!(AccountRef::parse("sk-live-secret123456").is_err());
    assert!(AccountRef::parse("acct_token_1").is_err());
    assert!(AccountRef::parse("../escape").is_err());

    let alice = principal_id("prn_owner_alice");
    let bot_x = bot_id("bot_uninvited");
    let acct = account_ref("synth-acct-core-01");
    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t1 = ts(2026, 12, 26, 10, 0, 30);
    let t2 = ts(2026, 12, 26, 10, 1, 0);

    // Forbidden write scope and empty scopes rejected on EffectiveAuthContext.
    assert!(
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice.clone(),
            acting_bot_id: None,
            room_id: None,
            binding_id: None,
            grant_id: None,
            effective_scopes: scopes(&["trade.execute"]),
            audience_scope: None,
        })
        .is_err()
    );
    assert!(
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice.clone(),
            acting_bot_id: None,
            room_id: None,
            binding_id: None,
            grant_id: None,
            effective_scopes: BTreeSet::new(),
            audience_scope: None,
        })
        .is_err()
    );

    let valid_ctx = EffectiveAuthContext::new(EffectiveAuthContextSpec {
        principal_id: alice.clone(),
        acting_bot_id: None,
        room_id: None,
        binding_id: None,
        grant_id: None,
        effective_scopes: scopes(&["portfolio.read"]),
        audience_scope: None,
    })
    .expect("valid ctx");

    // policy_version == 0 and secret-shaped resource_key fail closed.
    assert!(CacheAccessDescriptor::new(acct.clone(), valid_ctx.clone(), 0, "positions").is_err());
    assert!(
        CacheAccessDescriptor::new(acct.clone(), valid_ctx.clone(), 1, "bearer=secret12345")
            .is_err()
    );

    // Bounded LRU eviction + TTL expiration.
    let cache: AuthPartitionedCache<String> =
        AuthPartitionedCache::new(Arc::clone(&bus), 2).expect("bounded cache");
    let d1 = CacheAccessDescriptor::new(acct.clone(), valid_ctx.clone(), 1, "q1").expect("d1");
    let d2 = CacheAccessDescriptor::new(acct.clone(), valid_ctx.clone(), 1, "q2").expect("d2");
    let d3 = CacheAccessDescriptor::new(acct.clone(), valid_ctx, 1, "q3").expect("d3");

    assert_eq!(
        cache.put(&d1, "v1".to_string(), t0, Duration::ZERO),
        Err(CacheError::InvalidTtl)
    );
    cache
        .put(&d1, "v1".to_string(), t0, Duration::from_secs(60))
        .expect("put d1");
    cache
        .put(&d2, "v2".to_string(), t0, Duration::from_secs(60))
        .expect("put d2");
    // Touch d1 so d2 becomes least-recently-used.
    assert_eq!(cache.get(&d1, t1), CacheLookup::Hit("v1".to_string()));
    cache
        .put(&d3, "v3".to_string(), t1, Duration::from_secs(60))
        .expect("put d3 evicts d2");
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.get(&d2, t1), CacheLookup::Miss);
    assert_eq!(cache.get(&d1, t1), CacheLookup::Hit("v1".to_string()));
    assert_eq!(cache.get(&d3, t1), CacheLookup::Hit("v3".to_string()));
    // At t2 = t0 + 60s, d1 has expired.
    assert_eq!(cache.get(&d1, t2), CacheLookup::Miss);

    // Human-only grant cannot be hijacked by a bot, and empty required_scopes fails closed.
    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_human_only".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: None,
        room_id: None,
        binding_id: None,
        account_ref: acct.clone(),
        scopes: scopes(&["portfolio.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: ts(2026, 12, 26, 11, 0, 0),
    })
    .expect("human grant");

    let bot_hijack = WorkAuthorization {
        operation_id: "op_bot_hijack".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: Some(bot_x),
        room_id: None,
        binding_id: None,
        account_ref: Some(acct.clone()),
        grant_id: Some("grt_human_only".to_string()),
        required_scopes: scopes(&["portfolio.read"]),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 1,
    };
    assert!(matches!(
        bus.reauthorize_pre_execution(&bot_hijack, t1),
        Err(ref d) if matches!(
            &d.reason,
            RevocationReason::GrantContextMismatch { field, .. } if field == "acting_bot_id"
        )
    ));

    let empty_scope_bypass = WorkAuthorization {
        operation_id: "op_empty_scope".to_string(),
        owner_principal_id: alice.clone(),
        acting_bot_id: None,
        room_id: None,
        binding_id: None,
        account_ref: Some(acct.clone()),
        grant_id: Some("grt_human_only".to_string()),
        required_scopes: BTreeSet::new(),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 1,
    };
    assert!(matches!(
        bus.reauthorize_pre_execution(&empty_scope_bypass, t1),
        Err(ref d) if matches!(d.reason, RevocationReason::ScopeNotGranted { .. })
    ));

    // Cross-principal binding spoofing is rejected on both cache and reauthorization gates.
    bus.register_service_binding(ServiceBindingRegistration {
        binding_id: "bnd_alice_only".to_string(),
        owner_principal_id: alice,
        account_ref: acct.clone(),
        policy_version: 1,
    })
    .expect("register alice binding");
    let bob = principal_id("prn_member_bob");
    let bob_spoof_desc = CacheAccessDescriptor::new(
        acct.clone(),
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: bob.clone(),
            acting_bot_id: None,
            room_id: None,
            binding_id: Some("bnd_alice_only".to_string()),
            grant_id: None,
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: None,
        })
        .expect("bob ctx"),
        1,
        "spoof:positions",
    )
    .expect("bob desc");
    assert!(matches!(
        cache.put(&bob_spoof_desc, "spoofed".to_string(), t1, Duration::from_secs(60)),
        Err(CacheError::Revoked {
            reason: RevocationReason::GrantContextMismatch { ref field, .. }
        }) if field == "owner_principal_id"
    ));
    let bob_spoof_work = WorkAuthorization {
        operation_id: "op_bob_spoof".to_string(),
        owner_principal_id: bob,
        acting_bot_id: None,
        room_id: None,
        binding_id: Some("bnd_alice_only".to_string()),
        account_ref: Some(acct),
        grant_id: None,
        required_scopes: scopes(&["portfolio.read"]),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 1,
    };
    assert!(matches!(
        bus.reauthorize_pre_execution(&bob_spoof_work, t1),
        Err(ref d) if matches!(
            &d.reason,
            RevocationReason::GrantContextMismatch { field, .. } if field == "owner_principal_id"
        )
    ));
}

#[tokio::test]
async fn concurrent_revocation_and_cache_access_is_race_free_and_within_1s() {
    let bus = RevocationBus::new();
    let cache: AuthPartitionedCache<u64> =
        AuthPartitionedCache::new(Arc::clone(&bus), DEFAULT_MAX_CACHE_ENTRIES).expect("cache");

    let alice = principal_id("prn_owner_alice");
    let acct = account_ref("synth-acct-core-01");
    let t0 = ts(2026, 12, 26, 10, 0, 0);

    let desc = CacheAccessDescriptor::new(
        acct,
        EffectiveAuthContext::new(EffectiveAuthContextSpec {
            principal_id: alice,
            acting_bot_id: None,
            room_id: None,
            binding_id: Some("bnd_concurrent_001".to_string()),
            grant_id: None,
            effective_scopes: scopes(&["portfolio.read"]),
            audience_scope: None,
        })
        .expect("ctx"),
        1,
        "concurrent:positions",
    )
    .expect("desc");

    let mut handles = Vec::new();
    for worker in 0..4u64 {
        let cache_clone = cache.clone();
        let desc_clone = desc.clone();
        handles.push(tokio::spawn(async move {
            for i in 0..200u64 {
                let _ =
                    cache_clone.put(&desc_clone, worker * 1000 + i, t0, Duration::from_secs(300));
                let _ = cache_clone.get(&desc_clone, t0);
            }
        }));
    }

    let start = Instant::now();
    let receipt = bus
        .revoke_service_binding("bnd_concurrent_001", t0)
        .expect("revoke concurrently");
    assert!(start.elapsed() <= MAX_REVOCATION_PROPAGATION_WINDOW);
    assert!(receipt.within_propagation_sla());

    for handle in handles {
        handle.await.expect("worker task finished without panic");
    }

    // After revocation and all concurrent writers finish, zero revoked entries may remain.
    assert!(!cache.contains_key(desc.key()));
    assert!(matches!(
        cache.get(&desc, t0),
        CacheLookup::Revoked(RevocationReason::ServiceBindingRevoked { .. })
    ));
}

#[tokio::test]
async fn regression_r1_untrimmed_ids_disclosure_room_terminal_grants_ordering_and_serde() {
    let bus = RevocationBus::new();
    let alice = human_principal("prn_owner_alice", "Alice");
    let bob = principal_id("prn_member_bob");
    let analyst = bot_id("bot_portfolio_analyst");
    let room_a = room_id("rm_alpha_desk");
    let acct = account_ref("synth-acct-core-01");
    let t0 = ts(2026, 12, 26, 10, 0, 0);
    let t1 = ts(2026, 12, 26, 10, 1, 0);
    let exp = ts(2026, 12, 26, 11, 0, 0);
    let digest = sha256_hex('f');

    // F01: Untrimmed revoked or cross-principal binding_id and malformed IDs fail closed.
    bus.register_service_binding(ServiceBindingRegistration {
        binding_id: "bnd_revoked_trim".to_string(),
        owner_principal_id: alice.id().clone(),
        account_ref: acct.clone(),
        policy_version: 1,
    })
    .expect("register binding 1");
    bus.register_service_binding(ServiceBindingRegistration {
        binding_id: "bnd_alice_trim".to_string(),
        owner_principal_id: alice.id().clone(),
        account_ref: acct.clone(),
        policy_version: 1,
    })
    .expect("register binding 2");
    bus.revoke_service_binding("bnd_revoked_trim", t1)
        .expect("revoke binding 1");

    let padded_revoked_work = WorkAuthorization {
        operation_id: "op_padded_revoked".to_string(),
        owner_principal_id: alice.id().clone(),
        acting_bot_id: None,
        room_id: None,
        binding_id: Some("  bnd_revoked_trim  ".to_string()),
        account_ref: Some(acct.clone()),
        grant_id: None,
        required_scopes: scopes(&["portfolio.read"]),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 1,
    };
    assert!(matches!(
        bus.reauthorize_pre_execution(&padded_revoked_work, t1),
        Err(ref d) if matches!(
            &d.reason,
            RevocationReason::ServiceBindingRevoked { binding_id, .. } if binding_id == "bnd_revoked_trim"
        )
    ));

    let padded_cross_owner = WorkAuthorization {
        operation_id: "op_padded_cross".to_string(),
        owner_principal_id: bob,
        acting_bot_id: None,
        room_id: None,
        binding_id: Some(" bnd_alice_trim ".to_string()),
        account_ref: Some(acct.clone()),
        grant_id: None,
        required_scopes: scopes(&["portfolio.read"]),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 1,
    };
    assert!(matches!(
        bus.reauthorize_pre_delivery(&padded_cross_owner, t1),
        Err(ref d) if matches!(
            &d.reason,
            RevocationReason::GrantContextMismatch { field, .. } if field == "owner_principal_id"
        )
    ));

    let malformed_binding = WorkAuthorization {
        operation_id: "op_bad_binding".to_string(),
        owner_principal_id: alice.id().clone(),
        acting_bot_id: None,
        room_id: None,
        binding_id: Some("../bad_binding".to_string()),
        account_ref: None,
        grant_id: None,
        required_scopes: scopes(&["portfolio.read"]),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: 1,
        enqueued_epoch: 1,
    };
    assert!(matches!(
        bus.reauthorize_pre_persistence(&malformed_binding, t1),
        Err(ref d) if matches!(
            &d.reason,
            RevocationReason::InvalidIdentifier { field } if field == "binding_id"
        )
    ));

    // F02: Disclosure PreDelivery and PrePersistence must require room_id.
    bus.register_pending_disclosure(PendingDisclosureSpec {
        disclosure_id: "dsc_room_required".to_string(),
        owner_principal_id: alice.id().clone(),
        requester_bot_id: analyst.clone(),
        destination_room_id: room_a.clone(),
        source_binding_id: None,
        account_ref: None,
        source_grant_id: None,
        audience_scope: DisclosureAudienceScope::RoomMembers,
        content_sha256: digest.clone(),
        policy_version: 1,
        created_at: t0,
        expires_at: exp,
    })
    .expect("register disclosure");
    bus.approve_disclosure(
        "dsc_room_required",
        &alice,
        &digest,
        DisclosureAudienceScope::RoomMembers,
        &room_a,
        t1,
    )
    .expect("approve disclosure");

    let missing_room_disclosure = WorkAuthorization {
        operation_id: "op_missing_room".to_string(),
        owner_principal_id: alice.id().clone(),
        acting_bot_id: Some(analyst),
        room_id: None,
        binding_id: None,
        account_ref: None,
        grant_id: None,
        required_scopes: BTreeSet::new(),
        disclosure_id: Some("dsc_room_required".to_string()),
        expected_content_sha256: Some(digest.clone()),
        expected_audience_scope: Some(DisclosureAudienceScope::RoomMembers),
        policy_version: 1,
        enqueued_epoch: 1,
    };
    assert!(matches!(
        bus.reauthorize_pre_delivery(&missing_room_disclosure, t1),
        Err(ref d) if matches!(d.reason, RevocationReason::DisclosureAudienceChanged { .. })
    ));
    assert!(matches!(
        bus.reauthorize_pre_persistence(&missing_room_disclosure, t1),
        Err(ref d) if matches!(d.reason, RevocationReason::DisclosureAudienceChanged { .. })
    ));

    // F03: Terminal grant states cannot be overwritten and never advance epoch twice.
    bus.register_grant(AuthorizationGrantSpec {
        grant_id: "grt_terminal_001".to_string(),
        owner_principal_id: alice.id().clone(),
        acting_bot_id: None,
        room_id: None,
        binding_id: None,
        account_ref: acct.clone(),
        scopes: scopes(&["portfolio.read"]),
        policy_version: 1,
        issued_at: t0,
        expires_at: t1,
    })
    .expect("register terminal grant");
    bus.revoke_grant("grt_terminal_001", t0)
        .expect("revoke grant");
    let epoch_after_revoke = bus.epoch();
    assert!(matches!(
        bus.expire_grant("grt_terminal_001", t1),
        Err(RevocationError::AlreadyRevoked(
            RevocationReason::GrantRevoked { .. }
        ))
    ));
    assert_eq!(bus.epoch(), epoch_after_revoke);
    assert!(matches!(
        bus.get_grant("grt_terminal_001").expect("grant").status,
        GrantStatus::Revoked { .. }
    ));
    let sweep = bus.sweep_expired_grants(t1).expect("sweep skips revoked");
    assert!(sweep.is_empty());
    assert_eq!(bus.epoch(), epoch_after_revoke);

    // F12: Equal policy_version is rejected as non-advancing without advancing epoch.
    assert_eq!(
        bus.advance_policy_version(alice.id(), 1, t1),
        Err(RevocationError::PolicyVersionRegression {
            current: 1,
            requested: 1,
        })
    );
    assert_eq!(bus.epoch(), epoch_after_revoke);

    // F04: Concurrent revocations deliver broadcast events in strict monotonic epoch order.
    let order_bus = RevocationBus::new();
    let mut rx = order_bus.subscribe();
    let mut handles = Vec::new();
    for idx in 0..16u32 {
        let bus_clone = Arc::clone(&order_bus);
        handles.push(tokio::spawn(async move {
            let bid = format!("bnd_order_{idx:02}");
            bus_clone
                .revoke_service_binding(&bid, t1)
                .expect("concurrent revoke")
        }));
    }
    for handle in handles {
        handle.await.expect("join revoke task");
    }
    let mut prev_epoch = 1u64;
    for _ in 0..16 {
        let ev = rx.try_recv().expect("event received");
        assert_eq!(
            ev.epoch(),
            prev_epoch + 1,
            "broadcast events must arrive in strict monotonic epoch order"
        );
        prev_epoch = ev.epoch();
    }

    // F11: Deserializing EffectiveAuthContextDigest and AuthCacheKey enforces invariants.
    assert!(serde_json::from_str::<EffectiveAuthContextDigest>("\"not-a-sha256\"").is_err());
    assert!(
        serde_json::from_str::<EffectiveAuthContextDigest>(&format!("\"{}\"", "A".repeat(64)))
            .is_err()
    );
    let valid_key_json = format!(
        r#"{{"account_ref":"synth-acct-core-01","effective_auth_context_digest":"{digest}","policy_version":1,"resource_key":"positions"}}"#
    );
    let parsed_key: AuthCacheKey =
        serde_json::from_str(&valid_key_json).expect("valid AuthCacheKey JSON");
    assert_eq!(parsed_key.policy_version(), 1);
    assert_eq!(parsed_key.resource_key(), "positions");
    let zero_ver_json = format!(
        r#"{{"account_ref":"synth-acct-core-01","effective_auth_context_digest":"{digest}","policy_version":0,"resource_key":"positions"}}"#
    );
    assert!(serde_json::from_str::<AuthCacheKey>(&zero_ver_json).is_err());
    let secret_key_json = format!(
        r#"{{"account_ref":"synth-acct-core-01","effective_auth_context_digest":"{digest}","policy_version":1,"resource_key":"bearer=secret12345"}}"#
    );
    assert!(serde_json::from_str::<AuthCacheKey>(&secret_key_json).is_err());
    let unknown_field_json = format!(
        r#"{{"account_ref":"synth-acct-core-01","effective_auth_context_digest":"{digest}","policy_version":1,"resource_key":"positions","extra":true}}"#
    );
    assert!(serde_json::from_str::<AuthCacheKey>(&unknown_field_json).is_err());
}
