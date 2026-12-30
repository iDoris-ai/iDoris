//! `idoris setup omlx`: oMLX 作为 [`crate::setup_engine::SetupEngine`] 的第一个实现。通用流程（采纳、自动探测、托管、
//! 生成并校验组件目录）在 `setup_engine`；这里放 oMLX 专属的内容：候选端口、怎么认出 oMLX（`/v1/models` 的列表加两个
//! 生命周期状态接口）、卡的模板、`~/.omlx/models`、`oMLX.app` 的位置（经 [`OmlxRecipe`]）。
//! The API key is used for probing only and is never persisted or
//! echoed; at serve time it still comes from `IDORIS_OMLX_API_KEY`.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use idoris_contracts::ComponentCard;
use idoris_contracts::load_policy::LoadMode;
use idoris_recommender::catalog::{load_catalog, load_omlx_bindings};
use idoris_recommender::chat_recommendation::{
    RecommendInput, probed_gpu_available_bytes, recommend_chat,
};
use idoris_recommender::local_models::{default_models_dir, scan_local_models};
#[cfg(unix)]
use idoris_upstream::engine::{ListenerPolicy, ListenerVerifier, SystemInspector};
#[cfg(unix)]
use idoris_upstream::omlx::engine::{OMLX_TEAM_ID, OmlxRecipe};
use serde_json::Value;

use crate::cli::{ManagedOptions, SetupOptions, SetupTarget};
#[cfg(unix)]
use crate::setup_engine::recipe_backed;
use crate::setup_engine::{
    Accept, CommitHook, DirLock, FindFailure, FoundExecutable, MANAGED_PORT_RANGE, Probed, Reply,
    SetupEngine, get_json, probe_client, run_setup, try_lock_out_dir, write_added_locked,
};
pub use crate::setup_engine::{SetupError, read_api_key};

const OMLX_CARD: &str = include_str!("../../../config/components/omlx.yaml");
const SUBSCRIPTION_CARD: &str = include_str!("../../../config/components/subscription.yaml");

/// `--auto` 依次探测的 loopback 端口（接口规范 §2.7.8；Agent24 原来在自己代码里探测的同一组）。
pub const AUTO_PORTS: [u16; 3] = [8088, 8000, 8001];

fn not_omlx() -> SetupError {
    SetupError::new("not_omlx", "endpoint 的响应不像 oMLX")
}

async fn get(client: &reqwest::Client, url: &str, key: Option<&str>) -> Result<Reply, SetupError> {
    get_json(client, url, key, "oMLX", Accept::AnySuccess, not_omlx).await
}

/// `lifecycle` 为真时还要求 `/v1/models/status` 与 `/api/status`（oMLX 生命周期适配器用的两个接口）。
async fn probe(base: &str, key: Option<&str>, lifecycle: bool) -> Result<Probed, SetupError> {
    let client = probe_client()?;
    let models_url = format!("{base}/v1/models");
    let denied = |has_key| {
        if has_key {
            SetupError::new("auth_failed", "oMLX 拒绝了提供的 API key")
        } else {
            SetupError::new("auth_required", "oMLX 需要 API key（使用 --api-key-stdin）")
        }
    };
    // Unauthenticated first so `auth` reflects the server, not our key.
    let anon = get(&client, &models_url, None).await?;
    let (first, auth_required) = match (anon, key) {
        (Reply::Denied, None) => return Err(denied(false)),
        (Reply::Denied, Some(key)) => match get(&client, &models_url, Some(key)).await? {
            Reply::Denied => return Err(denied(true)),
            ok => (ok, true),
        },
        (ok, _) => (ok, false),
    };
    let key = key.filter(|_| auth_required);
    let Reply::Ok(listing) = first else {
        unreachable!()
    };
    let ids = listing
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .map(|r| r.get("id").and_then(Value::as_str).map(str::to_string))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(not_omlx)?;
    if lifecycle {
        // The lifecycle adapter needs these two; their absence means this is
        // not an oMLX the on_demand mode can drive.
        for (path, shape) in [("/v1/models/status", "models"), ("/api/status", "")] {
            let ok = match get(&client, &format!("{base}{path}"), key).await? {
                Reply::Denied => return Err(denied(key.is_some())),
                Reply::Ok(v) if shape.is_empty() => v.is_object(),
                Reply::Ok(v) => v.get(shape).is_some_and(Value::is_array),
            };
            if !ok {
                return Err(SetupError::new(
                    "not_omlx",
                    "endpoint 缺少 oMLX 生命周期状态接口",
                ));
            }
        }
    }
    Ok(Probed {
        models: ids,
        auth_required,
    })
}

