//! See `README.md` in this directory for scope and the TS package this
//! crate corresponds to. R1 staked out the module layout; R2-C (this and
//! follow-up changes) fills in `budget` with a SQLite-backed, atomic
//! reserve/settle budget ledger. `billing` resolves monthly UTC ranges;
//! `store` has an initial record-schema migration; record operations
//! remain future work.

/// Tenant-scoped record store: `TenantStore`, `TenantScopeError`
/// (`packages/tenancy/src/store.ts`). A query without tenant context must
/// error, never silently return the full unscoped table.
pub mod store;

/// SQLite-backed budget ledger (R2-C): atomic two-phase `reserve`/`settle`
/// (plus `release` for failed/fallback calls), scoped to
/// `(tenant, key, provider, model)`, bucketed by billing period. See
/// `budget` module docs for how this relates to
/// `packages/tenancy/src/budget.ts`.
pub mod budget;

/// Monthly usage aggregation with an explicit per-tenant billing timezone
/// (`packages/tenancy/src/billing.ts`, T2.6.1). Month boundaries are always
/// resolved in the tenant's configured `billing_timezone`, never the
/// server's local time or a caller-supplied override.
pub mod billing;

/// Tenant-scoped usage records consumed by monthly billing aggregation.
pub mod usage;

pub mod event_log;
/// Virtual-key secret/hash primitive. Plaintext keys are returned only at
/// issuance; persistence layers store [`virtual_key::VirtualKeyHash`] plus
/// non-secret scope metadata.
pub mod virtual_key;

/// Shared SQLite connection setup for the compute-service forms (S1):
/// `journal_mode=WAL`, an explicit `busy_timeout` and `foreign_keys=ON`,
/// applied only to the organization and cloud forms; personal and legacy
/// tenant deployments keep their connections exactly as they were.
pub mod sqlite_conn;

/// Account storage for the compute service (S1): principals, memberships,
/// payment accounts (the allocation-delegation tree), credentials and
/// allocations, stored as the frozen S0 contract types. Opened only by the
/// organization and cloud forms.
pub mod accounts;

#[cfg(test)]
pub(crate) mod test_support;

/// idoris.ai/api 计算服务 S4：每次请求的每次尝试、转移日志与结算分录（SQLite，只追加），
/// 持久化 S0 契约（`idoris-compute-contracts`）的状态机与结算计划。
pub mod attempts;

/// idoris.ai/api 计算服务 S7：本机云端档的调用记录与对账游标（SQLite，只追加）：本机请求 id 与云端
/// `X-iDoris-Record-Id` 的对应关系，加上云端报告的 token 用量；没有余额、没有额度、没有正文。
/// 只有配置了云端档才会打开，默认不碰数据库文件。
pub mod cloud_tier;

/// 数据保护 PR-1：按租户的外发策略与隐私审计的持久化存储（SQLite）。
/// 没写过策略时 `get_policy` 返回 `None`（请求行为与 v0.8.0 完全相同），库里的坏行返回 `Err`；
/// 审计只记类别计数与原因码，不记原值。HTTP 接口与启动装配不在这里。
pub mod privacy;
