//! Parity test: the Rust contracts crate must reach the same
//! valid/invalid verdict as the TS side for the same sample JSON.
//!
//! The corpus below is ported from
//! `packages/contracts/tests/contract/parity.test.ts`, which itself compares
//! the generated zod schemas against Ajv validating the same JSON Schema
//! files directly. Here we run the *same idea* one level down: for each
//! sample, validate it against the live `.schema.json` with the `jsonschema`
//! crate, and separately parse it with this crate's [`idoris_contracts::parse`]
//! — the two must agree on accept/reject.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use idoris_contracts::Contract;
use idoris_contracts::adapter_manifest::AdapterManifest;
use idoris_contracts::admin_v0::AdminBackendsResponse;
use idoris_contracts::admin_v0::{
    AdminAdmissionStatus, AdminCapacityEntry, AdminCapacitySnapshot, AdminCapacityState,
    AdminModelsResponse, AdminRolesResponse, AdminRuntimesResponse, AdminStatusResponse,
    AdminUpstream, AdminUpstreamsResponse,
};
use idoris_contracts::component_card::ComponentCard;
use idoris_contracts::inspect::{InspectRequest, InspectResponse};
use idoris_contracts::load_policy::LoadPolicy;
use idoris_contracts::provider::ProviderDescriptor;
use idoris_contracts::routing_policy::RoutingPolicy;
use idoris_contracts::task_profile::TaskProfile;
use idoris_contracts::tenant::TenantContext;
use idoris_contracts::training_sample::TrainingSample;
use serde_json::{Value, json};

fn schema_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/contracts/schema")
}

fn load_raw_schema(file: &str) -> Value {
    let path = schema_dir().join(file);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|err| panic!("failed to parse {file}: {err}"))
}

/// `json-schema-to-zod`/Ajv resolve `$ref` against sibling files; the
/// `jsonschema` crate needs the same references inlined by hand since we
/// aren't standing up a full resolver for two files. Mirrors
/// `scripts/gen-contracts.mjs`'s `inlineRefs`.
fn inline_refs(node: &Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.iter().map(inline_refs).collect()),
        Value::Object(map) => {
            if let Some(Value::String(ref_target)) = map.get("$ref") {
                let mut sub = load_raw_schema(ref_target);
                if let Some(obj) = sub.as_object_mut() {
                    obj.remove("$schema");
                    obj.remove("$id");
                    obj.remove("title");
                }
                return inline_refs(&sub);
            }
            Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), inline_refs(v)))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

fn schema_says_valid(schema_file: &str, instance: &Value) -> bool {
    let schema = inline_refs(&load_raw_schema(schema_file));
    let validator = jsonschema::validator_for(&schema)
        .unwrap_or_else(|err| panic!("failed to compile {schema_file}: {err}"));
    validator.is_valid(instance)
}

/// Runs one corpus entry through both sides and asserts they agree.
fn assert_parity<T: Contract>(schema_file: &str, instance: &Value) {
    let ajv_like = schema_says_valid(schema_file, instance);
    let rust_side = idoris_contracts::parse::<T>(instance).is_ok();
    assert_eq!(
        rust_side, ajv_like,
        "parity mismatch for {schema_file} on {instance}: rust={rust_side} schema={ajv_like}"
    );
}

fn digest(c: char) -> String {
    format!("sha256:{}", c.to_string().repeat(64))
}

#[test]
fn inspect_request_corpus() {
    let file = "inspect-request.schema.json";
    for instance in [
        json!({"input": "身份证 110105194912310021"}),
        json!({"input": ""}),
        json!({}),
        json!({"input": 1}),
        json!({"input": null}),
        json!({"input": "x", "privacy": "any"}),
        json!({"messages": [{"role": "user", "content": "x"}]}),
    ] {
        assert_parity::<InspectRequest>(file, &instance);
    }
}