/// 托管引擎的模型目录要能原样交给 `omlx serve --model-dir`：绝对路径；不含逗号（oMLX 把这个值按逗号拆成多个目录，
/// 路径里的逗号会把一个目录拆成两个，S3 的 `omlx/engine.rs` 记过这一点）。
fn check_model_dir_path(dir: &Path) -> Result<(), SetupError> {
    if !dir.is_absolute() {
        return Err(SetupError::new(
            "validation_failed",
            "oMLX 的模型目录必须是绝对路径",
        ));
    }
    if dir.to_string_lossy().contains(',') {
        return Err(SetupError::new(
            "validation_failed",
            "oMLX 的模型目录路径含逗号：oMLX 会把 --model-dir 按逗号拆成多个目录，托管引擎不能用这个路径",
        ));
    }
    Ok(())
}

/// oMLX 的 `setup`：宿主相关的位置（家目录）与测试要换掉的参数都在实例里。
#[derive(Debug, Clone)]
pub struct OmlxSetup {
    #[cfg(unix)]
    recipe: OmlxRecipe,
    /// `--auto` 带 key 时，向要鉴权的候选端口发 key 之前，校验监听者（同一个用户、oMLX 的签名团队，#619）。
    #[cfg(unix)]
    listener: ListenerVerifier,
    models_dir: Option<PathBuf>,
    #[cfg_attr(not(unix), allow(dead_code))]
    explicit_executable: Option<PathBuf>,
    auto_ports: Vec<u16>,
    managed_ports: RangeInclusive<u16>,
    commit_hook: HookSlot,
}

/// 挂钩是闭包，没有 Debug：这里只告诉有没有设。
#[derive(Clone, Default)]
struct HookSlot(Option<CommitHook>);

impl std::fmt::Debug for HookSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "CommitHook({})",
            if self.0.is_some() { "set" } else { "none" }
        )
    }
}

impl OmlxSetup {
    /// 取 `HOME`：`~/Applications/oMLX.app` 这个发现位置与 `~/.omlx/models`。
    pub fn from_env() -> Self {
        Self::new(std::env::var_os("HOME").map(PathBuf::from))
    }

    /// `home` 为 `None`、为空或不是绝对路径时，没有家目录下的发现位置，也没有模型目录。
    pub fn new(home: Option<PathBuf>) -> Self {
        let home = home.filter(|home| home.is_absolute());
        #[cfg(unix)]
        let recipe = match &home {
            Some(home) => OmlxRecipe::new().with_home(home),
            None => OmlxRecipe::new(),
        };
        Self {
            #[cfg(unix)]
            recipe,
            #[cfg(unix)]
            listener: ListenerVerifier::new(
                std::sync::Arc::new(SystemInspector::new()),
                ListenerPolicy::new(OMLX_TEAM_ID),
            ),
            models_dir: home.as_deref().map(default_models_dir),
            explicit_executable: None,
            auto_ports: AUTO_PORTS.to_vec(),
            managed_ports: MANAGED_PORT_RANGE,
            commit_hook: HookSlot(None),
        }
    }

    /// 测试挂钩：在落盘事务的关键点（[`CommitPhase`](crate::setup_engine::CommitPhase)）被调用。生产路径不设。
    pub fn with_commit_hook(mut self, hook: CommitHook) -> Self {
        self.commit_hook = HookSlot(Some(hook));
        self
    }

