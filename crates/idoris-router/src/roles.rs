//! D1 PR-B：改日常/深度模型（`docs/agent/plans/d1-resident-service.md`「改日常/深度模型（PR-B）」）。
//!
//! - **共享绑定**（[`RoleBindings`]）：带 `idoris_managed` 的 oMLX 主卡上 `daily`/`deep` 的模型 id，启动时从卡的
//!   `idoris_role_models` 初始化，数据面与 Admin 共用一份（`Arc`，`AppState` 的克隆共享它）。每个请求选卡之前经
//!   [`RoleBindings::apply`] 叠到卡上，所以选卡、`backend_model_id`、就绪亲和读到的都是同一个此刻的绑定。`embed` 等别的角色、
//!   伴生卡、别的卡都不动。
//! - **`PUT /admin/api/v1/roles/{role}`**（[`switch`]）：校验模型 id 与已安装 → 进程内切换锁（占用时 409
//!   `role_switch_in_progress`，不排队）→ 先用 Supervisor 加载新模型（失败沿用预热的 503/504 映射）→ 切换共享绑定 → 写回卡
//!   （`setup` 的校验后原子写，同一把组件目录锁）；写失败把绑定改回原值，500 `role_persist_failed`。190 秒期限只罩加载，
//!   到点 504，绑定不变；切绑定与写盘不受期限取消。不在这条路径上卸载旧模型：旧模型上的在途请求已经解析出旧 id，旧模型之后由既有的 TTL/驱逐离开。

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use idoris_backend::BackendError;
use idoris_contracts::ComponentCard;
use serde_json::{Value, json};

use crate::{AppState, dispatch, error_envelope_with_reason, headroom_breach_confirmed, warmup};

/// 能经 `PUT /admin/api/v1/roles/{role}` 切换的角色。
pub const SWITCHABLE_ROLES: [&str; 2] = ["daily", "deep"];

/// 一次切换的服务端总期限（客户端超时设 200 秒）。
pub const SWITCH_DEADLINE: Duration = Duration::from_secs(190);

const ROLE_MODELS_EXTENSION: &str = "idoris_role_models";

/// 本机已安装的 oMLX 模型 id；`None` 是找不到模型目录（同 `setup` 的离线核对）。
type InstalledModels = Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync>;

/// 托管 oMLX 主卡的 `daily`/`deep` 绑定，数据面与 Admin 共用。克隆共享同一份。
#[derive(Clone)]
pub struct RoleBindings(Arc<Inner>);

struct Inner {
    /// 托管 oMLX 主卡的 `provider.id`；没有这样的卡时是 `None`，绑定为空，[`RoleBindings::apply`] 不改任何卡。
    provider_id: Option<String>,
    /// 只含 [`SWITCHABLE_ROLES`] 里的角色。
    models: RwLock<BTreeMap<String, String>>,
    /// 进程内切换锁：同一时刻只有一次切换，第二个 `try_lock` 失败即 409。
    switching: tokio::sync::Mutex<()>,
    /// 卡所在的组件目录；写回卡用。
    components_dir: Option<PathBuf>,
    installed: InstalledModels,
}

impl Default for RoleBindings {
    fn default() -> Self {
        Self::new(&[], None)
    }
}

impl std::fmt::Debug for RoleBindings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoleBindings")
            .field("provider_id", &self.0.provider_id)
            .field("models", &self.snapshot())
            .field("components_dir", &self.0.components_dir)
            .finish()
    }
}

/// 带 `idoris_managed` 的 oMLX 卡（引擎种类解析失败的卡在启动时就被拒了，这里只是不认它）。
pub(crate) fn is_managed_omlx(card: &ComponentCard) -> bool {
    crate::engine_kind::engine_identity(card)
        .is_ok_and(|identity| identity.managed && identity.engine_kind == "omlx")
}

impl RoleBindings {
    /// 从启动时读到的卡初始化：取第一张托管 oMLX 卡，绑定取它 `idoris_role_models` 里的 `daily`/`deep`。已安装模型按
    /// `HOME` 下的 oMLX 模型目录核对（与 `setup omlx` 同一个来源）。
    pub fn new(cards: &[ComponentCard], components_dir: Option<PathBuf>) -> Self {
        Self::with_installed_models(cards, components_dir, || {
            use crate::setup_engine::SetupEngine;
            crate::setup_omlx::OmlxSetup::from_env().installed_models()
        })
    }