#[test]
fn inspect_response_corpus() {
    let file = "inspect-response.schema.json";
    let valid = json!({
        "sensitivity": "S3",
        "findings": [
            {"kind": "cn_resident_id", "span": {"start": 4, "length": 18}},
            {"kind": "input_limit_exceeded"}
        ],
        "action": "BLOCK"
    });
    assert!(idoris_contracts::parse::<InspectResponse>(&valid).is_ok());
    assert_parity::<InspectResponse>(file, &valid);
    assert_parity::<InspectResponse>(
        file,
        &json!({"sensitivity": "S0", "findings": [], "action": "ALLOW"}),
    );
    let mutations: [(&str, Value); 13] = [
        ("/sensitivity", json!("S4")),
        ("/sensitivity", json!("s3")),
        ("/action", json!("block")),
        ("/action", json!("ESCALATE")),
        ("/findings/0/kind", json!("phone")),
        ("/findings/0/span/length", json!(0)),
        ("/findings/0/span/start", json!(-1)),
        ("/findings/0/span/start", json!(1.5)),
        ("/findings/0/span", Value::Null),
        ("/findings/0/span", json!({"start": 4, "end": 22})),
        (
            "/findings/0/span",
            json!({"start": 4, "length": 18, "end": 22}),
        ),
        (
            "/findings/0",
            json!({"kind": "api_key", "match": "sk-live-1"}),
        ),
        ("/findings", json!(null)),
    ];
    for (pointer, replacement) in mutations {
        let mut instance = valid.clone();
        *instance.pointer_mut(pointer).unwrap() = replacement;
        assert!(idoris_contracts::parse::<InspectResponse>(&instance).is_err());
        assert_parity::<InspectResponse>(file, &instance);
    }
    let mut extra = valid.clone();
    extra["reason"] = json!("matched 110105194912310021");
    assert_parity::<InspectResponse>(file, &extra);
    let mut missing = valid.clone();
    missing.as_object_mut().unwrap().remove("findings");
    assert_parity::<InspectResponse>(file, &missing);
}

// Independent verdicts: agreement alone also passes when both validators are wrong.
fn inspect_response_expected_cases() -> Vec<(Value, bool)> {
    let special = json!({"kind": "input_limit_exceeded"});
    let spanned = json!({"kind": "input_limit_exceeded", "span": {"start": 0, "length": 1}});
    let mobile = json!({"kind": "cn_mobile", "span": {"start": 0, "length": 11}});
    vec![
        (
            json!({"sensitivity": "S0", "findings": [spanned], "action": "BLOCK"}),
            false,
        ),
        (
            json!({"sensitivity": "S0", "findings": [special], "action": "ALLOW"}),
            false,
        ),
        (
            json!({"sensitivity": "S0", "findings": [special], "action": "REDACT"}),
            false,
        ),
        (
            json!({"sensitivity": "S0", "findings": [spanned], "action": "ALLOW"}),
            false,
        ),
        (
            json!({"sensitivity": "S0", "findings": [mobile, special], "action": "ALLOW"}),
            false,
        ),
        (
            json!({"sensitivity": "S0", "findings": [mobile, spanned], "action": "BLOCK"}),
            false,
        ),
        (
            json!({"sensitivity": "S0", "findings": [special], "action": "BLOCK"}),
            true,
        ),
        (
            json!({"sensitivity": "S0", "findings": [mobile, special], "action": "BLOCK"}),
            true,
        ),
        (
            json!({"sensitivity": "S0", "findings": [mobile], "action": "ALLOW"}),
            true,
        ),
        (
            json!({"sensitivity": "S0", "findings": [], "action": "ALLOW"}),
            true,
        ),
    ]
}

#[test]
fn inspect_response_expected_rust_verdicts() {
    let mismatches: Vec<_> = inspect_response_expected_cases()
        .into_iter()
        .filter(|(instance, expected)| {
            idoris_contracts::parse::<InspectResponse>(instance).is_ok() != *expected
        })
        .collect();
    assert!(mismatches.is_empty(), "wrong Rust verdicts: {mismatches:?}");
}

#[test]
fn inspect_response_expected_schema_verdicts() {
    let mismatches: Vec<_> = inspect_response_expected_cases()
        .into_iter()
        .filter(|(instance, expected)| {
            schema_says_valid("inspect-response.schema.json", instance) != *expected
        })
        .collect();
    assert!(
        mismatches.is_empty(),
        "wrong schema verdicts: {mismatches:?}"
    );
}