    /// 显式给定可执行文件（只看它，不回退；规范 §2.7.8 没有对应的命令行旗标）。
    pub fn with_explicit_executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.explicit_executable = Some(path.into());
        self
    }

    /// 换掉 `--auto` 的候选端口。
    pub fn with_auto_ports(mut self, ports: impl IntoIterator<Item = u16>) -> Self {
        self.auto_ports = ports.into_iter().collect();
        self
    }

    /// 换掉托管缺省端口的候选范围。
    pub fn with_managed_port_range(mut self, range: RangeInclusive<u16>) -> Self {
        self.managed_ports = range;
        self
    }

    /// 换掉离线核对 `--bind` 用的模型目录。
    pub fn with_models_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.models_dir = Some(dir.into());
        self
    }

    /// 换掉端口属主校验器（测试里用可编排的检查器，不依赖本机的 `lsof` 与 `codesign`）。
    #[cfg(unix)]
    pub fn with_listener_verifier(mut self, listener: ListenerVerifier) -> Self {
        self.listener = listener;
        self
    }
}

impl SetupEngine for OmlxSetup {
    fn kind(&self) -> &str {
        "omlx"
    }

    fn display_name(&self) -> &'static str {
        "oMLX"
    }

    fn install_hint(&self) -> &'static str {
        "请先安装 oMLX（把 oMLX.app 放进 /Applications 或 ~/Applications），再重新运行"
    }

    fn key_env(&self) -> &'static str {
        KEY_ENV
    }

    fn commit_hook(&self) -> Option<CommitHook> {
        self.commit_hook.0.clone()
    }

    fn key_note(&self) -> String {
        format!(
            "API key 可选：运行期按顺序取环境变量 {KEY_ENV}、再取 ~/.omlx/settings.json 的 auth.api_key（只发给 loopback 的 oMLX）、都没有就不带鉴权连接；引擎开了鉴权而三处都没有 key，请求会得到 401"
        )
    }

    async fn locate_executable(&self) -> Option<PathBuf> {
        #[cfg(unix)]
        {
            recipe_backed::locate(&self.recipe, self.explicit_executable.as_deref()).await
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    async fn discover_executable(&self) -> Result<FoundExecutable, FindFailure> {
        #[cfg(unix)]
        {
            recipe_backed::discover(&self.recipe, self.explicit_executable.as_deref()).await
        }
        #[cfg(not(unix))]
        {
            Err(FindFailure::Unsupported)
        }
    }

    fn auto_ports(&self) -> &[u16] {
        &self.auto_ports
    }

    fn verify_listener(&self, port: u16) -> impl std::future::Future<Output = bool> + Send {
        #[cfg(unix)]
        {
            let listener = self.listener.clone();
            async move { listener.check(port).await.is_verified() }
        }
        #[cfg(not(unix))]
        {
            let _ = port;
            async { false }
        }
    }

    fn managed_port_range(&self) -> RangeInclusive<u16> {
        self.managed_ports.clone()
    }

    fn managed_models_dir(&self) -> Result<PathBuf, SetupError> {
        let dir = self.models_dir.clone().ok_or_else(|| {
            SetupError::new(
                "validation_failed",
                "无法定位 oMLX 的模型目录（HOME 未设置或不是绝对路径）：托管引擎拉起时要显式传 --model-dir",
            )
        })?;
        check_model_dir_path(&dir)?;
        Ok(dir)
    }

    fn installed_models(&self) -> Option<Vec<String>> {
        let dir = self.models_dir.as_deref()?;
        Some(
            scan_local_models(dir, &[])
                .into_iter()
                .map(|model| model.omlx_id)
                .collect(),
        )
    }

    async fn probe(
        &self,
        endpoint: &str,
        key: Option<&str>,
        lifecycle: bool,
    ) -> Result<Probed, SetupError> {
        probe(endpoint, key, lifecycle).await
    }

    fn card_file(&self) -> &'static str {
        "omlx.yaml"
    }

    fn card_template(&self) -> Result<ComponentCard, SetupError> {
        serde_yaml::from_str(OMLX_CARD)
            .map_err(|e| SetupError::new("validation_failed", format!("生成组件卡失败：{e}")))
    }

    fn static_files(&self) -> &'static [(&'static str, &'static str)] {
        &[("subscription.yaml", SUBSCRIPTION_CARD)]
    }

    fn companion_files(&self) -> &'static [&'static str] {
        &[EMBED_COMPANION_FILE]
    }

    fn companion_roles(&self) -> &'static [&'static str] {
        &[EMBED_ROLE]
    }

    /// 伴生 embedding 卡（接口规范 §2.3、设计稿 §2.8.1）：与主卡同一个 endpoint、同一个引擎，所以按卡识别 oMLX key
    /// 时（`models::is_loopback_omlx`）同样带 key；只声明 `embedding` 能力；resident 加 pinned 加 coexist，
    /// 所以 `/v1/embeddings` 能选到它，而主卡可以继续是 on_demand。不带 `idoris_managed`：引擎的启停只经主卡。
    fn companion_card(
        &self,
        main: &ComponentCard,
        bindings: &[(String, String)],
    ) -> Result<Option<(String, ComponentCard)>, SetupError> {
        use idoris_contracts::common::Capability;
        use idoris_contracts::load_policy::{Admission, Keepalive, LoadMode};

        let mut card = self.card_template()?;
        card.provider.id = EMBED_COMPANION_ID.to_string();
        card.provider.capabilities = vec![Capability::Embedding];
        card.endpoint = main.endpoint.clone();
        if let Some(policy) = card.load_policy.as_mut() {
            policy.mode = LoadMode::Resident;
            policy.keepalive = Keepalive::Pinned { pinned: true };
            policy.admission = Admission::Coexist;
        }
        let models: serde_json::Map<String, Value> = bindings
            .iter()
            .map(|(role, model)| (role.clone(), Value::String(model.clone())))
            .collect();
        let mut extensions = serde_json::Map::new();
        extensions.insert(
            "_degradation".to_string(),
            Value::String(
                "伴生卡只承载 embedding：去掉它或它的 embed 绑定，/v1/embeddings 对它返回 503，其余能力不受影响。"
                    .to_string(),
            ),
        );
        extensions.insert("idoris_role_models".to_string(), Value::Object(models));
        card.extensions = Some(extensions);
        Ok(Some((EMBED_COMPANION_FILE.to_string(), card)))
    }
}