    /// [`Self::new`]，已安装模型的来源换成 `installed`（测试用）。
    pub fn with_installed_models(
        cards: &[ComponentCard],
        components_dir: Option<PathBuf>,
        installed: impl Fn() -> Option<Vec<String>> + Send + Sync + 'static,
    ) -> Self {
        let managed = cards.iter().find(|card| is_managed_omlx(card));
        let models = managed
            .and_then(|card| dispatch::role_models(card).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|(role, _)| SWITCHABLE_ROLES.contains(&role.as_str()))
            .collect();
        Self(Arc::new(Inner {
            provider_id: managed.map(|card| card.provider.id.clone()),
            models: RwLock::new(models),
            switching: tokio::sync::Mutex::new(()),
            components_dir,
            installed: Arc::new(installed),
        }))
    }

    /// 托管 oMLX 主卡的 `provider.id`。
    pub fn provider_id(&self) -> Option<&str> {
        self.0.provider_id.as_deref()
    }

    /// 此刻的绑定（只含 `daily`/`deep`）。
    pub fn snapshot(&self) -> BTreeMap<String, String> {
        self.0
            .models
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `role` 此刻绑定的模型 id。
    pub fn bound(&self, role: &str) -> Option<String> {
        self.0
            .models
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(role)
            .cloned()
    }

    fn set(&self, role: &str, model: Option<String>) {
        let mut models = self
            .0
            .models
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        match model {
            Some(model) => models.insert(role.to_string(), model),
            None => models.remove(role),
        };
    }

    /// 把此刻的绑定叠到卡上：托管 oMLX 主卡的 `idoris_role_models` 里，`daily`/`deep` 换成共享绑定（没绑的去掉），别的角色
    /// 原样；结果为空表时去掉这个键（没有角色资格，同卡上不写这个字段）。别的卡原样。与卡里一致时不复制。
    pub(crate) fn apply<'a>(&self, cards: &'a [ComponentCard]) -> Cow<'a, [ComponentCard]> {
        let Some(provider_id) = self.provider_id() else {
            return Cow::Borrowed(cards);
        };
        let Some(index) = cards
            .iter()
            .position(|card| card.provider.id == provider_id)
        else {
            return Cow::Borrowed(cards);
        };
        let bound = self.snapshot();
        let Ok(mut models) = dispatch::role_models(&cards[index]) else {
            return Cow::Borrowed(cards);
        };
        let current: BTreeMap<String, String> = models
            .iter()
            .filter(|(role, _)| SWITCHABLE_ROLES.contains(&role.as_str()))
            .map(|(role, model)| (role.clone(), model.clone()))
            .collect();
        if current == bound {
            return Cow::Borrowed(cards);
        }
        models.retain(|role, _| !SWITCHABLE_ROLES.contains(&role.as_str()));
        models.extend(bound);
        let mut owned = cards.to_vec();
        let extensions = owned[index].extensions.get_or_insert_with(Default::default);
        if models.is_empty() {
            extensions.remove(ROLE_MODELS_EXTENSION);
        } else {
            extensions.insert(ROLE_MODELS_EXTENSION.to_string(), json!(models));
        }
        Cow::Owned(owned)
    }
}

/// 切换成功后发布、写盘失败或超时时撤回：持有期间（`armed`）被 drop 就把绑定改回原值。
struct Revert<'a> {
    bindings: &'a RoleBindings,
    role: &'a str,
    previous: Option<String>,
    armed: bool,
}

impl Drop for Revert<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.bindings.set(self.role, self.previous.take());
        }
    }
}