#[test]
fn admin_v0_backends_corpus() {
    let valid = json!([{
        "provider_id": "omlx-local",
        "locality": "loopback",
        "form": "http_service",
        "lifecycle_runtime_bound": true
    }]);
    assert_parity::<AdminBackendsResponse>("admin-v0-backends.schema.json", &valid);
    assert_parity::<AdminBackendsResponse>("admin-v0-backends.schema.json", &json!([]));
    let mut blank_id = valid.clone();
    blank_id[0]["provider_id"] = json!("");
    assert_parity::<AdminBackendsResponse>("admin-v0-backends.schema.json", &blank_id);
    let mut extra = valid.clone();
    extra[0]["endpoint"] = json!("http://127.0.0.1:8088/v1");
    assert_parity::<AdminBackendsResponse>("admin-v0-backends.schema.json", &extra);
}

#[test]
fn admin_v0_roles_corpus() {
    let valid = json!([{
        "role": "daily",
        "aliases": ["idoris/daily"],
        "catalog_role": true,
        "bound_model": "Qwen3-8B"
    }]);
    assert_parity::<AdminRolesResponse>("admin-v0-roles.schema.json", &valid);
    // wire 1.6.0：`bound_model` 必须出现，可以是 null，不能是空串。
    let mut unbound = valid.clone();
    unbound[0]["bound_model"] = json!(null);
    assert_parity::<AdminRolesResponse>("admin-v0-roles.schema.json", &unbound);
    let mut missing = valid.clone();
    missing[0].as_object_mut().unwrap().remove("bound_model");
    assert_parity::<AdminRolesResponse>("admin-v0-roles.schema.json", &missing);
    let mut blank = valid.clone();
    blank[0]["bound_model"] = json!("");
    assert_parity::<AdminRolesResponse>("admin-v0-roles.schema.json", &blank);
    assert_parity::<AdminRolesResponse>("admin-v0-roles.schema.json", &json!([]));
    let mut empty_aliases = valid.clone();
    empty_aliases[0]["aliases"] = json!([]);
    assert_parity::<AdminRolesResponse>("admin-v0-roles.schema.json", &empty_aliases);
    let mut extra = valid.clone();
    extra[0]["model"] = json!("Qwen3-8B");
    assert_parity::<AdminRolesResponse>("admin-v0-roles.schema.json", &extra);
}

#[test]
fn admin_v0_runtimes_corpus() {
    let observed = json!({"runtimes": [{
        "provider_id": "omlx-local",
        "state": "observed",
        "pressure": "soft",
        "used_gb": 8.5,
        "model_memory_max_gb": 32.0,
        "loaded": ["Qwen3-8B"]
    }]});
    assert_parity::<AdminRuntimesResponse>("admin-v0-runtimes.schema.json", &observed);
    assert_parity::<AdminRuntimesResponse>(
        "admin-v0-runtimes.schema.json",
        &json!({"runtimes": []}),
    );
    let error = json!({"runtimes": [{"provider_id": "omlx-local", "state": "error"}]});
    assert_parity::<AdminRuntimesResponse>("admin-v0-runtimes.schema.json", &error);

    let mut missing_pressure = observed.clone();
    missing_pressure["runtimes"][0]
        .as_object_mut()
        .unwrap()
        .remove("pressure");
    assert_parity::<AdminRuntimesResponse>("admin-v0-runtimes.schema.json", &missing_pressure);
    let mut negative = observed.clone();
    negative["runtimes"][0]["used_gb"] = json!(-1);
    assert_parity::<AdminRuntimesResponse>("admin-v0-runtimes.schema.json", &negative);
    let mut partial_error = error.clone();
    partial_error["runtimes"][0]["pressure"] = json!("ok");
    assert_parity::<AdminRuntimesResponse>("admin-v0-runtimes.schema.json", &partial_error);
    let mut extra = observed.clone();
    extra["runtimes"][0]["endpoint"] = json!("http://127.0.0.1:8088");
    assert_parity::<AdminRuntimesResponse>("admin-v0-runtimes.schema.json", &extra);
}

