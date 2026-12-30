-- 数据保护 PR-1：按租户的外发策略与隐私审计（SQLite）。
-- 设计依据：docs/design/data-protection.md §4（两种模式）与 §8 第 1 条（策略，PUT 幂等、
-- 第一次 PUT 是不可逆的切换点、本期不提供清除接口）、第 5 条（审计，id 单调递增作游标）。
-- 由 `PrivacyStore::open` 在一个 `BEGIN IMMEDIATE` 事务里应用，版本记在
-- `privacy_schema_migrations`（与其它 store 的版本表互不共用）。
--
-- 硬约束：没写过策略时 `get_policy` 返回 None，请求行为与 v0.8.0 完全相同；
-- 库里的行解析不了（未知模式、坏 JSON）时读取返回 Err，绝不能当成 None 或默认值，
-- 否则请求会静悄悄走回旧行为。
--
-- 审计只记「发了什么类型、几个、发到哪、结局与原因码」，不记原值；
-- `kinds` 的键和 `reason` 的形状校验（`[a-z0-9_]{1,64}`）在 Rust 层做，
-- 错误信息里不带原值——这是防止正文误入审计的唯一一道校验。
-- 这里故意没有触发器和 CHECK 约束：校验都在 Rust API 里，坏行由读取时的 Err 兜底。

CREATE TABLE IF NOT EXISTS privacy_policies (
    -- 一个租户一行；没有这一行＝从没写过（get_policy 返回 None）。
    tenant_id            TEXT PRIMARY KEY NOT NULL,
    -- 'block' | 'redact'，线上字符串不可变，只能加不能改。
    egress_mode          TEXT NOT NULL,
    -- JSON 数组（写入前去重、按字典序）。空数组合法＝已配置，但不允许任何外部目的地。
    allowed_destinations TEXT NOT NULL,
    updated_at_ms        INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS privacy_audit (
    -- 全库单调递增、永不复用（AUTOINCREMENT），作翻页游标。
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id   TEXT NOT NULL,
    ts_ms       INTEGER NOT NULL,
    request_id  TEXT NOT NULL,
    destination TEXT,
    -- JSON 对象：内容类别 -> 命中次数。只记类别和计数，不记原值。
    kinds       TEXT NOT NULL,
    -- 'local' | 'redacted' | 'external'，线上字符串不可变。
    outcome     TEXT NOT NULL,
    -- 稳定原因码（见设计 §8 的原因码表），不是自由文本。
    reason      TEXT
) STRICT;

-- 游标翻页：按租户过滤 + id 升序。
CREATE INDEX IF NOT EXISTS privacy_audit_tenant_cursor
    ON privacy_audit (tenant_id, id);
