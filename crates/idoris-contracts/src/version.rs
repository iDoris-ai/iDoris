/// Contract version reported by `GET /health`'s `contract_version` field
/// (see `docs/interfaces/iDoris-Agent24-边界与接口规范.md` §3.12 / R1 task
/// brief for PR #46). Mirrors `packages/contracts/src/version.ts`'s
/// `CONTRACT_VERSION`. `pnpm check:contract-drift` now checks this constant,
/// the TS constant, and conformance's `/health` expectation together, so a
/// one-sided bump fails in CI.
///
/// `1.0.1` (R2-G): matches the TS side's bump (PR #46 复审后的加法修订 —
/// response-header/error-body detail fixes, no breaking field-semantics
/// change) — `conformance/tests/response-headers.test.ts` locks this exact
/// string, not just "some non-empty version".
///
/// `1.1.0`: additive only. `GET /capabilities` entries gain optional choice
/// fields (`degraded_alternative`, `degraded_alternatives`,
/// `headroom_breach_option`), and `POST /v1/chat/completions` accepts the
/// per-request `X-iDoris-Headroom-Breach: confirmed` header.
///
/// `1.2.0`: additive only (interface spec §2.9). New read-only endpoints
/// `GET /v1/recommendation?role=chat` and `GET /v1/models/local`; every 1.1.x
/// field and behavior is unchanged.
///
/// `1.3.0` (in force since iDoris v0.6.0): additive only (interface spec
/// revision 1.6 §2.11, IDORIS-CORE). `GET /health` gains `phase`, `ready`, `started_at_ms`,
/// `registered` and `upstreams[]` (each with `engine_kind`); `status` stays `"ok"`, every 1.2.x
/// field and behavior is unchanged. It also adds the endpoint `POST /v1/models/warmup` (§2.11.2,
/// IDORIS-CORE slice S8): a body of only `model` and `timeout_ms` that makes a model usable without
/// generating a token; a 200 answers `{model, provider_id, state, already_loaded, load_ms}`, errors
/// reuse the chat envelope, and `504 warmup_timeout` is new. It has no JSON Schema (§2.11.5); its
/// status-code matrix is locked by `crates/idoris-router/tests/warmup.rs`. The launcher-hosting additions of the same revision (the
/// `--launcher-stdin` frame, dynamic ports, the discovery file) are launcher contract (§2.7),
/// not HTTP wire.
///
/// The new `/health` fields were added during IDORIS-CORE development (slice S1 onwards) while the
/// constant still read `1.2.0`; since v0.6.0 this constant — and therefore `/health.contract_version`
/// and the discovery file's `contract_version` — is `1.3.0` (spec §2.11). **Callers should still
/// detect the new fields by whether they are present in the response rather than by comparing the
/// version number**, which keeps them working against pre-release builds of the same revision.
///
/// `1.4.0`: additive only. `POST /v1/chat/completions` with `stream=true` on an
/// on_demand/Supervisor (non-resident) candidate now opens an SSE stream forwarded byte-for-byte
/// from the upstream, terminated by the upstream's `data: [DONE]` (an aborted upstream yields one
/// `data: {"error":{"type":"upstream_stream_aborted",...}}` frame instead); `stream_options` is
/// accepted with it, restricted to `{"include_usage": bool}`. Every 1.3.x field and behavior is
/// unchanged.
///
/// `1.5.0`: additive only (interface spec revision 1.9). `upstreams[].reason` (`/health` and Admin)
/// gains the value `engine_verify_timeout`, paired with `state:"absent"`: the engine's executable is
/// there but its signature check (`codesign --verify` / `-d`) timed out, typically on a busy machine.
/// It is not a final verdict: iDoris re-runs the full discovery about once a minute and the upstream
/// goes `ready` once a check completes. A real signature failure is still `engine_not_found`.
/// Every 1.4.x field and behavior is unchanged.
///
/// `1.6.0`: additive only (D1, iDoris as Agent24's resident service). New Admin write
/// `PUT /admin/api/v1/roles/{daily|deep}` with body `{"model":"<id>"}` switches the managed oMLX
/// card's role binding: the model is loaded first, then the binding shared by the data plane and
/// Admin is switched and written back to the card. 200 is
/// `{"role","model","previous","already_loaded","load_ms"}`; new `reason_code`s
/// `role_switch_in_progress` (409, another switch is running; not queued) and
/// `role_persist_failed` (500, the card could not be written; the binding is restored). Every item
/// of `GET /admin/api/v1/roles` gains `bound_model` (the model id the role resolves to, or `null`).
/// Every 1.5.x field and behavior is unchanged.
///
/// `1.7.0`: additive only (interface spec revision 1.11, §2.15 data protection). New Admin routes
/// `GET`/`PUT /admin/api/v1/privacy/policy` and `GET /admin/api/v1/privacy/audit`; request header
/// `X-iDoris-Destinations`; response headers `x-idoris-privacy-outcome`, `x-idoris-privacy-reason`,
/// `X-iDoris-Redacted` and `x-idoris-request-id`; error code `restore_failed`. Until a policy is
/// written for the first time none of them has any effect. Every 1.6.x field and behavior is unchanged.
pub const CONTRACT_VERSION: &str = "1.7.0";