#[test]
fn admin_v0_models_corpus() {
    let observed = json!({
        "sources": [{
            "provider_id": "omlx-local",
            "source": "http_models_endpoint",
            "state": "observed",
            "models": ["Qwen3-8B"]
        }]
    });
    assert_parity::<AdminModelsResponse>("admin-v0-models.schema.json", &observed);

    let configured = json!({
        "sources": [{
            "provider_id": "claude-subscription",
            "source": "subscription_registration",
            "state": "configured",
            "models": ["claude-sonnet"]
        }]
    });
    assert_parity::<AdminModelsResponse>("admin-v0-models.schema.json", &configured);

    let error = json!({
        "sources": [{
            "provider_id": "omlx-local",
            "source": "http_models_endpoint",
            "state": "error",
            "models": [],
            "error": "unavailable"
        }]
    });
    assert_parity::<AdminModelsResponse>("admin-v0-models.schema.json", &error);

    let mut observed_with_error = observed.clone();
    observed_with_error["sources"][0]["error"] = json!("unavailable");
    assert_parity::<AdminModelsResponse>("admin-v0-models.schema.json", &observed_with_error);

    let mut configured_empty = configured.clone();
    configured_empty["sources"][0]["models"] = json!([]);
    assert_parity::<AdminModelsResponse>("admin-v0-models.schema.json", &configured_empty);

    let mut error_with_model = error.clone();
    error_with_model["sources"][0]["models"] = json!(["should-not-leak"]);
    assert_parity::<AdminModelsResponse>("admin-v0-models.schema.json", &error_with_model);

    let mut wrong_source = observed.clone();
    wrong_source["sources"][0]["source"] = json!("subscription_registration");
    assert_parity::<AdminModelsResponse>("admin-v0-models.schema.json", &wrong_source);
}

#[test]
fn admin_v0_status_corpus() {
    let valid = json!({
        "status": "ok", "service": "idoris", "version": "0.2.0", "contract_version": "1.0.1",
        "instance_id": "instance-1", "components": 2, "runtimes": 1, "subscriptions": 0,
        "budget_configured": true, "audit_configured": true,
        "capacity": {"state": "observed", "entries": [{
            "id": "model-a", "capability": "reasoning", "resident": true,
            "estimated_memory_gb": 12.5, "ctx_limit": 131072, "queue_depth": 1,
            "admission_status": "ready"
        }]}
    });
    assert_parity::<AdminStatusResponse>("admin-v0-status.schema.json", &valid);
    let mut wrong_service = valid.clone();
    wrong_service["service"] = json!("other");
    assert_parity::<AdminStatusResponse>("admin-v0-status.schema.json", &wrong_service);
    let mut bad_capacity = valid.clone();
    bad_capacity["capacity"] = json!({"state": "error", "entries": []});
    assert_parity::<AdminStatusResponse>("admin-v0-status.schema.json", &bad_capacity);
}