/// 伴生 embedding 卡的 `provider.id`；`setup upstream` 把它列为保留 id。
pub const EMBED_COMPANION_ID: &str = "omlx-embed";
const EMBED_COMPANION_FILE: &str = "omlx-embed.yaml";
const EMBED_ROLE: &str = "embed";

/// Entry point. `api_key` is used only for probing.
pub async fn run(options: &SetupOptions, api_key: Option<&str>) -> Result<Value, SetupError> {
    run_setup(&OmlxSetup::from_env(), options, api_key).await
}

/// 推荐算不出来，或这次没有可用的内存/目录输入。沿用 `GET /v1/recommendation` 失败时的 `reason_code`。
const REASON_RECOMMENDATION_UNAVAILABLE: &str = "recommendation_unavailable";
/// 推荐出了模型，但本机没装。沿用 `setup omlx --bind` 核对未安装模型时的错误码。
const REASON_MODEL_NOT_INSTALLED: &str = "model_not_installed";

/// 常驻服务首次自动配置的结果。失败也不当启动错误：调用方记 [`Self::log`]，按现有组件目录继续。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstOmlxConfig {
    /// 这次调用了 `run_setup`（写成了，或者试过但没写成）。目录里已经有托管卡时为 false。
    pub ran: bool,
    /// `daily` 没绑上时的原因码。绑上了，或者这次没跑，都是 `None`。
    pub daily_unbound_reason: Option<String>,
    /// 一行启动日志；没有就不必写。
    pub log: Option<String>,
}

