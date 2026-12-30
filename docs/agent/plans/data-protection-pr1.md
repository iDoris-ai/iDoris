# 数据保护 PR-1 开工交接（2026-12-30）

设计唯一来源：`docs/design/data-protection.md` v1.0（已定稿，jason、Agent24 均已确认）。本文只记开工状态和代码位置，规则以设计文档为准。

## 状态
- v0.8.0 已发布（tag 提交 `274a69b6`）。
- 分支 `feat/data-protection-1`，worktree `/Users/jason/Dev/auraai/iDoris-wt-dp1`。目前只有出口清单的措辞修改和本文，还没有写代码。
- 范围：设计文档 §9 的 PR-1。L1（PR-2）、预览和管理页面（PR-3）不在本次。

## 约束
- 从没写过策略（`configured: false`）时，行为必须和 v0.8.0 完全相同。
- PR-1 没有 L1。策略写过之后，凡是需要外发的请求，在 L1 上线前一律按 `semantic_check_unavailable` 改本机，不能跳过 L1 外发。测试用注入的假 L1 走通脱敏、外发、回填。
- 接口有变动要先通知 Agent24 会话。
- 只做设计里写的，不追加防护层。

## 代码位置（在 v0.8.0 上核实过）
- `crates/idoris-policy/src/inspect/mod.rs` `decide_action`：S3 一律拦、S2 才脱敏，要改成按 §4 的类别判定。
- `crates/idoris-policy/src/inspect/redact.rs` `finish()`：没用到的占位符会报错；流式会先漏出不带括号的片段（`PERSON 1` 里的 `PERSON`）。
- `crates/idoris-router/src/inspect.rs`：请求体扫描、原因码、总开关。`OPAQUE_MEDIA_KEYS` 按键名判附件，工具参数名叫 `file` 会误判。超过 256K 现在归入 `privacy_tightened_by_content`。
- `crates/idoris-policy/src/pipeline/mod.rs` `pick`：按成本选最低，声明了 `complex` 时免费的本机仍会胜出。
- `crates/idoris-router/src/cloud_tier/`：云端回落拿的是原始请求体。
- `Rejection::http_status`：`local_only_unavailable` 是 503。

## 建议顺序
1. 引擎四处改动，纯函数，先写测试。
2. 策略存储与 `GET/PUT /admin/api/v1/privacy/policy`。
3. 路由接入：第 3、4 步判断，所有出口共用脱敏后的正文，回填，原因码与响应头。
4. 审计；哨兵串测试确认正文不进日志、轨迹、审计；核实本机引擎的提示词缓存。