/// `admin-v0-upstream.schema.json` / `admin-v0-upstreams.schema.json` (interface spec §2.11.4): the same
/// corpus as `parity.test.ts` plus the cases that only the Rust side can get wrong (`null`, integral
/// bounds), each verdict compared with the schema file and, for the ones that matter, pinned independently.
#[test]
fn admin_v0_upstreams_corpus() {
    let managed = json!({
        "id": "omlx", "engine_kind": "omlx", "state": "ready", "managed": true, "owned": true,
        "port": 19731, "pid": 51234, "restart_required": false, "failure_count": 0
    });
    let resident = json!({
        "id": "lmstudio", "engine_kind": "openai_compat", "state": "ready", "managed": false,
        "owned": false, "port": 1234, "restart_required": false
    });
    let element = "admin-v0-upstream.schema.json";
    let collection = "admin-v0-upstreams.schema.json";

    // Independent verdicts first: these are what the contract says, not just what the two sides agree on.
    let valid = |value: &Value| idoris_contracts::parse::<AdminUpstream>(value).is_ok();
    assert!(valid(&managed));
    assert!(valid(&resident));
    let mut failed = managed.clone();
    failed.as_object_mut().unwrap().remove("pid");
    failed["state"] = json!("failed");
    failed["reason"] = json!("crash_loop");
    failed["owned"] = json!(false);
    failed["restart_required"] = json!(true);
    failed["failure_count"] = json!(6);
    failed["last_failure_at_ms"] = json!(1_763_625_330_123_u64);
    assert!(valid(&failed));

    let mutated = |field: &str, value: Value| {
        let mut item = managed.clone();
        item[field] = value;
        item
    };
    let without = |field: &str| {
        let mut item = managed.clone();
        item.as_object_mut().unwrap().remove(field);
        item
    };
    let rejected = [
        without("restart_required"),
        without("id"),
        without("state"),
        mutated("state", json!("stopping")),
        mutated("state", json!("Ready")),
        mutated("reason", json!("disk_full")),
        mutated("reason", Value::Null),
        mutated("id", json!("")),
        mutated("engine_kind", json!("")),
        mutated("engine_kind", json!("OMLX")),
        mutated("engine_kind", json!("1omlx")),
        mutated("engine_kind", json!("a".repeat(33))),
        mutated("managed", json!("yes")),
        mutated("owned", json!(1)),
        mutated("port", json!(0)),
        mutated("port", json!(65536)),
        mutated("port", json!(1.5)),
        mutated("port", Value::Null),
        mutated("pid", json!(0)),
        mutated("pid", json!(-3)),
        // The integer ranges are the Rust types' ranges: `pid` and `failure_count` are `u32`, the timestamp
        // is pinned to JavaScript's safe-integer range (2^53 - 1) so no consumer rounds it.
        mutated("pid", json!(4_294_967_296_u64)),
        mutated("failure_count", json!(-1)),
        mutated("failure_count", json!(2.5)),
        mutated("failure_count", json!(4_294_967_296_u64)),
        mutated("last_failure_at_ms", json!(-1)),
        mutated("last_failure_at_ms", json!(9_007_199_254_740_992_u64)),
        mutated("last_failure_at_ms", json!(u64::MAX)),
        // No secret-bearing field has a place in the element (`deny_unknown_fields` / `additionalProperties:false`).
        mutated("api_key", json!("secret")),
        mutated("token", json!("secret")),
        mutated("instance_nonce", json!("secret")),
        mutated("endpoint", json!("http://127.0.0.1:19731")),
    ];
    for item in &rejected {
        assert!(!valid(item), "accepted {item}");
    }
    assert!(valid(&mutated("engine_kind", json!("unknown"))));
    assert!(valid(&mutated("engine_kind", json!("a".repeat(32)))));
    assert!(valid(&mutated("port", json!(65535))));
    assert!(valid(&mutated("pid", json!(4_294_967_295_u64))));
    assert!(valid(&mutated("failure_count", json!(4_294_967_295_u64))));
    assert!(valid(&mutated(
        "last_failure_at_ms",
        json!(1_763_625_330_123_u64)
    )));
    assert!(valid(&mutated(
        "last_failure_at_ms",
        json!(9_007_199_254_740_991_u64)
    )));

    // Then parity with the schema file, element by element and inside the collection.
    let accepted = [managed.clone(), resident.clone(), failed];
    for item in accepted.iter().chain(rejected.iter()) {
        assert_parity::<AdminUpstream>(element, item);
        assert_parity::<AdminUpstreamsResponse>(collection, &json!({"upstreams": [item]}));
    }
    for instance in [
        json!({"upstreams": []}),
        json!({"upstreams": [managed, resident]}),
        json!({}),
        json!({"upstreams": {}}),
        json!({"upstreams": [], "default": "omlx"}),
    ] {
        assert_parity::<AdminUpstreamsResponse>(collection, &instance);
    }
}

#[test]
fn admin_v0_status_rejects_non_finite_capacity_memory() {
    for estimated_memory_gb in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
        let status = AdminStatusResponse {
            status: "ok".into(),
            service: "idoris".into(),
            version: "0.2.0".into(),
            contract_version: "1.0.1".into(),
            instance_id: "instance-1".into(),
            components: 0,
            runtimes: 0,
            subscriptions: 0,
            budget_configured: false,
            audit_configured: false,
            capacity: AdminCapacitySnapshot {
                state: AdminCapacityState::Observed,
                entries: Some(vec![AdminCapacityEntry {
                    id: "model-a".into(),
                    capability: "reasoning".into(),
                    resident: true,
                    estimated_memory_gb,
                    ctx_limit: 1,
                    queue_depth: 0,
                    admission_status: AdminAdmissionStatus::Ready,
                }]),
            },
        };
        assert!(
            status.validate().is_err(),
            "accepted {estimated_memory_gb:?}"
        );
    }
}

