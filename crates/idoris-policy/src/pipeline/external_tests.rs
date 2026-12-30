//! `PolicyCtx::external`：需要外部模型时，只留允许的目的地，并且外部候选优先。
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use super::*;
use crate::budget::{BudgetSnapshot, BudgetView};
use crate::card::test_support::sample_card;
use crate::privacy::{SUBSCRIPTION_PROVIDER_ID, is_local_capable};
use idoris_contracts::TaskProfile;
use idoris_contracts::common::{FallbackPolicy, Tier};
use idoris_contracts::component_card::{Egress, Form};
use idoris_contracts::tenant::BudgetScope;

struct FixedBudget(BudgetSnapshot);

impl BudgetView for FixedBudget {
    fn snapshot(&self, _tenant_id: &str) -> Option<BudgetSnapshot> {
        Some(self.0)
    }
}

fn any_request(allow_fallback: bool) -> RequestProfile {
    RequestProfile {
        task: TaskProfile {
            privacy: Some(PrivacyClass::Any),
            fallback: if allow_fallback {
                Some(FallbackPolicy::NextInChain)
            } else {
                None
            },
            ..Default::default()
        },
        role: None,
        tenant_id: Some("tenant-1".to_string()),
        content_tightening: None,
    }
}

fn external_card(id: &str, locality: Locality, egress: Egress, cost_minor: i64) -> Card {
    let mut card = sample_card(id, &[]);
    card.component.provider.locality = locality;
    card.component.provider.tier = Tier::Remote;
    card.component.privacy_class = PrivacyClass::Any;
    card.component.allowed_egress = vec![egress];
    card.estimated_cost_minor = Some(cost_minor);
    card
}

fn allow(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_string()).collect()
}

fn ctx_allowing(allowed: &BTreeSet<String>) -> PolicyCtx<'_> {
    PolicyCtx {
        external: Some(ExternalRoute {
            allowed_destinations: allowed,
        }),
        ..Default::default()
    }
}

#[test]
fn none_keeps_the_free_local_and_some_prefers_an_allowed_external() {
    let local = sample_card("local-free", &[]);
    let remote = external_card("remote-paid", Locality::Remote, Egress::Internet, 9);
    let lan = external_card("lan-paid", Locality::Lan, Egress::Lan, 9);
    let req = any_request(false);
    for external in [remote, lan] {
        assert!(!is_local_capable(&external));
        let cards = [local.clone(), external.clone()];
        assert_eq!(
            decide(&req, &cards, &PolicyCtx::default())
                .unwrap()
                .chosen_id,
            "local-free"
        );
        let allowed = allow(&[external.id()]);
        assert_eq!(
            decide(&req, &cards, &ctx_allowing(&allowed))
                .unwrap()
                .chosen_id,
            external.id()
        );
    }
}

#[test]
fn an_external_absent_from_the_allow_list_is_never_chosen() {
    let local = sample_card("local-free", &[]);
    let cheap = external_card("cheap-remote", Locality::Remote, Egress::Internet, 1);
    let pricey = external_card("pricey-remote", Locality::Remote, Egress::Internet, 50);
    let allowed = allow(&["pricey-remote"]);
    let decision = decide(
        &any_request(false),
        &[local, cheap, pricey],
        &ctx_allowing(&allowed),
    )
    .unwrap();
    assert_eq!(decision.chosen_id, "pricey-remote");
}

#[test]
fn an_empty_allow_list_leaves_only_local_candidates() {
    let local = sample_card("z-local", &[]);
    // 免费且 id 更小：若没被剔除，现有排序会选它，而不是本机。
    let remote = external_card("a-remote", Locality::Remote, Egress::Internet, 0);
    let allowed = BTreeSet::new();
    let req = any_request(false);
    assert_eq!(
        decide(
            &req,
            &[local.clone(), remote.clone()],
            &ctx_allowing(&allowed)
        )
        .unwrap()
        .chosen_id,
        "z-local"
    );
    assert_eq!(
        decide(&req, &[remote], &ctx_allowing(&allowed)),
        Err(Rejection::NoEligibleCandidate {
            stage: Stage::RoleCapability
        })
    );
}

#[test]
fn local_only_ignores_external_even_when_destinations_are_allowed() {
    let local = sample_card("z-local", &[]);
    let remote = external_card("a-remote", Locality::Remote, Egress::Internet, 0);
    let mut subscription = sample_card(SUBSCRIPTION_PROVIDER_ID, &[]);
    subscription.estimated_cost_minor = Some(0);
    let allowed = allow(&["a-remote", SUBSCRIPTION_PROVIDER_ID]);
    let mut req = any_request(false);
    req.task.privacy = Some(PrivacyClass::LocalOnly);
    let cards = [local, remote.clone(), subscription];
    assert_eq!(
        decide(&req, &cards, &ctx_allowing(&allowed)),
        decide(&req, &cards, &PolicyCtx::default())
    );
    assert_eq!(
        decide(&req, &[remote], &ctx_allowing(&allowed)),
        Err(Rejection::LocalOnlyUnavailable)
    );
}

#[test]
fn content_tightening_to_local_only_ignores_external() {
    let local = sample_card("z-local", &[]);
    let remote = external_card("a-remote", Locality::Remote, Egress::Internet, 0);
    let allowed = allow(&["a-remote"]);
    let mut req = any_request(false);
    req.content_tightening = Some(PrivacyClass::LocalOnly);
    let cards = [local, remote];
    assert_eq!(
        decide(&req, &cards, &ctx_allowing(&allowed)),
        decide(&req, &cards, &PolicyCtx::default())
    );
}