/// 请求体：只接受 `{"model":"<id>"}`。不对时给出 400 `unsupported_field` 的 `reason_code` 与说明。
fn parse_model(body: &Bytes) -> Result<String, (&'static str, &'static str)> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(body) else {
        return Err((
            "unsupported_model",
            "request body must be a JSON object {\"model\":\"<oMLX model id>\"}",
        ));
    };
    if object.keys().any(|key| key != "model") {
        return Err((
            "unsupported_parameter",
            "PUT /admin/api/v1/roles/{role} accepts only the field model",
        ));
    }
    match object.get("model") {
        Some(Value::String(model)) if dispatch::is_valid_bound_model_id(model) => Ok(model.clone()),
        _ => Err((
            "unsupported_model",
            "model is required: a concrete oMLX model id (not empty, no surrounding whitespace or control characters, not an idoris/<role> alias)",
        )),
    }
}

/// `PUT /admin/api/v1/roles/{role}`。
pub(crate) async fn switch(
    state: &AppState,
    role: &str,
    headers: &HeaderMap,
    body: &Bytes,
) -> Response {
    let Some(role) = SWITCHABLE_ROLES.iter().copied().find(|r| *r == role) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let model = match parse_model(body) {
        Ok(model) => model,
        Err((reason_code, remediation)) => {
            return error_envelope_with_reason(
                StatusCode::BAD_REQUEST,
                "unsupported_field",
                reason_code,
                remediation,
            );
        }
    };
    let bindings = &state.role_bindings;
    let Ok(_switching) = bindings.0.switching.try_lock() else {
        return error_envelope_with_reason(
            StatusCode::CONFLICT,
            "role_switch_in_progress",
            "role_switch_in_progress",
            "another role switch is in progress; retry after it finishes",
        );
    };
    let installed = (bindings.0.installed)();
    if !installed.is_some_and(|installed| installed.contains(&model)) {
        return error_envelope_with_reason(
            StatusCode::BAD_REQUEST,
            "model_not_installed",
            "model_not_installed",
            "the model is not installed in the local oMLX models directory",
        );
    }
    let card = bindings
        .provider_id()
        .and_then(|id| state.cards.iter().find(|card| card.provider.id == id));
    let Some(card) = card else {
        return crate::backend_error_body(&BackendError::supervisor_unavailable());
    };
    switch_inner(state, card, role, &model, headers).await
}