#[test]
fn provider_corpus() {
    let valid = json!({
        "id": "omlx-local", "family": "local", "tier": "local", "capabilities": ["chat"],
        "privacy_class": "local_only", "cost": {"input_per_m": 0, "output_per_m": 0}, "locality": "loopback",
    });
    assert_parity::<ProviderDescriptor>("provider.schema.json", &valid);

    let mut empty_caps = valid.clone();
    empty_caps["capabilities"] = json!([]);
    assert_parity::<ProviderDescriptor>("provider.schema.json", &empty_caps);

    let mut bad_tier = valid.clone();
    bad_tier["tier"] = json!("cloud");
    assert_parity::<ProviderDescriptor>("provider.schema.json", &bad_tier);

    let mut extra_field = valid.clone();
    extra_field["nope"] = json!(true);
    assert_parity::<ProviderDescriptor>("provider.schema.json", &extra_field);
}

#[test]
fn component_card_corpus() {
    let provider = json!({
        "id": "omlx-local", "family": "local", "tier": "local", "capabilities": ["chat"],
        "privacy_class": "local_only", "cost": {"input_per_m": 0, "output_per_m": 0}, "locality": "loopback",
    });
    let valid = json!({
        "provider": provider, "form": "http_service", "endpoint": "http://127.0.0.1:8088/v1",
        "version_pin": "omlx@0.6.4", "privacy_class": "local_only", "allowed_egress": ["loopback"],
        "fallback_policy": "fail_closed", "fail_closed": true,
        "load_policy": {"mode": "resident", "keepalive": {"pinned": true}, "admission": "coexist"},
    });
    assert_parity::<ComponentCard>("component-card.schema.json", &valid);

    let mut blank_pin = valid.clone();
    blank_pin["version_pin"] = json!("");
    assert_parity::<ComponentCard>("component-card.schema.json", &blank_pin);

    let mut bad_egress = valid.clone();
    bad_egress["allowed_egress"] = json!(["internet", "typo"]);
    assert_parity::<ComponentCard>("component-card.schema.json", &bad_egress);

    let mut with_extensions = valid.clone();
    with_extensions["extensions"] = json!({"provider.anthropic.prompt_cache": {"ttl": 5}});
    assert_parity::<ComponentCard>("component-card.schema.json", &with_extensions);
}

#[test]
fn load_policy_corpus() {
    assert_parity::<LoadPolicy>(
        "load-policy.schema.json",
        &json!({"mode": "resident", "keepalive": {"pinned": true}, "admission": "coexist"}),
    );
    assert_parity::<LoadPolicy>(
        "load-policy.schema.json",
        &json!({"mode": "on_demand", "keepalive": {"idle_ttl_s": 300}, "admission": "requires_eviction"}),
    );
    assert_parity::<LoadPolicy>(
        "load-policy.schema.json",
        &json!({"mode": "resident", "keepalive": {}, "admission": "coexist"}),
    );
    assert_parity::<LoadPolicy>(
        "load-policy.schema.json",
        &json!({"mode": "resident", "keepalive": {"pinned": true, "idle_ttl_s": 5}, "admission": "coexist"}),
    );
    assert_parity::<LoadPolicy>(
        "load-policy.schema.json",
        &json!({"mode": "sometimes", "keepalive": {"pinned": true}, "admission": "coexist"}),
    );
    assert_parity::<LoadPolicy>(
        "load-policy.schema.json",
        &json!({"mode": "resident", "keepalive": {"idle_ttl_s": 0}, "admission": "coexist"}),
    );
}

#[test]
fn adapter_manifest_corpus() {
    let valid = json!({
        "adapter_id": "lora-1", "base_model_id": "Qwen3-4B-mlx", "base_digest": digest('a'),
        "tokenizer_digest": digest('b'), "rank": 16, "data_class": "synthetic",
    });
    assert_parity::<AdapterManifest>("adapter-manifest.schema.json", &valid);

    let mut blank_id = valid.clone();
    blank_id["adapter_id"] = json!("");
    assert_parity::<AdapterManifest>("adapter-manifest.schema.json", &blank_id);

    let mut short_digest = valid.clone();
    short_digest["base_digest"] = json!("sha256:abc");
    assert_parity::<AdapterManifest>("adapter-manifest.schema.json", &short_digest);

    let mut zero_rank = valid.clone();
    zero_rank["rank"] = json!(0);
    assert_parity::<AdapterManifest>("adapter-manifest.schema.json", &zero_rank);

    let mut bad_class = valid.clone();
    bad_class["data_class"] = json!("nope");
    assert_parity::<AdapterManifest>("adapter-manifest.schema.json", &bad_class);
}