#[test]
fn a_blocked_external_falls_through_to_the_local_candidate() {
    let local = sample_card("local-free", &[]);
    let mut remote = external_card("remote-paid", Locality::Remote, Egress::Internet, 1);
    remote.admission_status = AdmissionStatus::Blocked;
    let allowed = allow(&["remote-paid"]);
    let decision = decide(
        &any_request(false),
        &[local, remote],
        &ctx_allowing(&allowed),
    )
    .unwrap();
    assert_eq!(decision.chosen_id, "local-free");
    assert!(decision.degradations.is_empty());
}

#[test]
fn an_over_budget_external_is_402_unless_fallback_was_declared() {
    let local = sample_card("local-free", &[]);
    let remote = external_card("remote-paid", Locality::Remote, Egress::Internet, 500);
    let allowed = allow(&["remote-paid"]);
    let budget = FixedBudget(BudgetSnapshot {
        limit_minor: 100,
        spent_minor: 100,
        scope: BudgetScope::PaidOnly,
    });
    let ctx = PolicyCtx {
        budget: Some(&budget),
        external: Some(ExternalRoute {
            allowed_destinations: &allowed,
        }),
        ..Default::default()
    };
    let cards = [local, remote];
    let denied = decide(&any_request(false), &cards, &ctx).unwrap_err();
    assert_eq!(denied.http_status(), 402);
    assert!(matches!(
        denied,
        Rejection::BudgetExceeded {
            estimated_cost_minor: 500,
            ..
        }
    ));

    let decision = decide(&any_request(true), &cards, &ctx).unwrap();
    assert_eq!(decision.chosen_id, "local-free");
    assert_eq!(
        decision.degradations,
        vec![Degradation::BudgetFallback {
            estimated_cost_minor: 500
        }]
    );
}

#[test]
fn multiple_externals_still_order_by_admission_then_cost_then_id() {
    let local = sample_card("local-free", &[]);
    let expensive = external_card("a-expensive", Locality::Remote, Egress::Internet, 20);
    let cheap_b = external_card("b-cheap", Locality::Remote, Egress::Internet, 5);
    let cheap_a = external_card("a-cheap", Locality::Remote, Egress::Internet, 5);
    let mut cheap_evict = external_card("a-evict", Locality::Remote, Egress::Internet, 1);
    cheap_evict.admission_status = AdmissionStatus::RequiresEviction;
    let ready_pricey = external_card("z-ready", Locality::Remote, Egress::Internet, 50);
    let allowed = allow(&["a-expensive", "b-cheap", "a-cheap", "a-evict", "z-ready"]);
    let req = any_request(false);
    let ctx = ctx_allowing(&allowed);
    assert_eq!(
        decide(
            &req,
            &[local.clone(), expensive.clone(), cheap_b.clone()],
            &ctx
        )
        .unwrap()
        .chosen_id,
        "b-cheap"
    );
    assert_eq!(
        decide(&req, &[local, expensive, cheap_b, cheap_a], &ctx)
            .unwrap()
            .chosen_id,
        "a-cheap"
    );
    assert_eq!(
        decide(&req, &[cheap_evict, ready_pricey], &ctx)
            .unwrap()
            .chosen_id,
        "z-ready"
    );
}

#[test]
fn subscription_and_spawn_cli_stay_external_when_they_claim_loopback() {
    let local = sample_card("z-local", &[]);
    let mut subscription = sample_card(SUBSCRIPTION_PROVIDER_ID, &[]);
    subscription.estimated_cost_minor = Some(4);
    let mut spawn = sample_card("spawn-cli", &[]);
    spawn.component.form = Form::SpawnCli;
    spawn.estimated_cost_minor = Some(4);
    assert!(!is_local_capable(&subscription));
    assert!(!is_local_capable(&spawn));

    let allowed = allow(&[SUBSCRIPTION_PROVIDER_ID, "spawn-cli"]);
    let req = any_request(false);
    assert_eq!(
        decide(
            &req,
            &[local.clone(), subscription.clone()],
            &ctx_allowing(&allowed)
        )
        .unwrap()
        .chosen_id,
        SUBSCRIPTION_PROVIDER_ID
    );
    assert_eq!(
        decide(
            &req,
            &[local.clone(), spawn.clone()],
            &ctx_allowing(&allowed)
        )
        .unwrap()
        .chosen_id,
        "spawn-cli"
    );
    assert_eq!(
        decide(
            &req,
            &[local.clone(), subscription.clone()],
            &PolicyCtx::default()
        )
        .unwrap()
        .chosen_id,
        "z-local"
    );
    assert_eq!(
        decide(&req, &[local.clone(), spawn.clone()], &PolicyCtx::default())
            .unwrap()
            .chosen_id,
        "z-local"
    );

    // 成本同为 0 且 id 更小：只有被当成外部并剔除时，才会落到本机。
    subscription.estimated_cost_minor = Some(0);
    spawn.estimated_cost_minor = Some(0);
    let mut early_spawn = spawn.clone();
    early_spawn.component.provider.id = "a-spawn".to_string();
    let empty = BTreeSet::new();
    assert_eq!(
        decide(
            &req,
            &[local.clone(), subscription.clone()],
            &ctx_allowing(&empty)
        )
        .unwrap()
        .chosen_id,
        "z-local"
    );
    assert_eq!(
        decide(&req, &[local, early_spawn], &ctx_allowing(&empty))
            .unwrap()
            .chosen_id,
        "z-local"
    );
}