async fn switch_inner(
    state: &AppState,
    card: &ComponentCard,
    role: &str,
    model: &str,
    headers: &HeaderMap,
) -> Response {
    let bindings = &state.role_bindings;
    let provider_id = card.provider.id.as_str();
    let Some(bound) = state
        .runtimes
        .get(provider_id)
        .filter(|bound| bound.matches(card))
    else {
        return warmup::backend_failure_body(&BackendError::supervisor_unavailable());
    };
    let load_started = Instant::now();
    // 190 秒期限只罩加载这一段：到点 504，绑定还没动。切绑定与写盘在期限之外，不会被取消到一半
    // （否则内存改回旧值、卡上却已写成新值）；写盘只等组件目录锁，正常是毫秒级。
    let load = async {
        let already_loaded = bound.is_ready(model).await.unwrap_or(false);
        dispatch::ensure_loaded(
            bound,
            provider_id,
            model,
            card.load_policy
                .unwrap_or_else(dispatch::default_load_policy),
            headroom_breach_confirmed(headers),
        )
        .await
        .map(|()| already_loaded)
    };
    let already_loaded = match tokio::time::timeout(SWITCH_DEADLINE, load).await {
        Ok(Ok(already_loaded)) => already_loaded,
        Ok(Err(failure)) => return warmup::backend_failure_body(&failure.into_backend()),
        // Supervisor 的加载任务与请求无关，照常跑完。
        Err(_) => return warmup::timeout_body(load_started.elapsed()),
    };
    let load_ms = u64::try_from(load_started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let previous = bindings.bound(role);
    bindings.set(role, Some(model.to_string()));
    let mut revert = Revert {
        bindings,
        role,
        previous: previous.clone(),
        armed: true,
    };
    let snapshot = bindings.snapshot();
    let dir = bindings.0.components_dir.clone();
    let id = provider_id.to_string();
    let persisted =
        tokio::task::spawn_blocking(move || persist(dir.as_deref(), &id, &snapshot)).await;
    match persisted {
        Ok(Ok(())) => revert.armed = false,
        Ok(Err(message)) => {
            log_line(&format!(
                "idoris: 角色 {role} 的绑定写回组件卡失败，绑定已改回原值：{message}"
            ));
            return role_persist_failed(message);
        }
        Err(error) => {
            log_line(&format!(
                "idoris: 角色 {role} 的绑定写回组件卡失败，绑定已改回原值：{error}"
            ));
            return role_persist_failed(error.to_string());
        }
    }
    drop(revert);
    log_line(&format!(
        "idoris: 角色 {role} 的绑定已切换：{} → {model}（加载 {load_ms} ms）",
        previous.as_deref().unwrap_or("无")
    ));
    (
        StatusCode::OK,
        Json(json!({
            "role": role,
            "model": model,
            "previous": previous,
            "already_loaded": already_loaded,
            "load_ms": load_ms,
        })),
    )
        .into_response()
}

/// 写 stderr；写不出去就算了（同 `register::stderr_log`）。
fn log_line(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn role_persist_failed(message: String) -> Response {
    // 原始错误可能带本机路径：只写日志，不回给客户端。
    log_line(&format!("角色绑定写回组件卡失败，绑定保持原值：{message}"));
    error_envelope_with_reason(
        StatusCode::INTERNAL_SERVER_ERROR,
        "role_persist_failed",
        "role_persist_failed",
        "the component card could not be written; the role binding is unchanged".to_string(),
    )
}

/// 把 `bound`（`daily`/`deep`）写回组件目录里 `provider.id == provider_id` 的那张卡的 `extensions.idoris_role_models`，
/// 卡的其余内容原样。落盘走 `setup` 的 [`crate::setup_engine::write_validated`]（暂存、过加载器校验、原子替换，组件目录的
/// 独占锁）。
fn persist(
    dir: Option<&Path>,
    provider_id: &str,
    bound: &BTreeMap<String, String>,
) -> Result<(), String> {
    let dir = dir.ok_or("no components directory")?;
    let (name, mut doc) = find_card_file(dir, provider_id)?;
    let root = doc
        .as_mapping_mut()
        .ok_or("the component card is not a YAML mapping")?;
    let extensions = root
        .entry("extensions".into())
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    if extensions.is_null() {
        *extensions = serde_yaml::Value::Mapping(Default::default());
    }
    let extensions = extensions
        .as_mapping_mut()
        .ok_or("extensions is not a YAML mapping")?;
    let mut models: BTreeMap<String, String> = match extensions.get(ROLE_MODELS_EXTENSION) {
        Some(value) => serde_yaml::from_value(value.clone()).map_err(|e| e.to_string())?,
        None => BTreeMap::new(),
    };
    models.retain(|role, _| !SWITCHABLE_ROLES.contains(&role.as_str()));
    models.extend(
        bound
            .iter()
            .map(|(role, model)| (role.clone(), model.clone())),
    );
    if models.is_empty() {
        extensions.remove(ROLE_MODELS_EXTENSION);
    } else {
        extensions.insert(
            ROLE_MODELS_EXTENSION.into(),
            serde_yaml::to_value(&models).map_err(|e| e.to_string())?,
        );
    }
    let text = serde_yaml::to_string(&doc).map_err(|e| e.to_string())?;
    crate::setup_engine::write_validated(dir, true, &[(name.as_str(), text.as_str())])
        .map(|_| ())
        .map_err(|error| format!("{}: {}", error.code, error.message))
}

/// 组件目录里 `provider.id == provider_id` 的卡文件：文件名与解析出的 YAML。
fn find_card_file(dir: &Path, provider_id: &str) -> Result<(String, serde_yaml::Value), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if !crate::components::is_card_file(&path) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
            continue;
        };
        let id = doc
            .get("provider")
            .and_then(|provider| provider.get("id"))
            .and_then(serde_yaml::Value::as_str);
        if id == Some(provider_id)
            && let Some(name) = path.file_name().and_then(|name| name.to_str())
        {
            return Ok((name.to_string(), doc));
        }
    }
    Err(format!(
        "no component card for provider {provider_id} in the components directory"
    ))
}