/// 常驻服务的首次自动配置（设计文档「首次自动配置」）。
///
/// 组件目录里没有带 `idoris_managed` 的 oMLX 卡时，用托管模式写一张卡到 `components_dir`：
/// `load_mode` 为 `on_demand`，不探测、不连接引擎，也不下载模型。`daily` 只在
/// [`recommend_chat`] 的结果 `installed == true` 时绑定（预算传 `None`）；`deep` 不绑。
/// 目录里已经有托管卡则什么都不写。
pub async fn configure_managed_omlx_if_absent(
    engine: &OmlxSetup,
    components_dir: &Path,
    catalog_path: Option<&Path>,
    ram_bytes: Option<u64>,
) -> FirstOmlxConfig {
    if directory_has_managed_omlx(components_dir) {
        return FirstOmlxConfig {
            ran: false,
            daily_unbound_reason: None,
            log: None,
        };
    }
    // 托管 setup 在非空目录上带 `force`，会替换下面这些固定文件名。目录里已经有其中任何一个（没有托管卡，
    // 所以它是用户自己的卡，或者导入来的旧卡）就整个不写，留给用户自己决定，不覆盖。
    if let Some(existing) = replaceable_files(engine)
        .into_iter()
        .find(|name| components_dir.join(name).exists())
    {
        return FirstOmlxConfig {
            ran: false,
            daily_unbound_reason: Some(UNMANAGED_CARDS_PRESENT.to_string()),
            log: Some(format!(
                "组件目录里已有非托管的 {existing}，首次配置不写托管卡、不覆盖它；按现有组件目录继续启动"
            )),
        };
    }
    let choice = daily_binding(engine, catalog_path, ram_bytes);
    let bindings = match &choice {
        DailyChoice::Bind(model_id) => vec![("daily".to_string(), model_id.clone())],
        DailyChoice::Skip(_) => Vec::new(),
    };
    let force = std::fs::read_dir(components_dir)
        .ok()
        .is_some_and(|mut entries| entries.next().is_some());
    let options = SetupOptions {
        target: SetupTarget::Managed(ManagedOptions::default()),
        out_dir: components_dir.to_path_buf(),
        bindings,
        load_mode: LoadMode::OnDemand,
        api_key_stdin: false,
        force,
    };
    match run_setup(engine, &options, None).await {
        Ok(_) => {
            let (daily_unbound_reason, log) = match choice {
                DailyChoice::Bind(model_id) => {
                    (None, format!("首次配置已写好托管卡，daily 绑定 {model_id}"))
                }
                DailyChoice::Skip(reason) => (
                    Some(reason.clone()),
                    format!("首次配置已写好托管卡，daily 未绑定：{reason}"),
                ),
            };
            FirstOmlxConfig {
                ran: true,
                daily_unbound_reason,
                log: Some(log),
            }
        }
        Err(error) => FirstOmlxConfig {
            ran: true,
            daily_unbound_reason: Some(error.code.to_string()),
            log: Some(format!(
                "首次配置没有写成（{}）：{}；按现有组件目录继续启动",
                error.code, error.message
            )),
        },
    }
}

/// 自动绑定 `embed` 时只认这一个模型：Agent24 的向量库按它建，换成别的嵌入模型已有的向量就对不上了。
pub const EMBED_MODEL: &str = "bge-m3-mlx-fp16";

/// 常驻服务每次启动、首次自动配置之后调用：给托管 oMLX 主卡补上 `embed` 的伴生卡，绑定 [`EMBED_MODEL`]。
///
/// 只在组件目录里有 iDoris 托管的 oMLX 卡（挑法与启动时的 `plan_upstreams` 相同）、没有任何卡绑定 `embed`、
/// 伴生卡文件不存在、模型已装好时才写，而且只新增伴生卡这一个文件；endpoint 取现有主卡的。
/// 判断和写入在同一把目录锁里；锁正被别的 `idoris setup` 拿着就不等，这次跳过，下次启动再补。
/// 不下载模型，不连引擎。返回一行启动日志；没有什么要做就是 `None`。失败也只有日志，不影响启动。
pub fn bind_embed_if_absent(engine: &OmlxSetup, components_dir: &Path) -> Option<String> {
    if !components_dir.is_dir() {
        return None;
    }
    let Some(lock) = try_lock_out_dir(components_dir) else {
        return Some("组件目录正被占用，这次不检查 embed 的自动绑定，下次启动再试".to_string());
    };
    let cards = crate::components::load_components(components_dir, false).ok()?;
    let main_id = crate::readiness::plan_upstreams(&cards)
        .ok()?
        .into_iter()
        .find(|plan| plan.identity.managed && plan.identity.engine_kind == "omlx")?
        .id;
    let main = cards.iter().find(|card| card.provider.id == main_id)?;
    let bound = cards.iter().any(|card| {
        crate::dispatch::role_models(card).is_ok_and(|models| models.contains_key(EMBED_ROLE))
    });
    // `symlink_metadata`：断掉的符号链接也算文件已经在。
    if bound || std::fs::symlink_metadata(components_dir.join(EMBED_COMPANION_FILE)).is_ok() {
        return None;
    }
    if !engine
        .installed_models()?
        .iter()
        .any(|model| model == EMBED_MODEL)
    {
        return None;
    }
    Some(
        match write_embed_companion(engine, components_dir, main, &lock) {
            Ok(()) => format!("已自动绑定 embed：{EMBED_MODEL}（新增 {EMBED_COMPANION_FILE}）"),
            Err(error) => format!(
                "自动绑定 embed 没有写成（{}）：{}；按现有组件目录继续启动",
                error.code, error.message
            ),
        },
    )
}

