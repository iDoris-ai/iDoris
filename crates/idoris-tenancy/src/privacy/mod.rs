//! 数据保护（隐私分级与脱敏）PR-1：按租户的外发策略与隐私审计的持久化存储（SQLite）。
//!
//! 设计依据：`docs/design/data-protection.md` §4（两种模式与类别）、§8 第 1 条（策略接口：
//! PUT 幂等；第一次 PUT 哪怕写空列表也是不可逆的切换点；本期不提供清除接口）与第 5 条
//! （审计：`id` 单调递增作游标，不含原值）。HTTP 接口与 `storage.rs` 的启动装配不在这里。
//!
//! # 硬约束：没写过策略时，行为必须和 v0.8.0 完全相同
//!
//! [`PrivacyStore::get_policy`] 返回 `Ok(None)` **只**表示「这个租户从没写过策略」，调用方据此走旧行为。
//! 库里已经有行但解析不了（未知模式、坏 JSON）时必须返回 `Err`，绝不能返回 `None` 或默认值：
//! `None` 会让请求静悄悄走回旧行为。读取审计记录同理：坏行返回 `Err`，不跳过、不替代。
//!
//! # 审计里没有正文
//!
//! 审计只记「发了什么类型、几个、发到哪、结局是什么、原因码」，不记原值（设计 §2 审计行、§8 第 5 条）。
//! `kinds` 的键和 `reason` 只接受 `[a-z0-9_]{1,64}`，不合法就拒绝写入，且错误信息、Debug 里都不带原值；
//! 这是防止正文误入审计的唯一一道校验，不另加别的。
//!
//! 与其它 store 共用同一个 SQLite 文件时互不干扰（各有各的版本表）。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

#[cfg(test)]
mod tests;

const MIGRATION_0001: &str = include_str!("migrations/0001_privacy.sql");

/// 隐私存储的错误。错误信息里不带任何被拒绝的原值或库里行的内容。
#[derive(Debug, Error)]
pub enum PrivacyStoreError {
    #[error("privacy store sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("privacy store json error: {0}")]
    Json(#[from] serde_json::Error),
    /// 某个字段不合法（目的地、审计 `kinds` 的键、`reason`）。只带字段名，不带原值。
    #[error("privacy store: field {0} is invalid")]
    InvalidField(&'static str),
    /// 库里的行解析不了。只带静态描述，不带行内容。
    #[error("privacy store: stored row is corrupt: {0}")]
    Corrupt(&'static str),
}

/// 外发模式（设计 §4）。线上（数据库里）的字符串**不可变**，只能加不能改。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EgressMode {
    /// 严格模式（默认）：命中可脱敏的类别也改本机。
    Block,
    /// 脱敏外发（管理员开启）：脱敏后外发。
    Redact,
}

impl EgressMode {
    pub const ALL: [EgressMode; 2] = [EgressMode::Block, EgressMode::Redact];

    /// 数据库里的字符串。**不可变**。
    pub fn as_str(self) -> &'static str {
        match self {
            EgressMode::Block => "block",
            EgressMode::Redact => "redact",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        EgressMode::ALL
            .into_iter()
            .find(|mode| mode.as_str() == text)
    }
}

/// 租户的外发策略（设计 §8 第 1 条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressPolicy {
    pub egress_mode: EgressMode,
    /// 允许的外部目的地（provider id）。写入前去重并按字典序排列；空列表合法，
    /// 写入后语义立即变成「已配置，列表之外一个都不允许」。
    pub allowed_destinations: Vec<String>,
}

/// 库里存的一行策略。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPolicy {
    pub policy: EgressPolicy,
    pub updated_at_ms: i64,
}

/// 一次请求的隐私结局（设计 §8 第 3 条响应头）。线上字符串**不可变**。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrivacyOutcome {
    /// 由本机处理。
    Local,
    /// 脱敏后外发。
    Redacted,
    /// 原文外发。
    External,
}

impl PrivacyOutcome {
    pub const ALL: [PrivacyOutcome; 3] = [
        PrivacyOutcome::Local,
        PrivacyOutcome::Redacted,
        PrivacyOutcome::External,
    ];

    /// 数据库里的字符串。**不可变**。
    pub fn as_str(self) -> &'static str {
        match self {
            PrivacyOutcome::Local => "local",
            PrivacyOutcome::Redacted => "redacted",
            PrivacyOutcome::External => "external",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        PrivacyOutcome::ALL
            .into_iter()
            .find(|outcome| outcome.as_str() == text)
    }
}

