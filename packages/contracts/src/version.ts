/**
 * 契约版本号（不是某个 npm 包的 version，是 iDoris 对外 HTTP 契约的版本，
 * 通过 `GET /health` 的 `contract_version` 字段回报给调用方，供 Agent24 等
 * 接入方在启动时做兼容性校验）。
 *
 * 这是当前**已实现的 wire contract** 版本，不等同于接口规范 Markdown 的
 * 文档修订号；文档可以先描述尚未全部落地的后续能力，服务不能据此提前宣称
 * 已实现更高版本。
 * - v1.0（2026-09-27 定稿）：本契约第一次定稿并进入生产实现（M4 接入前置）。
 * - v1.0.1：PR #46 复审后的加法修订（响应头/错误体细节修正，不改变已发布的
 *   字段语义），规范文档同步升到 v1.0.1。
 * - v1.1.0：加法新增 —— `GET /capabilities` 条目的可选选择字段
 *   （degraded_alternative / degraded_alternatives / headroom_breach_option），
 *   以及 chat/completions 的 `X-iDoris-Headroom-Breach` 请求头（由并行 PR 实现）。
 * - v1.2.0：加法新增 —— 只读端点 `GET /v1/recommendation?role=chat` 与
 *   `GET /v1/models/local`（接口规范 §2.9，由 Rust 实现承载；TS 参考实现不含这两个端点，
 *   版本号只为三处常量保持一致）。1.1.x 的字段和行为不变。
 * - v1.3.0（iDoris v0.6.0 起生效）：加法新增 —— `GET /health` 的 `phase`、`ready`、
 *   `started_at_ms`、`registered`、`upstreams[]`（含 `engine_kind`；接口规范修订 1.6 §2.11.1，
 *   IDORIS-CORE，由 Rust 实现承载；TS 参考实现不含这些字段，同 v1.2.0 的先例）。`status` 仍恒为
 *   `"ok"`，1.2.x 的字段和行为不变。另有端点 `POST /v1/models/warmup`（接口规范 §2.11.2，IDORIS-CORE
 *   切片 S8，由 Rust 实现承载；TS 参考实现不含这个端点，同 v1.2.0 的先例）：请求体只有 `model` 与
 *   `timeout_ms`，让模型进入可用状态而不生成 token；200 应答 `{model, provider_id, state,
 *   already_loaded, load_ms}`，错误沿用聊天的信封，另有 504 `warmup_timeout`。它没有 JSON Schema
 *   （规范 §2.11.5），状态码矩阵由 Rust 集成测试 `crates/idoris-router/tests/warmup.rs` 锁定。
 *   这些新字段在 IDORIS-CORE 开发期间（切片 S1 起）就出现在 Rust 实现的 `/health` 里，当时本常量
 *   仍是 1.2.0；v0.6.0 起本常量（以及 `/health.contract_version`）是 1.3.0（规范 §2.11）。
 *   调用方仍应按字段是否存在判断，不要看版本号，这样对同一修订的预发布构建也成立。
 *
 * 后续演进按同文档 G-5「加法优先、零回归」处理：
 * - 加法新增字段/端点/枚举值 → 升 minor；
 * - 破坏性变更（删字段、改语义、收紧枚举）→ 升 major，并需双方协商同意。
 *
 * - v1.4.0：加法新增 —— on_demand/Supervisor（非 resident）候选的
 *   `POST /v1/chat/completions` 在 `stream=true` 时打开 SSE 流，上游原始字节逐块转发，
 *   以上游的 `data: [DONE]` 结束（上游中止时改发一帧
 *   `data: {"error":{"type":"upstream_stream_aborted",...}}` 后结束）；此时可带
 *   `stream_options`，但只允许 `{"include_usage": bool}`。1.3.x 的字段和行为不变。
 *
 * - v1.5.0：加法新增 —— `upstreams[].reason`（`/health` 与 Admin）多一个取值
 *   `engine_verify_timeout`，与 `state:"absent"` 配对：引擎的可执行文件在，但签名校验
 *   （`codesign --verify` / `-d`）超时了，多见于机器忙时。它不是终局：iDoris 约每 60 秒完整重查一次，
 *   校验跑完就转 `ready`。签名真的不对仍是 `engine_not_found`。1.4.x 的字段和行为不变。
 *
 * - v1.6.0：加法新增（D1，iDoris 作为 Agent24 的常驻服务）—— Admin 新增写接口
 *   `PUT /admin/api/v1/roles/{daily|deep}`，请求体 `{"model":"<id>"}`：先加载新模型，再切换数据面与 Admin
 *   共用的角色绑定并写回托管 oMLX 卡。200 为 `{"role","model","previous","already_loaded","load_ms"}`；
 *   新增 `reason_code`：`role_switch_in_progress`（409，已有切换在进行，不排队）、`role_persist_failed`
 *   （500，写卡失败，绑定已改回原值）。`GET /admin/api/v1/roles` 每项多一个 `bound_model`（角色当前解析到的
 *   模型 id，没有绑定是 `null`）。1.5.x 的字段和行为不变。
 *
 * - v1.7.0：加法新增（接口规范修订 1.11，§2.15 数据保护）—— Admin 新增
 *   `GET`/`PUT /admin/api/v1/privacy/policy`、`GET /admin/api/v1/privacy/audit`；请求头
 *   `X-iDoris-Destinations`；响应头 `x-idoris-privacy-outcome`、`x-idoris-privacy-reason`、
 *   `X-iDoris-Redacted`、`x-idoris-request-id`；错误码 `restore_failed`。第一次写策略之前都不生效。
 *   1.6.x 的字段和行为不变。
 *
 * `pnpm check:contract-drift` 会把本常量、Rust 常量与 conformance 的 health
 * 期望机械比对；任何一侧单独修改都会失败（B1 task39 / FU-21 的常量漂移部分）。
 */
export const CONTRACT_VERSION = "1.7.0";