#[test]
fn training_sample_corpus() {
    let valid = json!({
        "sample_id": "s-1", "data_class": "synthetic",
        "source": {"kind": "refined_from_synthetic"},
        "messages": [{"role": "user", "content": "hi"}, {"role": "assistant", "content": "hello"}],
    });
    assert_parity::<TrainingSample>("training-sample.schema.json", &valid);

    let mut bad_class = valid.clone();
    bad_class["data_class"] = json!("nope");
    assert_parity::<TrainingSample>("training-sample.schema.json", &bad_class);

    let mut one_message = valid.clone();
    one_message["messages"] = json!([{"role": "user", "content": "hi"}]);
    assert_parity::<TrainingSample>("training-sample.schema.json", &one_message);

    let mut bad_source_kind = valid.clone();
    bad_source_kind["source"] = json!({"kind": "from_the_internet"});
    assert_parity::<TrainingSample>("training-sample.schema.json", &bad_source_kind);

    let mut blank_sample_id = valid.clone();
    blank_sample_id["sample_id"] = json!("");
    assert_parity::<TrainingSample>("training-sample.schema.json", &blank_sample_id);
}

#[test]
fn task_profile_corpus() {
    assert_parity::<TaskProfile>("task-profile.schema.json", &json!({}));
    assert_parity::<TaskProfile>("task-profile.schema.json", &json!({"privacy": "nope"}));
    assert_parity::<TaskProfile>("task-profile.schema.json", &json!({"capabilities": []}));
}

#[test]
fn routing_policy_corpus() {
    assert_parity::<RoutingPolicy>(
        "routing-policy.schema.json",
        &json!({"routing_policy": {"version": 1, "rules": [{"if": {"privacy": "local_only"}, "then": {"tiers": ["local", "lora"], "fail_closed": true}}], "default": {"tiers": ["local"], "fail_closed": true}}}),
    );
    assert_parity::<RoutingPolicy>(
        "routing-policy.schema.json",
        &json!({"routing_policy": {"version": 1, "rules": []}}),
    );
    assert_parity::<RoutingPolicy>(
        "routing-policy.schema.json",
        &json!({"routing_policy": {"version": 1, "rules": [], "default": {}}}),
    );
    assert_parity::<RoutingPolicy>(
        "routing-policy.schema.json",
        &json!({"routing_policy": {"version": 1, "rules": [{"if": {}, "then": {}}], "default": {"tiers": ["local"]}}}),
    );
    assert_parity::<RoutingPolicy>(
        "routing-policy.schema.json",
        &json!({"routing_policy": {"version": 1, "rules": [], "default": {"tiers": []}}}),
    );
}

#[test]
fn tenant_corpus() {
    let valid = json!({
        "tenant_id": "acme-co",
        "budget": {"limit_minor": 5_000_000, "spent_minor": 1_234_567, "scope": "paid_only"},
        "billing_timezone": "Asia/Bangkok",
        "quota": {"rpm": 60, "tpm": 200_000},
    });
    assert_parity::<TenantContext>("tenant.schema.json", &valid);

    let mut no_scope = valid.clone();
    no_scope["budget"] = json!({"limit_minor": 1, "spent_minor": 0});
    let parsed = idoris_contracts::parse::<TenantContext>(&no_scope)
        .expect("budget.scope should default to paid_only");
    assert_eq!(
        parsed.budget.scope,
        idoris_contracts::tenant::BudgetScope::PaidOnly
    );

    let mut blank_tenant = valid.clone();
    blank_tenant["tenant_id"] = json!("   ");
    // `pattern: "\\S"` is a core JSON Schema keyword, so both sides reject it.
    assert_parity::<TenantContext>("tenant.schema.json", &blank_tenant);

    // NOT run through `assert_parity`: `billing_timezone`'s
    // `format: "iana-timezone"` is a custom format the `jsonschema` crate
    // doesn't enforce out of the box (unregistered custom formats are
    // no-ops per the JSON Schema spec), so the raw schema alone accepts this
    // — only the TS side's hand-written `superRefine` and our
    // `is_iana_time_zone` actually check it. Asserting the Rust side directly
    // against the known TS-side verdict (reject) instead.
    let mut bad_tz = valid.clone();
    bad_tz["billing_timezone"] = json!("Mars/Phobos");
    assert!(idoris_contracts::parse::<TenantContext>(&bad_tz).is_err());
}