/// 要追加的一条审计记录。只含类别计数，不含原值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPrivacyAudit {
    pub ts_ms: i64,
    pub request_id: String,
    pub destination: Option<String>,
    /// 内容类别 → 命中次数。键只接受 `[a-z0-9_]{1,64}`。
    pub kinds: BTreeMap<String, u64>,
    pub outcome: PrivacyOutcome,
    /// 原因码，只接受 `[a-z0-9_]{1,64}`。
    pub reason: Option<String>,
}

/// 库里的一行审计记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyAuditRecord {
    pub id: i64,
    pub ts_ms: i64,
    pub request_id: String,
    pub destination: Option<String>,
    pub kinds: BTreeMap<String, u64>,
    pub outcome: PrivacyOutcome,
    pub reason: Option<String>,
}

/// 隐私策略与审计的存储。与其它 store 共用同一个 SQLite 文件时互不干扰（各有各的版本表）。
pub struct PrivacyStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for PrivacyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivacyStore { .. }")
    }
}

/// 目的地 id：非空、首尾无空白、不含逗号（`X-iDoris-Destinations` 的分隔符）、不含控制字符。
fn is_valid_destination(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && !id.contains(',') && !id.chars().any(char::is_control)
}

/// 审计令牌（`kinds` 的键、`reason`）：`[a-z0-9_]{1,64}`。
/// 这是防止正文误入审计的唯一一道校验。
fn is_audit_token(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

impl PrivacyStore {
    /// 打开（必要时创建）数据库文件并应用迁移。连接不额外设置任何 PRAGMA（只有 5 秒的
    /// busy_timeout，和 rusqlite 的默认值相同）；要用统一连接设置时走 [`PrivacyStore::new`]，
    /// 传入现成的连接。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PrivacyStoreError> {
        let conn = Connection::open(path.as_ref())?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::new(conn)
    }

    /// 内存库，测试用。
    pub fn open_in_memory() -> Result<Self, PrivacyStoreError> {
        Self::new(Connection::open_in_memory()?)
    }

    /// 在一条现成的连接上应用迁移。
    pub fn new(mut conn: Connection) -> Result<Self, PrivacyStoreError> {
        run_migrations(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 毒化的互斥锁只在上一个调用 panic 时出现；每个方法都是单个事务或单条语句，
    /// 要么提交要么随 drop 回滚。
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 读租户的策略。`Ok(None)` **只**表示从没写过；库里的行解析不了返回 `Err`。
    pub fn get_policy(&self, tenant_id: &str) -> Result<Option<StoredPolicy>, PrivacyStoreError> {
        let conn = self.lock();
        read_policy(&conn, tenant_id)
    }

    /// 幂等 upsert：目的地去重并按字典序存；与现存内容完全相同的重复 PUT 不改 `updated_at_ms`。
    /// 空列表合法（写入后就是「已配置」）。不提供删除接口（设计 §8 第 1 条）。
    pub fn put_policy(
        &self,
        tenant_id: &str,
        policy: &EgressPolicy,
        now_ms: i64,
    ) -> Result<StoredPolicy, PrivacyStoreError> {
        let mut destinations = policy.allowed_destinations.clone();
        for id in &destinations {
            if !is_valid_destination(id) {
                return Err(PrivacyStoreError::InvalidField("allowed_destinations"));
            }
        }
        destinations.sort();
        destinations.dedup();
        let normalized = EgressPolicy {
            egress_mode: policy.egress_mode,
            allowed_destinations: destinations,
        };
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = read_policy(&tx, tenant_id)?
            && existing.policy == normalized
        {
            // 内容完全相同：不动 updated_at_ms。
            tx.commit()?;
            return Ok(existing);
        }
        let destinations_json = serde_json::to_string(&normalized.allowed_destinations)?;
        tx.execute(
            "INSERT INTO privacy_policies (tenant_id, egress_mode, allowed_destinations, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(tenant_id) DO UPDATE SET egress_mode = excluded.egress_mode,
                                                  allowed_destinations = excluded.allowed_destinations,
                                                  updated_at_ms = excluded.updated_at_ms",
            params![
                tenant_id,
                normalized.egress_mode.as_str(),
                destinations_json,
                now_ms
            ],
        )?;
        tx.commit()?;
        Ok(StoredPolicy {
            policy: normalized,
            updated_at_ms: now_ms,
        })
    }

    /// 追加一条审计记录，返回自增 id（全库单调递增、不复用）。
    /// `kinds` 的键和 `reason` 只接受 `[a-z0-9_]{1,64}`，不合法就返回错误且错误里不带原值。
    pub fn append_audit(
        &self,
        tenant_id: &str,
        audit: &NewPrivacyAudit,
    ) -> Result<i64, PrivacyStoreError> {
        for key in audit.kinds.keys() {
            if !is_audit_token(key) {
                return Err(PrivacyStoreError::InvalidField("kinds key"));
            }
        }
        if let Some(reason) = &audit.reason
            && !is_audit_token(reason)
        {
            return Err(PrivacyStoreError::InvalidField("reason"));
        }
        let kinds_json = serde_json::to_string(&audit.kinds)?;
        let conn = self.lock();
        conn.execute(
            "INSERT INTO privacy_audit (tenant_id, ts_ms, request_id, destination, kinds, outcome, reason)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                tenant_id,
                audit.ts_ms,
                audit.request_id,
                audit.destination,
                kinds_json,
                audit.outcome.as_str(),
                audit.reason
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 游标翻页：`id > after`，按 id 升序，严格按租户隔离。
    /// `limit` 的默认值和上限由 HTTP 层管（设计 §8 第 5 条）。
    pub fn list_audit(
        &self,
        tenant_id: &str,
        after: i64,
        limit: u32,
    ) -> Result<Vec<PrivacyAuditRecord>, PrivacyStoreError> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT id, ts_ms, request_id, destination, kinds, outcome, reason
               FROM privacy_audit
              WHERE tenant_id = ?1 AND id > ?2
              ORDER BY id
              LIMIT ?3",
        )?;
        let rows =
            statement.query_map(params![tenant_id, after, i64::from(limit)], read_audit_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(decode_audit_row(row?)?);
        }
        Ok(out)
    }
}

fn read_policy(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<StoredPolicy>, PrivacyStoreError> {
    let row = conn
        .query_row(
            "SELECT egress_mode, allowed_destinations, updated_at_ms
               FROM privacy_policies WHERE tenant_id = ?1",
            params![tenant_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    row.map(|(mode, destinations, updated_at_ms)| {
        decode_policy(&mode, &destinations, updated_at_ms)
    })
    .transpose()
}

fn decode_policy(
    mode: &str,
    destinations: &str,
    updated_at_ms: i64,
) -> Result<StoredPolicy, PrivacyStoreError> {
    let egress_mode =
        EgressMode::parse(mode).ok_or(PrivacyStoreError::Corrupt("unknown egress mode"))?;
    let allowed_destinations: Vec<String> = serde_json::from_str(destinations)
        .map_err(|_| PrivacyStoreError::Corrupt("allowed_destinations is not valid JSON"))?;
    Ok(StoredPolicy {
        policy: EgressPolicy {
            egress_mode,
            allowed_destinations,
        },
        updated_at_ms,
    })
}

type RawAuditRow = (
    i64,
    i64,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
);

fn read_audit_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawAuditRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn decode_audit_row(raw: RawAuditRow) -> Result<PrivacyAuditRecord, PrivacyStoreError> {
    let outcome = PrivacyOutcome::parse(&raw.5)
        .ok_or(PrivacyStoreError::Corrupt("unknown privacy outcome"))?;
    let kinds: BTreeMap<String, u64> = serde_json::from_str(&raw.4)
        .map_err(|_| PrivacyStoreError::Corrupt("kinds is not valid JSON"))?;
    if kinds.keys().any(|key| !is_audit_token(key)) {
        return Err(PrivacyStoreError::Corrupt(
            "kinds key is not audit-token shaped",
        ));
    }
    if let Some(reason) = &raw.6
        && !is_audit_token(reason)
    {
        return Err(PrivacyStoreError::Corrupt(
            "reason is not audit-token shaped",
        ));
    }
    Ok(PrivacyAuditRecord {
        id: raw.0,
        ts_ms: raw.1,
        request_id: raw.2,
        destination: raw.3,
        kinds,
        outcome,
        reason: raw.6,
    })
}

fn run_migrations(conn: &mut Connection) -> Result<(), PrivacyStoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS privacy_schema_migrations (
            version       INTEGER PRIMARY KEY,
            applied_at_ms INTEGER NOT NULL
        )",
    )?;
    let applied: Option<i64> = tx
        .query_row(
            "SELECT version FROM privacy_schema_migrations WHERE version = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if applied.is_none() {
        tx.execute_batch(MIGRATION_0001)?;
        tx.execute(
            "INSERT INTO privacy_schema_migrations (version, applied_at_ms)
             VALUES (1, CAST(strftime('%s','now') AS INTEGER) * 1000)",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}
