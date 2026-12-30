#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use super::*;
use crate::test_support::TempDir;

fn store() -> PrivacyStore {
    PrivacyStore::open_in_memory().unwrap()
}

fn policy(mode: EgressMode, destinations: &[&str]) -> EgressPolicy {
    EgressPolicy {
        egress_mode: mode,
        allowed_destinations: destinations.iter().map(|s| s.to_string()).collect(),
    }
}

fn audit(request_id: &str) -> NewPrivacyAudit {
    NewPrivacyAudit {
        ts_ms: 1_000,
        request_id: request_id.to_string(),
        destination: Some("provider-a".to_string()),
        kinds: BTreeMap::from([("person".to_string(), 2)]),
        outcome: PrivacyOutcome::Redacted,
        reason: Some("egress_blocked_by_policy".to_string()),
    }
}

// ---------------------------------------------------------------------------
// 线上字符串
// ---------------------------------------------------------------------------

#[test]
fn every_mode_and_outcome_string_is_pinned_and_round_trips() {
    // 数据库里的字符串是契约：只能加，不能改。
    let modes = [(EgressMode::Block, "block"), (EgressMode::Redact, "redact")];
    assert_eq!(modes.len(), EgressMode::ALL.len());
    for ((mode, text), listed) in modes.iter().zip(EgressMode::ALL) {
        assert_eq!(*mode, listed);
        assert_eq!(mode.as_str(), *text);
        assert_eq!(EgressMode::parse(text), Some(*mode));
    }
    assert_eq!(EgressMode::parse("BLOCK"), None);
    assert_eq!(EgressMode::parse(""), None);

    let outcomes = [
        (PrivacyOutcome::Local, "local"),
        (PrivacyOutcome::Redacted, "redacted"),
        (PrivacyOutcome::External, "external"),
    ];
    assert_eq!(outcomes.len(), PrivacyOutcome::ALL.len());
    for ((outcome, text), listed) in outcomes.iter().zip(PrivacyOutcome::ALL) {
        assert_eq!(*outcome, listed);
        assert_eq!(outcome.as_str(), *text);
        assert_eq!(PrivacyOutcome::parse(text), Some(*outcome));
    }
    assert_eq!(PrivacyOutcome::parse("Local"), None);
    assert_eq!(PrivacyOutcome::parse(""), None);
}

// ---------------------------------------------------------------------------
// 策略：没写过是 None；写空列表就是「已配置」
// ---------------------------------------------------------------------------

#[test]
fn never_written_is_none_and_an_empty_list_means_configured() {
    let store = store();
    // 没写过：None。调用方据此走 v0.8.0 的旧行为，这是硬约束。
    assert_eq!(store.get_policy("t").unwrap(), None);
    // 写空列表：Some，语义立即变成「已配置，列表之外一个都不允许」。
    let stored = store
        .put_policy("t", &policy(EgressMode::Block, &[]), 7)
        .unwrap();
    assert_eq!(stored.updated_at_ms, 7);
    assert_eq!(stored.policy, policy(EgressMode::Block, &[]));
    let fetched = store.get_policy("t").unwrap().unwrap();
    assert_eq!(fetched, stored);
    // 另一个租户仍然没写过
    assert_eq!(store.get_policy("other").unwrap(), None);
}

#[test]
fn destinations_are_deduplicated_and_sorted_on_write() {
    let store = store();
    let stored = store
        .put_policy("t", &policy(EgressMode::Redact, &["b", "a", "a", "c"]), 1)
        .unwrap();
    assert_eq!(
        stored.policy.allowed_destinations,
        vec!["a".to_string(), "b".to_string(), "c".to_string()]
    );
    assert_eq!(
        store
            .get_policy("t")
            .unwrap()
            .unwrap()
            .policy
            .allowed_destinations,
        vec!["a".to_string(), "b".to_string(), "c".to_string()]
    );
}