fn write_embed_companion(
    engine: &OmlxSetup,
    components_dir: &Path,
    main: &ComponentCard,
    lock: &DirLock,
) -> Result<(), SetupError> {
    let bindings = [(EMBED_ROLE.to_string(), EMBED_MODEL.to_string())];
    let Some((file, card)) = engine.companion_card(main, &bindings)? else {
        return Ok(());
    };
    let yaml = serde_yaml::to_string(&card)
        .map_err(|e| SetupError::new("validation_failed", format!("生成组件卡失败：{e}")))?;
    write_added_locked(components_dir, false, &file, &yaml, &card, None, lock).map(|_| ())
}

/// 目录里已有托管 setup 会替换的同名文件，首次配置没有写（`/health.daily_unbound_reason`）。
pub const UNMANAGED_CARDS_PRESENT: &str = "unmanaged_cards_present";

/// 托管 setup 带 `force` 时会替换或删除的文件名：卡、固定文件、伴生卡。
fn replaceable_files(engine: &OmlxSetup) -> Vec<&str> {
    let mut names = vec![engine.card_file()];
    names.extend(engine.static_files().iter().map(|(name, _)| *name));
    names.extend(engine.companion_files().iter().copied());
    names
}

enum DailyChoice {
    Bind(String),
    Skip(String),
}

fn daily_binding(
    engine: &OmlxSetup,
    catalog_path: Option<&Path>,
    ram_bytes: Option<u64>,
) -> DailyChoice {
    let (Some(catalog_path), Some(ram_bytes)) = (catalog_path, ram_bytes) else {
        return DailyChoice::Skip(REASON_RECOMMENDATION_UNAVAILABLE.to_string());
    };
    let models_dir = match engine.managed_models_dir() {
        Ok(dir) => dir,
        Err(_) => return DailyChoice::Skip(REASON_RECOMMENDATION_UNAVAILABLE.to_string()),
    };
    let catalog = match load_catalog(catalog_path) {
        Ok(catalog) => catalog,
        Err(_) => return DailyChoice::Skip(REASON_RECOMMENDATION_UNAVAILABLE.to_string()),
    };
    let bindings = match load_omlx_bindings(catalog_path) {
        Ok(bindings) => bindings,
        Err(_) => return DailyChoice::Skip(REASON_RECOMMENDATION_UNAVAILABLE.to_string()),
    };
    let installed = scan_local_models(&models_dir, &bindings);
    let recommendation = match recommend_chat(&RecommendInput {
        ram_bytes,
        allocated_budget_bytes: None,
        gpu_available_bytes: probed_gpu_available_bytes(ram_bytes),
        installed: &installed,
        catalog: &catalog,
        bindings: &bindings,
    }) {
        Ok(recommendation) => recommendation,
        Err(_) => return DailyChoice::Skip(REASON_RECOMMENDATION_UNAVAILABLE.to_string()),
    };
    match (recommendation.model_id, recommendation.installed) {
        (Some(model_id), true) => DailyChoice::Bind(model_id),
        (Some(_), false) => DailyChoice::Skip(REASON_MODEL_NOT_INSTALLED.to_string()),
        (None, _) => DailyChoice::Skip(recommendation.reason),
    }
}

/// 目录里有一张加载得了、且声明由 iDoris 托管的 oMLX 卡。目录不存在、读不了、或没有任何托管 oMLX 卡都是 false。
fn directory_has_managed_omlx(dir: &Path) -> bool {
    let Ok(cards) = crate::components::load_components(dir, false) else {
        return false;
    };
    cards.iter().any(|card| {
        crate::engine_kind::engine_identity(card)
            .is_ok_and(|identity| identity.managed && identity.engine_kind == "omlx")
    })
}

