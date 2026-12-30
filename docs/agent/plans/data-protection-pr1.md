# 数据保护 PR-1 开工交接（2026-12-30）

设计唯一来源：`docs/design/data-protection.md` v1.0（已定稿，jason、Agent24 均已确认）。本文只记开工状态和代码位置，规则以设计文档为准。

## 状态
- 分支 `feat/data-protection-1`，worktree `/Users/jason/Dev/auraai/iDoris-wt-dp1`。
- 设计 §9 的 PR-1 已写完：选路、策略与审计存储、管理接口、脱敏引擎、请求路径接入（`crates/idoris-router/src/egress/`）、提示词缓存核实。L1（PR-2）、预览和管理页面（PR-3）不在本次。
- 启动时没有 L1 扫描器（`AppState.semantic_scanner` 为 `None`），写过策略后不会有任何请求外发。

## 留给 PR-2
- 外发总开关只在请求进来时读一次。L1 会让判定变慢，接上之后要在 L1 返回后再读一次。
- Codex 第三轮评审留下的小问题，L1 上线前都碰不到或只影响审计措辞：
  - 工具参数里带 OpenAI `input_audio` 这类音频内容，认不出是附件；
  - 外部模型写出没有括号、表里也没有的占位符（表里只有 `[PERSON_1]`，它写 `PERSON_2`）不报错；
  - 同一请求 ID 并发、上游又连不上时，等结果的那个仍记成外发；
  - 读策略的那一刻调用方挂断，不会有审计；
  - provider id 含非 ASCII 字符时策略存得下，但请求头带不过来，等于永远不允许。
- L0 漏检（v0.8.0 就有）：小写车牌 `京a12345`、`\uXXXX` 和 `&#NN;` 写法的号码、中间夹换行或 NUL 的号码。

## 约束
- 从没写过策略（`configured: false`）时，行为必须和 v0.8.0 完全相同。
- PR-1 没有 L1。策略写过之后，凡是需要外发的请求，在 L1 上线前一律按 `semantic_check_unavailable` 改本机，不能跳过 L1 外发。测试用注入的假 L1 走通脱敏、外发、回填。
- 接口有变动要先通知 Agent24 会话。
- 只做设计里写的，不追加防护层。

## 开工时的代码位置（v0.8.0，已改）
- `crates/idoris-policy/src/inspect/mod.rs` `decide_action`：S3 一律拦、S2 才脱敏，要改成按 §4 的类别判定。
- `crates/idoris-policy/src/inspect/redact.rs` `finish()`：没用到的占位符会报错；流式会先漏出不带括号的片段（`PERSON 1` 里的 `PERSON`）。
- `crates/idoris-router/src/inspect.rs`：请求体扫描、原因码、总开关。`OPAQUE_MEDIA_KEYS` 按键名判附件，工具参数名叫 `file` 会误判。超过 256K 现在归入 `privacy_tightened_by_content`。
- `crates/idoris-policy/src/pipeline/mod.rs` `pick`：按成本选最低，声明了 `complex` 时免费的本机仍会胜出。
- `crates/idoris-router/src/cloud_tier/`：云端回落拿的是原始请求体。
- `Rejection::http_status`：`local_only_unavailable` 是 503。

## 当时的顺序
1. 引擎四处改动，纯函数，先写测试。
2. 策略存储与 `GET/PUT /admin/api/v1/privacy/policy`。
3. 路由接入：第 3、4 步判断，所有出口共用脱敏后的正文，回填，原因码与响应头。
4. 审计；哨兵串测试确认正文不进日志、轨迹、审计；核实本机引擎的提示词缓存。