#[test]
fn policy_and_audit_survive_reopening_the_database() {
    let dir = TempDir::new("privacy-reopen");
    let path = dir.db("privacy.sqlite3");
    {
        let store = PrivacyStore::open(&path).unwrap();
        assert_eq!(store.get_policy("t").unwrap(), None);
        store
            .put_policy("t", &policy(EgressMode::Redact, &["b", "a"]), 42)
            .unwrap();
        store.append_audit("t", &audit("req-1")).unwrap();
    }
    let store = PrivacyStore::open(&path).unwrap();
    let stored = store.get_policy("t").unwrap().unwrap();
    assert_eq!(stored.updated_at_ms, 42);
    assert_eq!(stored.policy.egress_mode, EgressMode::Redact);
    assert_eq!(
        stored.policy.allowed_destinations,
        vec!["a".to_string(), "b".to_string()]
    );
    assert_eq!(store.list_audit("t", 0, 10).unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// 坏行返回 Err，绝不是 None 或默认值
// ---------------------------------------------------------------------------

#[test]
fn a_stored_policy_row_that_cannot_be_parsed_is_an_error_not_none() {
    let store = store();
    {
        let conn = store.lock();
        conn.execute(
            "INSERT INTO privacy_policies (tenant_id, egress_mode, allowed_destinations, updated_at_ms)
             VALUES ('bad-mode', 'bogus', '[]', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO privacy_policies (tenant_id, egress_mode, allowed_destinations, updated_at_ms)
             VALUES ('bad-json', 'block', 'not json', 1)",
            [],
        )
        .unwrap();
    }
    // 未知模式、坏 JSON 都必须 Err：返回 None 会让请求走回旧行为。
    assert!(matches!(
        store.get_policy("bad-mode"),
        Err(PrivacyStoreError::Corrupt(_))
    ));
    assert!(matches!(
        store.get_policy("bad-json"),
        Err(PrivacyStoreError::Corrupt(_))
    ));
    // 环行租户不受影响，仍然是「没写过」
    assert_eq!(store.get_policy("other").unwrap(), None);
    // 写策略也不会静悄悄覆盖坏行
    assert!(
        store
            .put_policy("bad-mode", &policy(EgressMode::Block, &[]), 2)
            .is_err()
    );
}

#[test]
fn a_corrupt_audit_row_is_an_error_not_silently_skipped() {
    let store = store();
    {
        let conn = store.lock();
        for (tenant, kinds, outcome, reason) in [
            ("bad-outcome", "{}", "bogus", "null"),
            ("bad-kinds-json", "not json", "local", "null"),
            ("bad-kinds-key", "{\"Body Text\": 1}", "local", "null"),
            ("bad-reason", "{}", "local", "\"Not A Reason\""),
        ] {
            conn.execute(
                "INSERT INTO privacy_audit (tenant_id, ts_ms, request_id, destination, kinds, outcome, reason)
                 VALUES (?1, 1, 'req', NULL, ?2, ?3, ?4)",
                params![tenant, kinds, outcome, reason],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO privacy_audit (tenant_id, ts_ms, request_id, destination, kinds, outcome, reason)
             VALUES ('good', 1, 'req', NULL, '{\"person\": 1}', 'local', NULL)",
            [],
        )
        .unwrap();
    }
    for tenant in [
        "bad-outcome",
        "bad-kinds-json",
        "bad-kinds-key",
        "bad-reason",
    ] {
        assert!(
            matches!(
                store.list_audit(tenant, 0, 10),
                Err(PrivacyStoreError::Corrupt(_))
            ),
            "{tenant}"
        );
    }
    // 好的行照常读出来
    assert_eq!(store.list_audit("good", 0, 10).unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// PUT 幂等
// ---------------------------------------------------------------------------

#[test]
fn re_putting_identical_content_does_not_touch_updated_at() {
    let store = store();
    let first = store
        .put_policy("t", &policy(EgressMode::Redact, &["b", "a", "a"]), 100)
        .unwrap();
    assert_eq!(first.updated_at_ms, 100);
    // 完全相同（含顺序、重复数不同的写法，归一化后一样）：不动 updated_at_ms
    let same = store
        .put_policy("t", &policy(EgressMode::Redact, &["a", "b"]), 200)
        .unwrap();
    assert_eq!(same.updated_at_ms, 100);
    let same_again = store
        .put_policy("t", &policy(EgressMode::Redact, &["b", "a", "a"]), 300)
        .unwrap();
    assert_eq!(same_again.updated_at_ms, 100);
    assert_eq!(store.get_policy("t").unwrap().unwrap().updated_at_ms, 100);
    // 内容变了（模式或目的地）：更新
    let changed = store
        .put_policy("t", &policy(EgressMode::Block, &["a", "b"]), 400)
        .unwrap();
    assert_eq!(changed.updated_at_ms, 400);
    let changed2 = store
        .put_policy("t", &policy(EgressMode::Block, &["a"]), 500)
        .unwrap();
    assert_eq!(changed2.updated_at_ms, 500);
    assert_eq!(store.get_policy("t").unwrap().unwrap().updated_at_ms, 500);
}

// ---------------------------------------------------------------------------
// 非法目的地
// ---------------------------------------------------------------------------

#[test]
fn invalid_destinations_are_rejected_without_echoing_the_value() {
    let store = store();
    // 错误消息是常量：构造上就不可能带出被拒绝的原值。
    const MESSAGE: &str = "privacy store: field allowed_destinations is invalid";
    const DEBUG: &str = "InvalidField(\"allowed_destinations\")";
    for bad in ["", " a", "a ", "a,b", "a\nb", "a\tb", "x\u{7f}y", " "] {
        let err = store
            .put_policy("t", &policy(EgressMode::Block, &[bad]), 1)
            .unwrap_err();
        assert!(
            matches!(err, PrivacyStoreError::InvalidField("allowed_destinations")),
            "{bad:?}"
        );
        assert_eq!(err.to_string(), MESSAGE, "{bad:?}");
        assert_eq!(format!("{err:?}"), DEBUG, "{bad:?}");
        // 被拒的写入没有留下任何东西：仍然是「没写过」
        assert_eq!(store.get_policy("t").unwrap(), None, "{bad:?}");
    }
    // 混在合法值里的非法值也整单拒绝
    let err = store
        .put_policy("t", &policy(EgressMode::Block, &["ok", "bad,value"]), 1)
        .unwrap_err();
    assert!(matches!(
        err,
        PrivacyStoreError::InvalidField("allowed_destinations")
    ));
    assert_eq!(store.get_policy("t").unwrap(), None);
    // 空列表合法
    store
        .put_policy("t", &policy(EgressMode::Block, &[]), 1)
        .unwrap();
    assert!(store.get_policy("t").unwrap().is_some());
}

// ---------------------------------------------------------------------------
// 租户隔离
// ---------------------------------------------------------------------------

#[test]
fn policy_and_audit_are_strictly_tenant_scoped() {
    let store = store();
    store
        .put_policy("tenant-a", &policy(EgressMode::Block, &["p1"]), 1)
        .unwrap();
    assert_eq!(store.get_policy("tenant-b").unwrap(), None);
    assert_eq!(
        store
            .get_policy("tenant-a")
            .unwrap()
            .unwrap()
            .policy
            .allowed_destinations,
        vec!["p1".to_string()]
    );

    let a1 = store.append_audit("tenant-a", &audit("a-1")).unwrap();
    let b1 = store.append_audit("tenant-b", &audit("b-1")).unwrap();
    let a2 = store.append_audit("tenant-a", &audit("a-2")).unwrap();
    // id 全库单调递增，但列表严格按租户隔离
    assert!(a1 < b1 && b1 < a2);
    let ids = |rows: Vec<PrivacyAuditRecord>| rows.iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(
        ids(store.list_audit("tenant-a", 0, 10).unwrap()),
        vec![a1, a2]
    );
    assert_eq!(ids(store.list_audit("tenant-b", 0, 10).unwrap()), vec![b1]);
    // 用别人的 id 当游标：不会看到别人的行，自己的行也不丢
    assert_eq!(ids(store.list_audit("tenant-a", b1, 10).unwrap()), vec![a2]);
    assert_eq!(
        ids(store.list_audit("tenant-b", a2, 10).unwrap()),
        Vec::<i64>::new()
    );
    // 策略互不影响
    store
        .put_policy("tenant-b", &policy(EgressMode::Redact, &[]), 2)
        .unwrap();
    assert_eq!(
        store
            .get_policy("tenant-a")
            .unwrap()
            .unwrap()
            .policy
            .egress_mode,
        EgressMode::Block
    );
}

// ---------------------------------------------------------------------------
// 审计：游标翻页、校验、并发
// ---------------------------------------------------------------------------

#[test]
fn audit_cursor_paginates_in_ascending_id_order() {
    let store = store();
    let mut ids = Vec::new();
    for index in 0..5 {
        ids.push(
            store
                .append_audit("t", &audit(&format!("req-{index}")))
                .unwrap(),
        );
    }
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    // 第一页
    let page = store.list_audit("t", 0, 2).unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!((page[0].id, page[1].id), (ids[0], ids[1]));
    // 翻页：after 用上一页最后一条的 id
    let page2 = store.list_audit("t", page[1].id, 2).unwrap();
    assert_eq!(page2.len(), 2);
    assert_eq!((page2[0].id, page2[1].id), (ids[2], ids[3]));
    let page3 = store.list_audit("t", page2[1].id, 2).unwrap();
    assert_eq!(page3.len(), 1);
    assert_eq!(page3[0].id, ids[4]);
    assert!(store.list_audit("t", ids[4], 10).unwrap().is_empty());
    // limit 生效
    assert_eq!(store.list_audit("t", 0, 3).unwrap().len(), 3);
    // 记录往返
    let record = &page[0];
    assert_eq!(record.ts_ms, 1_000);
    assert_eq!(record.request_id, "req-0");
    assert_eq!(record.destination.as_deref(), Some("provider-a"));
    assert_eq!(record.kinds, BTreeMap::from([("person".to_string(), 2)]));
    assert_eq!(record.outcome, PrivacyOutcome::Redacted);
    assert_eq!(record.reason.as_deref(), Some("egress_blocked_by_policy"));
    // destination / reason 为空也往返
    let mut sparse = audit("req-sparse");
    sparse.destination = None;
    sparse.reason = None;
    sparse.outcome = PrivacyOutcome::Local;
    let id = store.append_audit("t", &sparse).unwrap();
    let row = store
        .list_audit("t", id - 1, 10)
        .unwrap()
        .into_iter()
        .find(|r| r.id == id)
        .unwrap();
    assert_eq!(row.destination, None);
    assert_eq!(row.reason, None);
    assert_eq!(row.outcome, PrivacyOutcome::Local);
}

#[test]
fn audit_kinds_keys_and_reason_reject_anything_but_the_token_shape() {
    let store = store();
    // 错误消息是常量：构造上就不可能带出被拒绝的原值。
    const KEY_MESSAGE: &str = "privacy store: field kinds key is invalid";
    const KEY_DEBUG: &str = "InvalidField(\"kinds key\")";
    const REASON_MESSAGE: &str = "privacy store: field reason is invalid";
    const REASON_DEBUG: &str = "InvalidField(\"reason\")";
    let body = "王小明的手机是 13800000000";
    for bad_key in ["", "Person", "with space", "a-b", &"k".repeat(65), body] {
        let mut record = audit("req");
        record.kinds = BTreeMap::from([(bad_key.to_string(), 1)]);
        let err = store.append_audit("t", &record).unwrap_err();
        assert!(
            matches!(err, PrivacyStoreError::InvalidField("kinds key")),
            "{bad_key:?}"
        );
        assert_eq!(err.to_string(), KEY_MESSAGE, "{bad_key:?}");
        assert_eq!(format!("{err:?}"), KEY_DEBUG, "{bad_key:?}");
    }
    for bad_reason in ["", "Bad Reason", "with-dash", &"r".repeat(65), body] {
        let mut record = audit("req");
        record.reason = Some(bad_reason.to_string());
        let err = store.append_audit("t", &record).unwrap_err();
        assert!(
            matches!(err, PrivacyStoreError::InvalidField("reason")),
            "{bad_reason:?}"
        );
        assert_eq!(err.to_string(), REASON_MESSAGE, "{bad_reason:?}");
        assert_eq!(format!("{err:?}"), REASON_DEBUG, "{bad_reason:?}");
    }
    // 正文样本：错误里绝不能出现原值
    let mut record = audit("req");
    record.kinds = BTreeMap::from([(body.to_string(), 1)]);
    let err = store.append_audit("t", &record).unwrap_err();
    assert!(!err.to_string().contains(body));
    assert!(!format!("{err:?}").contains(body));
    // 被拒的写入没有留下任何东西
    assert!(store.list_audit("t", 0, 10).unwrap().is_empty());
    // 边界合法：64 个字符、小写数字下划线
    let mut ok = audit("req");
    ok.kinds = BTreeMap::from([("a".repeat(64), 1), ("person_2".to_string(), 3)]);
    ok.reason = Some("no_allowed_destination".to_string());
    store.append_audit("t", &ok).unwrap();
    let rows = store.list_audit("t", 0, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kinds.len(), 2);
}

#[test]
fn two_connections_appending_concurrently_get_unique_monotonic_ids() {
    let dir = TempDir::new("privacy-concurrent");
    let path = dir.db("privacy.sqlite3");
    let first = PrivacyStore::open(&path).unwrap();
    let second = PrivacyStore::open(&path).unwrap();
    let mut handles = Vec::new();
    for (store, tag) in [(first, "a"), (second, "b")] {
        handles.push(std::thread::spawn(move || {
            let mut ids = Vec::new();
            for index in 0..50 {
                ids.push(
                    store
                        .append_audit("tenant", &audit(&format!("req-{tag}-{index}")))
                        .unwrap(),
                );
            }
            ids
        }));
    }
    let mut all = Vec::new();
    for handle in handles {
        let ids = handle.join().unwrap();
        // 每个连接自己追加的 id 严格递增
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        all.extend(ids);
    }
    all.sort_unstable();
    // 100 条，id 恰好是 1..=100：两个连接并发追加时 id 唯一、递增、不复用
    assert_eq!(all, (1..=100).collect::<Vec<i64>>());
    // 落库的行数也一致
    let store = PrivacyStore::open(&path).unwrap();
    assert_eq!(store.list_audit("tenant", 0, 200).unwrap().len(), 100);
}

// ---------------------------------------------------------------------------
// 迁移与共库
// ---------------------------------------------------------------------------

#[test]
fn running_the_migration_twice_has_no_side_effects() {
    let dir = TempDir::new("privacy-migrate-twice");
    let path = dir.db("privacy.sqlite3");
    let store = PrivacyStore::open(&path).unwrap();
    store
        .put_policy("t", &policy(EgressMode::Block, &["p"]), 1)
        .unwrap();
    store.append_audit("t", &audit("req-1")).unwrap();
    drop(store);
    // 再打开两次：迁移幂等，数据不变
    for _ in 0..2 {
        let again = PrivacyStore::open(&path).unwrap();
        assert_eq!(again.get_policy("t").unwrap().unwrap().updated_at_ms, 1);
        assert_eq!(again.list_audit("t", 0, 10).unwrap().len(), 1);
    }
}

#[test]
fn it_coexists_with_budget_ledger_and_event_log_in_one_database_file() {
    let dir = TempDir::new("privacy-coexist");
    let path = dir.db("shared.sqlite3");
    let budget = crate::budget::BudgetLedger::open(&path).unwrap();
    let events = crate::event_log::EventLogStore::open(&path).unwrap();
    let privacy = PrivacyStore::open(&path).unwrap();
    privacy
        .put_policy("tenant", &policy(EgressMode::Block, &[]), 1)
        .unwrap();
    privacy.append_audit("tenant", &audit("req-1")).unwrap();
    drop((budget, events, privacy));
    // 重新打开：迁移是幂等的，数据还在
    let again = PrivacyStore::open(&path).unwrap();
    assert!(again.get_policy("tenant").unwrap().is_some());
    assert_eq!(again.list_audit("tenant", 0, 10).unwrap().len(), 1);
    let again_twice = PrivacyStore::open(&path).unwrap();
    assert_eq!(again_twice.list_audit("tenant", 0, 10).unwrap().len(), 1);
    // 别的 store 也还能正常打开
    crate::budget::BudgetLedger::open(&path).unwrap();
    crate::event_log::EventLogStore::open(&path).unwrap();
}