pub const KEY_ENV: &str = idoris_upstream::omlx::OMLX_API_KEY_ENV;

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use idoris_upstream::engine::EngineRecipe;

    const USER_APP: &str = "Applications/oMLX.app/Contents/MacOS/omlx-cli";

    /// 家目录传到了配方上：`~/Applications/oMLX.app` 是发现位置之一（规范 §2.7.6 的发现顺序（3））。
    /// 系统级的 `/Applications/oMLX.app` 在这台机器上有没有不影响这里：断言的是配方的计划，不是磁盘上的结果。
    #[test]
    fn the_home_directory_reaches_the_recipe_and_the_models_dir() {
        let home = PathBuf::from("/Users/someone");
        let setup = OmlxSetup::new(Some(home.clone()));
        let apps = setup.recipe.discovery_plan().app_executables;
        assert!(apps.contains(&home.join(USER_APP)), "{apps:?}");
        assert_eq!(setup.models_dir, Some(home.join(".omlx/models")));
    }

    /// 没有家目录（缺失或不是绝对路径）就没有家目录下的发现位置，也没有模型目录：不回退到相对路径。
    #[test]
    fn a_missing_or_relative_home_means_no_user_level_locations() {
        for home in [
            None,
            Some(PathBuf::from("relative/home")),
            Some(PathBuf::new()),
        ] {
            let setup = OmlxSetup::new(home.clone());
            let apps = setup.recipe.discovery_plan().app_executables;
            assert_eq!(apps.len(), 1, "{home:?}: {apps:?}");
            assert!(setup.models_dir.is_none(), "{home:?}");
        }
    }

    fn install(home: &Path, id: &str) {
        let dir = home.join(".omlx/models").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), "{}").unwrap();
        std::fs::write(dir.join("model.safetensors"), b"w").unwrap();
    }

    /// 托管引擎的模型目录是运行用户的 `~/.omlx/models`（规范 §2.7.6），离线核对 `--bind` 读的是同一个目录：
    /// 两处一起换，核对读的就是托管引擎拿到的那个。
    #[test]
    fn the_managed_model_dir_is_the_users_dot_omlx_models_and_the_offline_check_reads_the_same_one()
    {
        let home = tempfile::tempdir().unwrap();
        install(home.path(), "m1");
        let setup = OmlxSetup::new(Some(home.path().to_path_buf()));
        assert_eq!(
            setup.managed_models_dir().unwrap(),
            home.path().join(".omlx/models")
        );
        assert_eq!(setup.installed_models().unwrap(), ["m1"]);

        let other = tempfile::tempdir().unwrap();
        let moved = OmlxSetup::new(Some(home.path().to_path_buf())).with_models_dir(other.path());
        assert_eq!(moved.managed_models_dir().unwrap(), other.path());
        assert!(moved.installed_models().unwrap().is_empty());
    }

    /// 引擎吃不了的模型目录：取不到、相对路径、路径里有逗号（oMLX 把 `--model-dir` 按逗号拆成多个目录）。
    #[test]
    fn a_model_dir_the_engine_cannot_take_is_refused() {
        for (setup, why) in [
            (OmlxSetup::new(None), "没有家目录"),
            (
                OmlxSetup::new(Some("relative/home".into())),
                "家目录不是绝对路径",
            ),
            (
                OmlxSetup::new(Some("/Users/a,b".into())),
                "家目录路径含逗号",
            ),
            (
                OmlxSetup::new(Some("/Users/a".into())).with_models_dir("/Volumes/m,n/models"),
                "显式给的模型目录含逗号",
            ),
            (
                OmlxSetup::new(Some("/Users/a".into())).with_models_dir("models"),
                "显式给的模型目录是相对路径",
            ),
        ] {
            let error = setup.managed_models_dir().unwrap_err();
            assert_eq!(error.code, "validation_failed", "{why}");
        }
        // 对照：普通的绝对路径。
        assert!(
            OmlxSetup::new(Some("/Users/a".into()))
                .managed_models_dir()
                .is_ok()
        );
    }

    #[test]
    fn the_setup_engine_is_the_reserved_omlx_kind_and_the_specs_candidate_order() {
        let setup = OmlxSetup::new(None);
        assert_eq!(
            setup.kind(),
            idoris_upstream::engine::EngineKind::OMLX.as_str()
        );
        assert_eq!(setup.auto_ports(), [8088, 8000, 8001]);
        assert_eq!(setup.managed_port_range(), 19000..=19999);
    }
}
