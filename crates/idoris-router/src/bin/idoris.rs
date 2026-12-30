//! `idoris` — the router binary. Reads `IDORIS_PORT`, loads components from
//! `IDORIS_COMPONENTS_DIR` (`IDORIS_ALLOW_MOCK=1` + compile-time `dev-mock`
//! feature to admit a `provider.id: mock` card), loads + fail-fast-validates
//! the routing policy from `IDORIS_ROUTING_POLICY`, binds
//! `127.0.0.1:<port>`, and serves the `/v1/chat/completions`/`/health`/
//! `/v1/models` app, logging the listening address and the registered
//! component list.
//!
//! R2-G task 1: a real oMLX-shaped card (`form: http_service`,
//! `load_policy.mode` anything other than `Resident` — see
//! `idoris_router::dispatch::is_resident_http_service`'s doc for the split
//! this mirrors) is served via a `Supervisor` wrapping
//! `idoris_upstream::OmlxAdapter`, spawned here at startup
//! ([`spawn_supervisor_for_omlx_card`]). A `LoadMode::Resident`
//! `http_service` card (a plain OpenAI-compatible backend, no model-loading
//! lifecycle) never touches this Supervisor at all — `AppState.proxy`
//! forwards to it directly per-request instead.

use futures_util::StreamExt;
use idoris_router::{
    AppState, BIND_HOST,
    admin::{
        ADMIN_PORT_ENV, AdminBindConfig, AdminSessionToken, SharedAdminToken,
        build_admin_app_with_engines, build_admin_app_with_token,
    },
    auth::VirtualKeyAuthenticator,
    build_app,
    capabilities::{CapabilitiesProvider, LiveCapabilitiesProvider},
    cli,
    cloud::SystemClock,
    cloud::ingress::{
        CloudIngress, IngressConfig, bind::ListenPlan, bind::parse_cloud_bind_host,
        bind::validate_public_bind,
    },
    components, config,
    connection::{ConnectionInfo, ConnectionListener},
    control::{AccountGate, ControlPlane, SystemControlClock},
    discovery, host_facts,
    instance_nonce::InstanceNonce,
    launcher_frame::{self, LauncherConfig},
    lifecycle, parse_port, profile, readiness,
    register::{self, Registration, RegistrationConfig, SelfHeal, StopCause},
    routing_policy,
    runtime::RuntimeRegistry,
    runtime_launch_config,
    startup_form::StartupForm,
    stop::{self, ExitDeadline, StopBudgets, StopLatch, StopPlan, StopSignal, StopVerdict},
    storage,
    subscription::{
        config::SubscriptionConfig,
        runtime::{SubscriptionRuntimeHandle, SubscriptionRuntimeRegistry, authorize_subscription},
    },
    swap::SwapApp,
    write_timeout::{DEFAULT_WRITE_TIMEOUT, WriteTimeoutListener},
};
use std::{
    future::{Future, IntoFuture},
    io::{Read, Write},
    net::IpAddr,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

/// Exit code when another `idoris serve` already holds the database lock.
/// Other failures (including a signal stop whose shutdown exceeds `SHUTDOWN_GRACE`) end with code 1; a stop whose cause is
/// already known to be an `instance_conflict` or an orphan timeout keeps its own exit code (see `stop_report`).
const EXIT_ALREADY_RUNNING: i32 = 3;
/// Upper bound for graceful shutdown after SIGTERM/SIGINT; if in-flight
/// requests or subscriptions do not finish in time a signal stop exits with code 1 (`stop_report` for the other causes).
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

const BIND_HOST_ENV: &str = "IDORIS_BIND_HOST";

/// How long dropping the tokio runtime may wait for blocking tasks after the
/// async work finished. Dropping the runtime drops every task (and with it the
/// `RuntimeRegistry` clones that own local runtime process groups), so
/// children are reaped even when `run` bailed out on a stuck graceful stop.
/// Worst case total stop time is `SHUTDOWN_GRACE` + this bound.
const RUNTIME_DROP_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

fn shutdown_timeout_message() -> String {
    format!("优雅停机超过 {}s，强制退出", SHUTDOWN_GRACE.as_secs())
}

/// Label for a `run` failure: a stuck stop is not a startup failure.
fn serve_failure_label(message: &str) -> &'static str {
    if message == shutdown_timeout_message() {
        "停止失败"
    } else {
        "启动失败"
    }
}

/// 往 stdout 或 stderr 写一行，写不出去就算了。launcher 先走一步、管道的另一头没人读时，`println!`、`eprintln!` 会 panic：
/// 停止路径上退出码就成了 101，不是 0、3、4（launcher 把 3、4 当预期停止，把 101 当崩溃、退避重启）。
fn say(mut out: impl Write, text: &str) {
    let _ = writeln!(out, "{text}");
}

/// 一行停止日志，以及它写到哪里。
#[derive(Debug, PartialEq, Eq)]
enum StopLine {
    Stdout(String),
    Stderr(String),
}

/// 停止收尾要做的事：按顺序写这些行，再以 `result` 结束（`Ok` 是退出码；`Err` 由 `real_main` 打印并以退出码 1 退出）。
#[derive(Debug, PartialEq, Eq)]
struct StopReport {
    lines: Vec<StopLine>,
    result: Result<u8, String>,
}

/// HTTP 排空结束之后怎么收尾（接口规范 §2.7.5）。`cause` 是记下来的停止原因，`served` 是排空的结果：
///
/// - 排空成功：照原因退出（0、3、4），写原因对应的那一行。
/// - 排空失败（超过 `SHUTDOWN_GRACE`，或订阅停不下来），而原因是信号，或没有记下原因（服务自己倒了）：这是「停止失败」，
///   带着错误以退出码 1 退出（§2.7.5 退出码 1），不写原因行。
/// - 排空失败，而原因已经确定是 `instance_conflict`（3）、孤儿超时（4）或自有引擎失效（5）：退出码与原因行都不变，另加一行
///   说明排空失败。不把 3、4、5 变成 1：launcher 把退出码 1 当崩溃退避重启，对 `instance_conflict` 就是让后来者再撞一次冲突；
///   而 3（不要重启）、4（按预期停止，不计入崩溃熔断）、5（计入崩溃熔断，界面显示「模型引擎异常」）正是这几种停止要告诉
///   launcher 的。
fn stop_report(
    cause: Option<StopCause>,
    served: Result<(), String>,
    orphan_timeout_s: u32,
) -> StopReport {
    let drain_failure = match (served, cause) {
        (Err(message), None | Some(StopCause::Signal)) => {
            return StopReport {
                lines: Vec::new(),
                result: Err(message),
            };
        }
        (Err(message), Some(_)) => Some(message),
        (Ok(()), _) => None,
    };
    let cause = cause.unwrap_or(StopCause::Signal);
    let mut lines = vec![match cause {
        StopCause::Signal => StopLine::Stdout("idoris: 已停止".to_string()),
        // 接口规范 §2.10.4：agent24d 已有另一个健康实例，后来者没有候补价值，优雅停止并以退出码 3 退出。
        StopCause::InstanceConflict => StopLine::Stderr(
            "idoris: 登记被 agent24d 以 instance_conflict 拒绝（已有另一个健康实例），已停止"
                .to_string(),
        ),
        // 接口规范 §2.10.8：从「没有已 ack 的登记会话」起超过 `orphan_timeout_s`。
        StopCause::OrphanTimeout => StopLine::Stderr(format!(
            "idoris: 无启动器登记超过 {orphan_timeout_s} 秒，已停止"
        )),
        // 接口规范 §2.7.5：自己拉起的引擎失效，v0.6.0 无法在进程内恢复，优雅停止，由 agent24d 重启走全新的启动门控。
        StopCause::EngineFailed => StopLine::Stderr(
            "idoris: 自己拉起的引擎已失效，无法在进程内恢复，已停止（退出码 5，由启动器重启）"
                .to_string(),
        ),
    }];
    if let Some(message) = drain_failure {
        lines.push(StopLine::Stderr(format!(
            "[idoris] 停止失败：{message}（停止原因已确定，退出码仍为 {}）",
            cause.exit_code()
        )));
    }
    StopReport {
        lines,
        result: Ok(cause.exit_code()),
    }
}

/// 退出结果：锁存的停止原因 `verdict`（`None` = 停止流程没有走到决定这一步，服务自己倒了）加上排空的结果 `served`。
/// 引擎的收尾（[`stop::engines_stop_after_drain`]）、退出码与日志行都从这**一个**结果来。
///
/// - 启动失败（门控创建完整服务体失败）：`Err`，退出码 1，没有原因行；排空也失败时，它的错误并进同一条退出信息。
/// - 预期的停止：[`stop_report`]（排空失败不能盖掉已经确定的 3、4、5）。
fn exit_report(
    verdict: Option<&StopVerdict>,
    served: Result<(), String>,
    orphan_timeout_s: u32,
) -> StopReport {
    match verdict {
        // 排空也失败了就把它的错误并进同一条退出信息，不丢（L2）：启动失败仍是退出码 1，没有原因行。
        Some(StopVerdict::StartupFailed(message)) => StopReport {
            lines: Vec::new(),
            result: Err(match served {
                Ok(()) => message.clone(),
                Err(drain) => format!("{message}（排空也失败了：{drain}）"),
            }),
        },
        Some(StopVerdict::Stop(cause)) => stop_report(Some(*cause), served, orphan_timeout_s),
        None => stop_report(None, served, orphan_timeout_s),
    }
}

fn main() -> std::process::ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            say(
                std::io::stderr(),
                &format!("[idoris] 启动失败：无法创建异步运行时：{error}"),
            );
            return std::process::ExitCode::from(1);
        }
    };
    // 整个进程必须退出的时刻：`run` 走了停止流程就记在这里（总期限从停止原因锁存起算，引擎、登记、发现文件与这最后一段拆运行时共用，H2）。
    let exit = ExitDeadline::default();
    let code = runtime.block_on(real_main(&exit));
    // Not `process::exit`: that skips destructors and would leak local
    // runtime children (own process groups) after a forced stop.
    stop_runtime(runtime, exit.runtime_grace(RUNTIME_DROP_GRACE));
    std::process::ExitCode::from(code)
}

fn stop_runtime(runtime: tokio::runtime::Runtime, grace: std::time::Duration) {
    runtime.shutdown_timeout(grace);
}

/// 一行错误说明写到 stderr，写不出去（launcher 已经走了、管道的另一头关了）就算了：错误路径上 `eprintln!` 会 panic，退出码变成 101，
/// 而不是这里本来要返回的 1（M8）。
fn say_error(text: &str) {
    say(std::io::stderr(), &format!("[idoris] {text}"));
}

async fn real_main(exit: &ExitDeadline) -> u8 {
    let command = match cli::parse_args(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(message) => {
            say_error(&message);
            return 1;
        }
    };
    match command {
        cli::Command::Serve(options) => {
            return serve_exit_code(ServeMode::Legacy(options), exit).await;
        }
        cli::Command::ServeResident(options) => {
            return serve_exit_code(ServeMode::Resident(options), exit).await;
        }
        cli::Command::Admin(cli::AdminCommand::Read(resource, options)) => {
            if let Err(message) = admin_read(resource, options).await {
                say_error(&format!("Admin 操作失败：{message}"));
                return 1;
            }
        }
        cli::Command::SetupOmlx(options) => {
            let outcome = match options.api_key_stdin {
                true => {
                    idoris_router::setup_omlx::read_api_key(&mut std::io::stdin().lock()).map(Some)
                }
                false => Ok(None),
            };
            let outcome = match outcome {
                Ok(key) => idoris_router::setup_omlx::run(&options, key.as_deref()).await,
                Err(error) => Err(error),
            };
            match outcome {
                Ok(report) => println!("{report}"),
                Err(error) => {
                    println!("{}", error.to_json());
                    return 1;
                }
            }
        }
        // 接口规范 §2.7.8：不读 stdin（没有密钥通道）；探测只连 `--endpoint`，那是 loopback。
        cli::Command::SetupUpstream(options) => {
            match idoris_router::setup_upstream::run(&options).await {
                Ok(report) => println!("{report}"),
                Err(error) => {
                    println!("{}", error.to_json());
                    return 1;
                }
            }
        }
        // 接口规范 §2.9：只读本机文件系统，不开数据库、不取实例锁、不连 oMLX、不读任何密钥。
        cli::Command::Recommend(options) => {
            if let Err(message) = run_recommend(options) {
                say_error(&message);
                return 1;
            }
        }
        cli::Command::ModelsLocal => {
            if let Err(message) = run_models_local() {
                say_error(&message);
                return 1;
            }
        }
        cli::Command::Key(command) => {
            if let Err(message) = run_key_command(command) {
                say_error(&message);
                return 1;
            }
        }
        cli::Command::Control(command) => {
            if let Err(message) = run_control_command(command) {
                say_error(&message);
                return 1;
            }
        }
        // Device side of the cloud-account pairing (compute service S7). Reads and writes the device credential
        // file; does not touch Admin state and does not rewrite local data keys. It does resolve the process
        // database path (`cloud_tier::cli::load_from_env`). `unpair` read-only opens the virtual-key file
        // (`VirtualKeyFileProbe`) so a local data key is never sent; it does not create that database or its tables.
        cli::Command::Cloud(command) => match idoris_router::cloud_tier::cli::run(command).await {
            Ok(0) => {}
            Ok(code) => return code,
            Err(message) => {
                say_error(&message);
                return 1;
            }
        },
    }
    0
}

/// `serve` 的退出码：优雅停止 0（信号）、3（agent24d 以 `instance_conflict` 拒绝）、4（孤儿超时）、5（自有引擎失效）；启动或停止失败 1。
async fn serve_exit_code(mode: ServeMode, exit: &ExitDeadline) -> u8 {
    match run(mode, exit).await {
        Ok(code) => code,
        Err(message) => {
            say_error(&format!("{}：{message}", serve_failure_label(&message)));
            1
        }
    }
}

/// Local operator commands of the control plane (compute service S2). Only the organization and cloud
/// forms have an account store, so anything else is refused before the database is touched.
fn run_control_command(command: cli::ControlCommand) -> Result<(), String> {
    let deploy_mode =
        profile::deploy_mode_from_env(std::env::var("IDORIS_DEPLOY_MODE").ok().as_deref());
    let form_raw = match std::env::var(StartupForm::ENV_VAR) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(format!("{} 不是有效的 Unicode", StartupForm::ENV_VAR));
        }
    };
    let startup_form = StartupForm::from_env_value(deploy_mode, form_raw.as_deref())
        .map_err(|err| format!("{} 无效：{err}", StartupForm::ENV_VAR))?;
    let accounts = storage::open_account_store_process(startup_form)?;
    match command {
        cli::ControlCommand::Bootstrap => {
            let mut stdin = std::io::stdin().lock();
            let mut stdout = std::io::stdout().lock();
            idoris_router::control::bootstrap::run(
                &accounts,
                &mut stdin,
                &mut stdout,
                &SystemControlClock,
            )
        }
    }
}

fn run_key_command(command: cli::KeyCommand) -> Result<(), String> {
    let store = storage::open_virtual_key_store_process()?;
    let mut stdout = std::io::stdout().lock();
    match command {
        cli::KeyCommand::Issue => {
            let mut stdin = std::io::stdin().lock();
            idoris_router::key_issue::issue_from_reader(&store, &mut stdin, &mut stdout)
        }
        cli::KeyCommand::List => idoris_router::key_manage::list(&store, &mut stdout),
        cli::KeyCommand::Revoke(key_id) => {
            idoris_router::key_manage::revoke(&store, &key_id, &mut stdout)
        }
    }
}

const ALLOCATED_BUDGET_ENV: &str = "IDORIS_ALLOCATED_BUDGET_BYTES";

/// 推荐 / 本地模型列表的数据源：目录取 `IDORIS_CATALOG`（默认可执行文件旁的 `config/catalog.yaml`），
/// 模型目录取 `$HOME/.omlx/models`。这里不碰数据库、实例锁、oMLX 或任何密钥。
fn local_chat_source(
    allocated_budget_bytes: Option<u64>,
) -> Result<idoris_router::recommendation::LocalChatSource, String> {
    let catalog_path = config::resolve_env("IDORIS_CATALOG", "config/catalog.yaml")?;
    local_chat_source_at(&catalog_path, allocated_budget_bytes)
}

/// [`local_chat_source`]，目录路径由调用方给（serve 已经解析过它；常驻服务形式不读 `IDORIS_CATALOG`）。
fn local_chat_source_at(
    catalog_path: &std::path::Path,
    allocated_budget_bytes: Option<u64>,
) -> Result<idoris_router::recommendation::LocalChatSource, String> {
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .ok_or_else(|| "HOME 未设置，无法定位 ~/.omlx/models".to_string())?;
    idoris_router::recommendation::LocalChatSource::probe(
        catalog_path,
        std::path::Path::new(&home),
        allocated_budget_bytes,
    )
}

fn print_json_line(value: &serde_json::Value) -> Result<(), String> {
    use std::io::Write;
    writeln!(std::io::stdout().lock(), "{value}")
        .map_err(|error| format!("写 stdout 失败：{error}"))
}

fn run_recommend(options: cli::RecommendOptions) -> Result<(), String> {
    if options.role != "chat" {
        return Err("unsupported_role：本版只支持 --role chat".to_string());
    }
    let budget = match options.allocated_budget_bytes {
        Some(bytes) => Some(bytes),
        None => parse_allocated_budget(std::env::var_os(ALLOCATED_BUDGET_ENV).as_deref())?,
    };
    print_json_line(&local_chat_source(budget)?.recommendation_json()?)
}

fn run_models_local() -> Result<(), String> {
    print_json_line(&local_chat_source(None)?.local_models_json()?)
}

fn parse_allocated_budget(raw: Option<&std::ffi::OsStr>) -> Result<Option<u64>, String> {
    raw.map(|value| {
        value
            .to_str()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| format!("{ALLOCATED_BUDGET_ENV} must be an unsigned integer byte count"))
    })
    .transpose()
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "1")
}

fn parse_bind_host(raw: Option<&str>) -> Result<IpAddr, String> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(BIND_HOST);
    };
    let host = raw
        .parse::<IpAddr>()
        .map_err(|_| format!("{BIND_HOST_ENV} 必须是明确的 IP 地址，不能使用主机名：'{raw}'"))?;
    if host.is_unspecified()
        || host.is_multicast()
        || matches!(host, IpAddr::V4(ip) if ip == std::net::Ipv4Addr::BROADCAST)
    {
        return Err(format!(
            "{BIND_HOST_ENV} 禁止通配/组播/广播地址：'{host}'；请绑定明确接口地址"
        ));
    }
    if !host.is_loopback() && !is_tailscale_address(host) {
        return Err(format!(
            "{BIND_HOST_ENV}={host} 不是 loopback 或 Tailscale tailnet 地址；M4 远程入口只允许精确 tailnet 接口"
        ));
    }
    Ok(host)
}

fn is_tailscale_address(host: IpAddr) -> bool {
    match host {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            a == 100 && (64..=127).contains(&b)
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return is_tailscale_address(IpAddr::V4(mapped));
            }
            let segments = ip.segments();
            segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0
        }
    }
}

fn server_now_ms() -> Result<i64, String> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "系统时间早于 Unix epoch，无法验证 virtual key".to_string())?
        .as_millis();
    i64::try_from(millis).map_err(|_| "系统时间超出 virtual key 可验证范围".to_string())
}

fn validate_bind_authority(
    bind_host: IpAddr,
    deploy_mode: idoris_contracts::DeployMode,
    dev_no_key_enabled: bool,
    has_active_key: bool,
) -> Result<(), String> {
    if bind_host.is_loopback() {
        return Ok(());
    }
    if deploy_mode == idoris_contracts::DeployMode::Tenant {
        return Err(format!(
            "{BIND_HOST_ENV}={bind_host} 是非 loopback；tenant 模式在 M4 仍依赖可信消费方传入已验明的 X-iDoris-Tenant，因此只允许 loopback"
        ));
    }
    if dev_no_key_enabled {
        return Err(format!(
            "{BIND_HOST_ENV}={bind_host} 是非 loopback；IDORIS_DEV_NO_KEY=1 只允许 loopback"
        ));
    }
    if !has_active_key {
        return Err(format!(
            "{BIND_HOST_ENV}={bind_host} 是非 loopback，但当前没有有效 virtual key；拒绝启动"
        ));
    }
    Ok(())
}

/// 启动期间（还没有拉起任何引擎、没有发布发现文件、没有登记）收到停止信号（H1）：干净地退出，退出码 0。`stage` 说明在等什么。
fn stopped_during_startup(stage: &str) -> Result<u8, String> {
    say_error(&format!(
        "启动期间收到停止信号（{stage}）：还没有拉起任何引擎、没有发布发现文件，直接退出"
    ));
    say(std::io::stdout(), "idoris: 已停止");
    Ok(0)
}

/// `serve` 的两种启动方式。
enum ServeMode {
    /// 旧的三种形式（`serve`、`serve --admin-token-stdin`、`serve --launcher-stdin`）：配置全部来自 `IDORIS_*`，行为不变。
    Legacy(cli::ServeOptions),
    /// D1 常驻服务形式（`serve --port <n> --data-dir <abs> --launch-secret-stdin`）：不读任何 `IDORIS_*`。
    Resident(cli::ResidentOptions),
}

/// 常驻服务形式由 `--data-dir` 派生的路径（设计文档 `docs/agent/plans/d1-resident-service.md`「启动」那张表）。
struct ResidentPaths {
    port: u16,
    /// `--test-isolated`：不导入旧状态、不自动配置，组件目录按空的处理，所以没有任何引擎可以拉起或探测。
    test_isolated: bool,
    data_dir: std::path::PathBuf,
    db_path: std::path::PathBuf,
    state_dir: std::path::PathBuf,
    components_dir: std::path::PathBuf,
}

impl ResidentPaths {
    fn new(options: cli::ResidentOptions) -> Self {
        let data_dir = options.data_dir;
        Self {
            port: options.port,
            test_isolated: options.test_isolated,
            db_path: data_dir.join("idoris.sqlite3"),
            state_dir: data_dir.join("state"),
            components_dir: data_dir.join("components"),
            data_dir,
        }
    }
}

/// 常驻服务形式启动时的旧状态导入。旧根目录在 `$HOME` 下（内核保留 `HOME`）；没有 `HOME` 就不导入。
fn import_legacy_state(data_dir: &std::path::Path) {
    use idoris_router::legacy_import::{ImportOutcome, default_legacy_root, import_legacy_once};
    let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
        say_error("旧状态导入：HOME 未设置，跳过");
        return;
    };
    let legacy_root = default_legacy_root(std::path::Path::new(&home));
    match import_legacy_once(&legacy_root, data_dir) {
        Ok(ImportOutcome::Skipped(_)) => {}
        Ok(ImportOutcome::Imported {
            db,
            components,
            cloud_device,
        }) => say_error(&format!(
            "已从旧目录导入状态：数据库 {db}，组件卡 {components}，云配对 {cloud_device}"
        )),
        Err(error) => say_error(&format!("旧状态导入失败，按空目录继续启动：{error}")),
    }
}

/// 常驻服务形式每隔多久看一次父进程。
const PARENT_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// 父进程是否已经不在了：变成 1（被 launchd/init 收养），或者和启动时记下的不一样。
/// 常驻服务形式只由 Agent24 内核拉起，所以起来时父进程就是 1（直接挂在 launchd 下）也按「不在了」处理，立刻收尾。
fn parent_gone(initial: u32, current: u32) -> bool {
    current == 1 || current != initial
}

/// 常驻服务形式：每 [`PARENT_CHECK_INTERVAL`] 看一次 `getppid()`，父进程变了就置停止标志，走与 SIGTERM 完全相同的收尾。
#[cfg(unix)]
fn spawn_parent_watch(stop: StopSignal) {
    let initial = std::os::unix::process::parent_id();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(PARENT_CHECK_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let current = std::os::unix::process::parent_id();
            if parent_gone(initial, current) {
                say_error(&format!(
                    "父进程已不在（启动时 {initial}，现在 {current}）：按收到 SIGTERM 收尾"
                ));
                stop.raise();
                return;
            }
        }
    });
}

#[cfg(not(unix))]
fn spawn_parent_watch(_stop: StopSignal) {}

/// 常驻服务形式的启动密钥：stdin 上一行「64 位小写十六进制 + LF」。复用 launcher 帧的读取限制（读到第一个 LF 就停、
/// 总长上限 [`launcher_frame::MAX_FRAME_BYTES`]、[`launcher_frame::FRAME_READ_TIMEOUT`] 内读完）；`cancel()` 为真（停止信号到了）
/// 就放弃，返回 `Ok(None)`。错误信息是固定文案，不回显密钥内容。
fn read_launch_secret_or_cancel<F>(
    read: F,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<AdminSessionToken>, String>
where
    F: FnOnce() -> Result<AdminSessionToken, String> + Send + 'static,
{
    match launcher_frame::wait_on_thread("idoris-launch-secret", read, timeout, cancel) {
        launcher_frame::Waited::Done(result) => result.map(Some),
        launcher_frame::Waited::Cancelled => Ok(None),
        launcher_frame::Waited::TimedOut => Err(LAUNCH_SECRET_TIMEOUT.to_string()),
        launcher_frame::Waited::Disconnected => Err(LAUNCH_SECRET_INVALID.to_string()),
    }
}

const LAUNCH_SECRET_INVALID: &str =
    "用法错误：--launch-secret-stdin 要求 stdin 上一行 64 位小写十六进制的启动密钥（以 LF 结尾）";
const LAUNCH_SECRET_TIMEOUT: &str = "等待 stdin 上的启动密钥超时";

fn read_launch_secret(reader: &mut impl std::io::BufRead) -> Result<AdminSessionToken, String> {
    let line =
        launcher_frame::read_frame_line(reader).map_err(|_| LAUNCH_SECRET_INVALID.to_string())?;
    AdminSessionToken::from_launcher_secret(&line).map_err(|_| LAUNCH_SECRET_INVALID.to_string())
}

/// 常驻服务形式只监听一个端口：`/admin` 与 `/admin/…` 交给 Admin（含它自己的 404），其余交给数据面（含它自己的回退）。
/// 两个 Router 各有 `fallback`，不能 `merge`，所以按路径前缀分派；请求扩展（`ConnectInfo` 等）原样透传。
fn single_port_app(data: axum::Router, admin: axum::Router) -> axum::Router {
    use tower::ServiceExt;
    axum::Router::new().fallback(move |request: axum::extract::Request| {
        let target = if is_admin_path(request.uri().path()) {
            admin.clone()
        } else {
            data.clone()
        };
        async move {
            match target.oneshot(request).await {
                Ok(response) => response,
                Err(never) => match never {},
            }
        }
    })
}

fn is_admin_path(path: &str) -> bool {
    path == "/admin" || path.starts_with("/admin/")
}

/// 返回优雅停止的退出码（接口规范 §2.7.5）：信号 0，`instance_conflict` 3，孤儿超时 4；启动或停止失败是 `Err`（退出码 1）。
/// `exit_deadline` 记下整个进程必须退出的时刻（走了停止流程才有），`main` 拆运行时时按它算还剩多少时间。
async fn run(mode: ServeMode, exit_deadline: &ExitDeadline) -> Result<u8, String> {
    // SIGINT 与 SIGTERM 的处理器启动一开始就注册（勘误十二，L6），不是等停止流程第一次被 poll：`select!` 在更靠前的来源已经就绪时不 poll
    // 信号那个分支，处理器那时还没装的话，之后到的 SIGTERM 按默认动作直接杀死进程，不走优雅停止，自己拉起的引擎也来不及收尾。
    // 注册之后到的信号被记下；启动期间那些阻塞的等待（组件目录的锁、launcher 的启动帧、Admin token）每一小段看一眼它（H1），
    // 看到了就放弃等待、以退出码 0 退出，拉起引擎之前再看一次：已经到过的信号一定在引擎拉起之前处理。
    let stop = StopSignal::install()
        .map_err(|error| format!("无法注册 SIGINT/SIGTERM 处理器：{error}"))?;
    let stop_requested = || stop.is_set();
    let (options, resident) = match mode {
        ServeMode::Legacy(options) => (options, None),
        ServeMode::Resident(options) => (
            cli::ServeOptions::default(),
            Some(ResidentPaths::new(options)),
        ),
    };
    // 首次配置没绑上 daily 时写进 `/health`。旧形式与「这次没跑」都是 None，字段不出现。
    let mut daily_unbound_reason = None;
    if let Some(paths) = &resident {
        // 父进程（Agent24 内核）不在了就收尾：和 SIGTERM 同一个停止标志，启动期间的等待也看得到。
        spawn_parent_watch(stop.clone());
        // 引擎管理器与 oMLX 加载围栏共用的状态根：`<data_dir>/state`，不看 `IDORIS_STATE_DIR`/`HOME`。
        idoris_upstream::engine::set_process_state_dir(paths.state_dir.clone());
    }
    let test_isolated = resident.as_ref().is_some_and(|paths| paths.test_isolated);
    if test_isolated {
        say_error(
            "测试隔离模式（--test-isolated）：不导入旧状态、不自动配置，忽略组件目录里的卡，不拉起也不探测任何引擎；仅供自动化测试",
        );
    }
    if let Some(paths) = resident.as_ref().filter(|_| !test_isolated) {
        // 旧状态导入（设计文档「旧状态导入」）：在打开数据库、读组件目录之前同步完成；失败只记一行日志，当作空目录继续。
        import_legacy_state(&paths.data_dir);
        // 首次自动配置。没有「已经对外服务之后再挂一张卡、再让引擎管理器拉起」的路径：管理器只按
        // 下面加载到的卡构造。setup 只写文件、不连引擎，所以在加载组件之前同步做完，然后走正常启动。
        // 失败只记一行日志，按现有目录继续。
        let engine = idoris_router::setup_omlx::OmlxSetup::from_env();
        let outcome = idoris_router::setup_omlx::configure_managed_omlx_if_absent(
            &engine,
            &paths.components_dir,
            config::bundled_path("config/catalog.yaml").ok().as_deref(),
            host_facts::current_ram_bytes().ok(),
        )
        .await;
        if let Some(line) = outcome.log {
            say_error(&line);
        }
        daily_unbound_reason = outcome.daily_unbound_reason;
        // 嵌入模型的自动绑定：首次配置刚写好的托管卡、以前就有的托管卡都走这里；与 daily 绑没绑上无关。
        if let Some(line) =
            idoris_router::setup_omlx::bind_embed_if_absent(&engine, &paths.components_dir)
        {
            say_error(&line);
        }
    }
    // 接口规范 §2.7.3：`started_at_ms` 是 iDoris 开始 `run()` 时的 Unix 毫秒（墙钟），发现文件与 `/health` 用同一个值。
    let started_at_ms = readiness::unix_millis_now();
    // 接口规范 §2.1：`instance_nonce` 每次启动一个，CSPRNG 取 256 位。秘密：只在这个进程的内存和发现文件里，
    // 不放进 `AppState`（所以 `/health`、Admin 没有任何路径能读到它），不进日志和错误信息。
    let mut instance_nonce = InstanceNonce::generate().map_err(|error| error.to_string())?;
    // 常驻服务形式：预算自己算（加载账本、oMLX 的 `--memory-guard-gb`）；推荐接口仍传 `None`（不扣 1 GB 余量）。
    // 旧形式两处用的都是 `IDORIS_ALLOCATED_BUDGET_BYTES`，不变。
    let (allocated_budget_bytes, recommendation_budget_bytes) = match &resident {
        Some(_) => (
            idoris_router::host_budget::self_computed_budget_bytes(),
            None,
        ),
        None => {
            let bytes = parse_allocated_budget(std::env::var_os(ALLOCATED_BUDGET_ENV).as_deref())?;
            (bytes, bytes)
        }
    };
    let (port, admin_bind) = match &resident {
        // 单端口：没有 Admin 监听，`/admin` 并到数据面上。
        Some(paths) => (paths.port, None),
        None => {
            let port = parse_port(std::env::var("IDORIS_PORT").ok().as_deref())
                .map_err(|err| err.to_string())?;
            let admin_port = match std::env::var(ADMIN_PORT_ENV) {
                Ok(value) => Some(value),
                Err(std::env::VarError::NotPresent) => None,
                Err(std::env::VarError::NotUnicode(_)) => {
                    return Err(format!("{ADMIN_PORT_ENV} 不是有效的 Unicode"));
                }
            };
            let admin_bind =
                AdminBindConfig::parse(admin_port.as_deref()).map_err(|err| err.to_string())?;
            (port, Some(admin_bind))
        }
    };
    let (deploy_mode, startup_form) = match &resident {
        // 部署形态固定 personal（等同旧形式不设 `IDORIS_DEPLOY_MODE`、`IDORIS_FORM`）。
        Some(_) => (
            idoris_contracts::DeployMode::Personal,
            StartupForm::legacy(idoris_contracts::DeployMode::Personal),
        ),
        None => {
            let deploy_mode =
                profile::deploy_mode_from_env(std::env::var("IDORIS_DEPLOY_MODE").ok().as_deref());
            // Compute-service deployment form (S1). Unset = exactly the pre-S1 behaviour. Unlike
            // IDORIS_DEPLOY_MODE this variable is strict: an unknown value, a non-Unicode value or a form
            // that conflicts with the deploy mode stops start-up instead of being guessed.
            let form_raw = match std::env::var(StartupForm::ENV_VAR) {
                Ok(value) => Some(value),
                Err(std::env::VarError::NotPresent) => None,
                Err(std::env::VarError::NotUnicode(_)) => {
                    return Err(format!("{} 不是有效的 Unicode", StartupForm::ENV_VAR));
                }
            };
            let startup_form = StartupForm::from_env_value(deploy_mode, form_raw.as_deref())
                .map_err(|err| format!("{} 无效：{err}", StartupForm::ENV_VAR))?;
            (deploy_mode, startup_form)
        }
    };
    let dev_no_key_enabled = resident.is_none() && env_flag("IDORIS_DEV_NO_KEY");
    // Compute service S5: the cloud form may listen on an explicit unicast address (the public configuration is
    // checked below once the ingress configuration is loaded). Every other form still parses `IDORIS_BIND_HOST`
    // with `parse_bind_host`: loopback, or a Tailscale tailnet address. Non-cloud forms are not loopback-only.
    let cloud = startup_form.is_cloud();
    if cloud && dev_no_key_enabled {
        return Err("IDORIS_DEV_NO_KEY=1 在云形态下不允许：云入口没有免密钥的路径".to_string());
    }
    let bind_host = if resident.is_some() {
        BIND_HOST
    } else {
        let bind_host_raw = std::env::var(BIND_HOST_ENV).ok();
        if cloud {
            parse_cloud_bind_host(bind_host_raw.as_deref(), BIND_HOST_ENV)?
        } else {
            parse_bind_host(bind_host_raw.as_deref())?
        }
    };

    let (components_dir_raw, allow_mock, lock_wait) = match &resident {
        Some(paths) => (
            paths.components_dir.clone(),
            false,
            components::DIR_LOCK_WAIT,
        ),
        None => (
            config::resolve_env("IDORIS_COMPONENTS_DIR", components::DEFAULT_COMPONENTS_DIR)?,
            // 与 `idoris setup` 的校验共用同一个取值与同一个 `dev-mock` 条件。
            components::allow_mock_from_env(),
            components_lock_wait()?,
        ),
    };
    // 接口规范 §2.7.3、§2.7.8（勘误十二（5））：组件目录的 canonical 路径在这里**只确定一次**（`components::canonical_components_dir`），
    // 对它加共享锁（与 `idoris setup` 的独占锁同一把：不会读到 setup 落盘到一半的卡集合）、相对锁住的目录读卡、发布给 launcher 的
    // `launch.components_dir` 用的都是这同一个结果。
    // 常驻服务形式：组件目录还没有（没有可导入的旧状态，首次配置还没做）就按空目录启动，不替它建目录。
    // 测试隔离模式也按空目录启动，不管目录里有什么：没有卡，就没有引擎可拉起、可探测，也没有请求能转发出去。
    let resident_without_components =
        test_isolated || (resident.is_some() && !components_dir_raw.exists());
    if resident_without_components && !test_isolated {
        say_error(&format!(
            "组件目录 \"{}\" 还不存在：按空目录启动",
            components_dir_raw.display()
        ));
    }
    let (components_dir, cards) = if resident_without_components {
        (components_dir_raw.clone(), Vec::new())
    } else {
        match load_serve_components(&components_dir_raw, |canonical| {
            components::load_components_locked_cancellable(
                canonical,
                allow_mock,
                lock_wait,
                None,
                &stop_requested,
            )
        }) {
            Ok(loaded) => loaded,
            // 等 `idoris setup` 放开目录锁的时候收到停止信号（H1）：不等锁等完（最长 30 秒，可配到 10 分钟），launcher 17 秒就 SIGKILL。
            Err(ServeLoadError::Cancelled) => return stopped_during_startup("等组件目录的锁"),
            Err(ServeLoadError::Failed(message)) => return Err(message),
        }
    };
    // 常驻服务形式：订阅与旧形式不设任何环境变量时一致。
    let subscription_config = if resident.is_some() {
        SubscriptionConfig::snapshot(None, None, None, None, None)
    } else {
        SubscriptionConfig::snapshot(
            std::env::var("IDORIS_DEPLOY_MODE").ok().as_deref(),
            std::env::var("IDORIS_ENABLE_SUBSCRIPTION").ok().as_deref(),
            std::env::var("IDORIS_DISABLE_SUBSCRIPTION").ok().as_deref(),
            std::env::var("IDORIS_SUBSCRIPTION_SANDBOX").ok().as_deref(),
            std::env::var("IDORIS_SUBSCRIPTION_CLI").ok().as_deref(),
        )
    };
    let mut subscriptions = SubscriptionRuntimeRegistry::default();
    let mut active_cards = Vec::with_capacity(cards.len());
    for card in cards {
        if card.provider.id == idoris_policy::SUBSCRIPTION_PROVIDER_ID {
            if let Some(authorized) = authorize_subscription(&subscription_config, &card)
                .map_err(|error| format!("subscription registration failed: {error}"))?
            {
                let handle = SubscriptionRuntimeHandle::build(authorized, &card)
                    .map_err(|error| format!("subscription runtime failed: {error}"))?;
                subscriptions
                    .insert(handle)
                    .map_err(|error| format!("subscription runtime failed: {error}"))?;
                active_cards.push(card);
            }
        } else {
            active_cards.push(card);
        }
    }
    let cards = active_cards;
    // 接口规范 §2.3 / §2.12.1：引擎型上游（loopback 的 `http_service` 卡）及其 `engine_kind`、托管声明。
    // `idoris_managed` 声明不合法（引擎种类不认识、与 `version_pin` 不一致）是卡校验失败：启动失败，
    // 排在实例锁之前，和其他组件校验同一个优先级。
    let upstream_plans = readiness::plan_upstreams(&cards).map_err(|error| error.to_string())?;
    // 接口规范 §2.7.6：声明了 `idoris_managed` 的卡由引擎管理器托管。托管卡的 endpoint、引擎种类、端口也是卡校验，
    // 排在实例锁之前；没有托管卡时这一整块都不参与，行为与 v0.5.0 字节级一致。
    let managed = ManagedEngines::plan(
        &upstream_plans,
        match &resident {
            Some(paths) => Some(paths.state_dir.clone()),
            None => discovery::resolve_state_dir(),
        },
    )?;
    let health_state = readiness::HealthState::with_upstreams(
        started_at_ms,
        upstream_plans
            .iter()
            .map(readiness::UpstreamPlan::initial_status)
            .collect(),
    );

    // Load once and retain the validated policy for both execution paths.
    let routing_policy_path = match &resident {
        Some(_) => config::bundled_path(routing_policy::DEFAULT_ROUTING_POLICY_PATH)?,
        None => config::resolve_env(
            "IDORIS_ROUTING_POLICY",
            routing_policy::DEFAULT_ROUTING_POLICY_PATH,
        )?,
    };
    let routing_policy =
        routing_policy::load_routing_policy(&routing_policy_path).map_err(|err| {
            format!(
                "无法加载路由策略 \"{}\"（IDORIS_ROUTING_POLICY）：{err}",
                routing_policy_path.display()
            )
        })?;

    let local_runtime_path = match &resident {
        Some(_) => None,
        None => config::optional_env_path("IDORIS_LOCAL_RUNTIME_CONFIG")?,
    };
    let local_runtime_configs = runtime_launch_config::load(local_runtime_path.as_deref())?;
    // Held until `run` returns (the OS also frees it on any exit). Taken after
    // config validation but before runtimes spawn or ports bind. Non-contention
    // errors (e.g. unusable DB dir) are left for storage bootstrap to report
    // with its established precedence.
    let acquire_instance_lock = || match &resident {
        Some(paths) => storage::acquire_instance_lock_at(&paths.db_path),
        None => storage::acquire_instance_lock(),
    };
    let _instance_lock = match acquire_instance_lock() {
        Ok(lock) => Some(lock),
        Err(storage::InstanceLockError::Held(db)) => {
            say_error(&format!(
                "启动失败：已有 iDoris 实例在使用同一数据库 {}",
                db.display()
            ));
            std::process::exit(EXIT_ALREADY_RUNNING);
        }
        Err(storage::InstanceLockError::Deferred(_)) => None,
        Err(storage::InstanceLockError::Other(message)) => return Err(message),
    };
    let remote_kill_switch = resident.is_none() && env_flag("IDORIS_REMOTE_KILL_SWITCH");
    // 有托管卡时，Supervisor 要等托管引擎落定（就绪，或终局的失败）才能创建（它在创建时对引擎采样一次，引擎还没好就会把启动错误粘滞住）：
    // 这里只做不启动任何任务的校验，完整的 Router（含 Supervisor）在启动门控完成时才创建并替换上去（接口规范 §2.7.6）。
    // 规范勘误十二（3）：对**原始卡集**一次完整校验本地 runtime 配置，并解析适配器的环境参数（`IDORIS_LOAD_TIMEOUT_S`）：都在启动引擎、
    // 发布发现文件、登记之前，非法值一律启动失败，不随引擎是否就绪而不同。门控放行时用解析好的参数建适配器，不再读环境。
    let (runtimes, adapter_params) = if managed.is_some() {
        RuntimeRegistry::validate_local_configs(&cards, &local_runtime_configs)?;
        // 常驻服务形式：加载期限用默认的 180 秒，不读 `IDORIS_LOAD_TIMEOUT_S`。
        let params = match &resident {
            Some(_) => RuntimeRegistry::validate_adapter_params(
                &cards,
                &local_runtime_configs,
                idoris_upstream::factory::AdapterParams::default(),
            )?,
            None => RuntimeRegistry::resolve_adapter_params(&cards, &local_runtime_configs)?,
        };
        (RuntimeRegistry::default(), params)
    } else {
        let runtimes = match &resident {
            Some(_) => RuntimeRegistry::spawn_with_adapter_params(
                &cards,
                &local_runtime_configs,
                allocated_budget_bytes,
                remote_kill_switch,
                &idoris_upstream::factory::AdapterParams::default(),
            )?,
            None => RuntimeRegistry::spawn_with_local_configs_budget_and_kill_switch(
                &cards,
                &local_runtime_configs,
                allocated_budget_bytes,
                remote_kill_switch,
            )?,
        };
        (runtimes, idoris_upstream::factory::AdapterParams::default())
    };
    // Preserve startup-gate precedence: component/policy/runtime validation
    // (including subscription authorization and fixed card gates) must fail
    // before tenant storage/config bootstrap can surface a later error.
    let persistent = match &resident {
        Some(paths) => storage::bootstrap_with_form(&paths.db_path, None, startup_form),
        None => storage::bootstrap_process_with_form(startup_form),
    }
    .map_err(|err| format!("无法初始化持久化存储：{err}"))?;
    // Never run without the lock: if the early attempt was deferred, retry
    // now that storage is known to be usable.
    let _instance_lock = match _instance_lock {
        Some(lock) => lock,
        None => acquire_instance_lock().map_err(|err| match err {
            storage::InstanceLockError::Held(db) => {
                format!("已有 iDoris 实例在使用同一数据库 {}", db.display())
            }
            storage::InstanceLockError::Deferred(m) | storage::InstanceLockError::Other(m) => m,
        })?,
    };
    let has_active_key = {
        let now_ms = server_now_ms()?;
        let store = persistent
            .virtual_keys
            .lock()
            .map_err(|_| "virtual key store lock poisoned".to_string())?;
        store
            .has_active_key(now_ms)
            .map_err(|err| format!("无法检查 virtual key 启动权限：{err}"))?
    };
    if !cloud {
        validate_bind_authority(bind_host, deploy_mode, dev_no_key_enabled, has_active_key)?;
    }
    let mut virtual_key_authenticator =
        VirtualKeyAuthenticator::new(persistent.virtual_keys.clone());
    // 常驻服务形式的启动密钥：数据面与 `/admin/*` 共用这一个槽。端口绑定之后才从 stdin 读到它，读到之前对外不服务；
    // 槽里先放一个随机值占位（谁也不知道它）。
    let launch_secret = resident
        .as_ref()
        .map(|_| SharedAdminToken::new(AdminSessionToken::mint()));
    if let Some(slot) = &launch_secret {
        virtual_key_authenticator = virtual_key_authenticator.with_launch_secret(slot.clone());
    }
    // Compute service S2 (organization and cloud forms only: the account store exists only there). The gate makes
    // revocation immediate on the data plane; the control plane serves `/control/v1`. In the personal form and in
    // legacy tenant deployments `persistent.accounts` is `None` and neither is installed.
    let control = match &persistent.accounts {
        Some(accounts) => {
            virtual_key_authenticator =
                virtual_key_authenticator.with_gate(Arc::new(AccountGate::new(accounts.clone())));
            Some(Arc::new(ControlPlane::new(
                accounts.clone(),
                startup_form.form(),
            )?))
        }
        None => None,
    };

    // The cloud ingress authenticates with the very same authenticator (virtual keys + the account gate).
    let ingress_authenticator = cloud.then(|| virtual_key_authenticator.clone());

    let catalog_path = match &resident {
        Some(_) => config::bundled_path("config/catalog.yaml")?,
        None => config::resolve_env("IDORIS_CATALOG", "config/catalog.yaml")?,
    };
    // 目录与主机事实现在就读（读错是启动失败，顺序不变）；provider 依赖 Supervisor 表，有托管卡时在门控完成时才建。
    let capabilities_inputs = match host_facts::current_host_facts() {
        Ok(facts) => {
            let catalog =
                idoris_recommender::catalog::load_catalog(&catalog_path).map_err(|error| {
                    format!(
                        "无法加载模型目录 \"{}\"（IDORIS_CATALOG）：{error}",
                        catalog_path.display()
                    )
                })?;
            Some((catalog, facts))
        }
        Err(error) => {
            say_error(&format!("capabilities unavailable: {error}"));
            None
        }
    };
    let mut capabilities_inputs = capabilities_inputs;
    let capabilities = if managed.is_some() {
        None
    } else {
        capabilities_inputs.take().map(|(catalog, facts)| {
            Arc::new(
                LiveCapabilitiesProvider::new(catalog, facts, runtimes.clone())
                    .with_allocated_budget_bytes(recommendation_budget_bytes),
            ) as Arc<dyn CapabilitiesProvider>
        })
    };

    // 接口规范 §2.9 的只读推荐 / 本地模型列表。探测不到（没有 HOME、探不到内存）只让这两条路由返回 503，
    // 不影响其他功能。
    let local_chat = match local_chat_source_at(&catalog_path, recommendation_budget_bytes) {
        Ok(source) => Some(Arc::new(source)),
        Err(error) => {
            say_error(&format!("recommendation unavailable: {error}"));
            None
        }
    };

    let component_list = cards
        .iter()
        .map(|c| format!("{}({:?})", c.provider.id, c.form))
        .collect::<Vec<_>>()
        .join(", ");
    // D1 PR-B：日常/深度模型的绑定在门控克隆 `state` 之前建立，数据面与 Admin 共用这一份。
    let role_bindings =
        idoris_router::roles::RoleBindings::new(&cards, Some(components_dir.clone()));
    let state = AppState {
        role_bindings,
        deploy_mode,
        cards,
        routing_policy,
        runtimes,
        capabilities,
        local_chat,
        subscriptions: subscriptions.clone(),
        budget_ledger: Some(persistent.budget),
        record_store: Some(persistent.records),
        virtual_key_authenticator: Some(virtual_key_authenticator),
        remote_bind_requires_auth: !bind_host.is_loopback(),
        dev_no_key_enabled,
        remote_kill_switch: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            remote_kill_switch,
        )),
        event_log: Some(persistent.event_log),
        privacy_store: Some(persistent.privacy_store),
        health_state: health_state.clone(),
        ..AppState::default()
    };

    // idoris.ai/api cloud upstream (S4, form rule from S5): the cloud form requires it
    // (IDORIS_CLOUD_UPSTREAM_CONFIG), every other form refuses it.
    // The cloud ingress configuration is loaded first: the tenants it declares as child-data tenants take part in S6's
    // start-up validation of the cloud upstream (a safety section is mandatory, the LLM checker must satisfy their data
    // policies), exactly like the child callers of the static book do.
    let ingress_config = if cloud {
        Some(IngressConfig::from_env()?)
    } else {
        None
    };
    let ingress_tenants = ingress_config
        .as_ref()
        .map(IngressConfig::tenant_policies)
        .unwrap_or_default();
    let ingress_child_tenants = ingress_tenants
        .iter()
        .filter(|tenant| tenant.policy.handles_child_data())
        .count();
    let mut state = state;
    state.daily_unbound_reason = daily_unbound_reason;
    // 常驻服务形式（personal）：不读云上游、云端档的环境变量，两者都没有。
    if resident.is_none() {
        state.cloud = idoris_router::cloud::CloudUpstream::from_env_for_form(
            &startup_form,
            &ingress_tenants,
        )?;
    }
    state.control = control;
    // idoris.ai/api cloud tier (S7): default off. Unset (`IDORIS_CLOUD_TIER_CONFIG`) = nothing is read, opened or sent and
    // every existing behaviour is byte-for-byte as before. Set = the local node may fall back to the cloud for requests
    // that are `any`, explicitly consented and not servable locally. No network request is made at start-up.
    if resident.is_none() {
        let local_key_probe: Arc<dyn idoris_router::cloud_tier::LocalSecretProbe> = Arc::new(
            idoris_router::cloud_tier::VirtualKeyProbe(persistent.virtual_keys.clone()),
        );
        state.cloud_tier = idoris_router::cloud_tier::CloudTier::from_env_for_form(
            &startup_form,
            Some(local_key_probe),
        )?;
        if let Some(tier) = &state.cloud_tier {
            say_error(&format!(
                "云端档已启用：{}（只在调用方带 X-iDoris-Cloud-Fallback: allow、隐私为 any、本机服务不了时才会出网；local_only 永不出网）",
                tier.config().origin()
            ));
        }
    }
    // S6（儿童安全）：配置里有处理儿童数据的租户时，进程要保证正文只在内存里：
    // 旧代理路径对这些租户关闭响应缓存；panic 信息脱敏（只打位置，不打 payload）；关闭 core dump。
    // 任何一步做不到就拒绝启动（失败即关闭）。
    if let Some(cloud) = &state.cloud
        && (cloud.has_child_data_callers() || ingress_child_tenants > 0)
    {
        state
            .proxy
            .disable_cache_for_tenants(cloud.child_data_tenant_scopes());
        idoris_router::cloud::safety::hardening::harden_process_for_child_data()?;
        say_error(&format!(
            "儿童数据加固已启用：core dump 已关闭，panic 信息已脱敏（只打位置）；处理儿童数据的租户：静态调用方簿 {} 个，云入口配置 {} 个",
            cloud.child_data_tenant_scopes().len(),
            ingress_child_tenants
        ));
    }

    // idoris.ai/api cloud ingress (S5): `/api/v1`, credential-derived callers, three-level limits, public abuse
    // protection. Cloud form only; it also decides whether the public bind is acceptable.
    if let (Some(authenticator), Some(accounts), Some(upstream), Some(config)) = (
        ingress_authenticator,
        persistent.accounts.clone(),
        state.cloud.clone(),
        ingress_config,
    ) {
        let ingress = Arc::new(CloudIngress::new(
            config,
            accounts.clone(),
            authenticator,
            Arc::new(SystemClock),
            &upstream,
        )?);
        validate_public_bind(bind_host, ingress.config(), has_active_key, BIND_HOST_ENV)?;
        for warning in ingress.startup_warnings(&accounts) {
            say_error(&format!("警告：{warning}"));
        }
        say_error(&format!(
            "云入口已启用：/api/v1；受信反向代理 {} 条；控制面{}",
            ingress.config().trusted_proxies.len(),
            if ingress.config().control_plane_public {
                "挂在公网监听上（control_plane.public: true）"
            } else {
                "不挂在公网监听上（本机运维命令仍可用）"
            }
        ));
        state.cloud_ingress = Some(ingress);
    } else if cloud {
        return Err("云形态缺少账户存储或云上游（不应该发生）".to_string());
    }

    // M5-14: provider breakers stay off unless explicitly enabled; see
    // ChatProxy::set_breakers_enabled.
    state
        .proxy
        .set_breakers_enabled(resident.is_none() && env_flag("IDORIS_PROVIDER_BREAKER"));

    // The listen plan is the single source of both listen addresses; Admin v0 stays on loopback whatever the data
    // plane binds (compute service S5).
    // 常驻服务形式只有 `127.0.0.1:<port>` 一个监听（`admin_bind` 是 `None`）。
    let (addr, admin_addr) = match admin_bind {
        Some(admin_bind) => {
            let plan = ListenPlan::new(bind_host, port, admin_bind)?;
            (plan.data, Some(plan.admin))
        }
        None => (std::net::SocketAddr::new(bind_host, port), None),
    };
    let data_listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| format!("无法绑定 {addr}：{err}"))?;
    let admin_listener = match admin_addr {
        Some(admin_addr) => Some(
            tokio::net::TcpListener::bind(admin_addr)
                .await
                .map_err(|err| format!("无法绑定 Admin {admin_addr}：{err}"))?,
        ),
        None => None,
    };
    // 请求的端口可以是 0（接口规范 §2.7.2）：实际端口只以绑定之后的 `local_addr()` 为准。
    // 这里不再打印请求地址（会打出 `:0`）；实际地址由 `serve_bound_with_hooks` 打印。stdout 不属于契约。
    let data_port = data_listener
        .local_addr()
        .map_err(|err| format!("无法读取 data listener 地址：{err}"))?
        .port();
    let admin_actual_port = match &admin_listener {
        Some(listener) => listener
            .local_addr()
            .map_err(|err| format!("无法读取 Admin listener 地址：{err}"))?
            .port(),
        None => data_port,
    };
    // stdin 在端口绑定之后、对外服务之前读：帧无效（或超时）在服务任何请求之前以退出码 1 退出，
    // 且只输出固定文案，绝不回显字段值。读取位置与旧的 65 字节帧相同。
    // 读 stdin 的这两处等待（帧至多 10 秒，Admin token 也是）也能被停止信号打断（H1）：launcher 还没写、或者就是不写的时候，SIGTERM 不用等读超时。
    // 常驻服务形式：stdin 上是启动密钥（一行 64 位小写 hex），没有发现文件、不登记，引擎 `stop_on_exit` 是 `owned`（缺省）。
    let (admin_token, launcher): (SharedAdminToken, LauncherConfig) =
        if let Some(slot) = &launch_secret {
            match read_launch_secret_or_cancel(
                || read_launch_secret(&mut std::io::stdin().lock()),
                launcher_frame::FRAME_READ_TIMEOUT,
                &stop_requested,
            )? {
                Some(secret) => {
                    slot.replace(secret);
                    (slot.clone(), LauncherConfig::default())
                }
                None => return stopped_during_startup("等 stdin 上的启动密钥"),
            }
        } else {
            let (admin_token, launcher): (AdminSessionToken, LauncherConfig) =
                if options.launcher_stdin {
                    match launcher_frame::read_launcher_frame_from_stdin_or_cancel(&stop_requested)
                        .map_err(|error| error.to_string())?
                    {
                        Some(frame) => frame.split(),
                        None => return stopped_during_startup("等 launcher 的启动帧"),
                    }
                } else if options.admin_token_stdin {
                    match read_admin_token_from_stdin_or_cancel(&stop_requested)? {
                        Some(token) => (token, LauncherConfig::default()),
                        None => return stopped_during_startup("等 Admin session token"),
                    }
                } else {
                    (AdminSessionToken::mint(), LauncherConfig::default())
                };
            (SharedAdminToken::new(admin_token), launcher)
        };
    // 帧的 `instance_nonce`：规范约定只给确定性测试用、生产不给这个字段，但代码不拒绝，给了就用它；
    // 没给就用上面生成的那个。
    if let Some(nonce) = launcher.instance_nonce {
        instance_nonce = nonce;
    }
    // 接口规范 §2.7.3：路径校验都在写任何东西之前，失败即退出码 1，此时尚未对外服务。
    let discovery_target = match launcher.discovery_path.as_deref() {
        Some(path) => Some(Arc::new(
            discovery::DiscoveryTarget::open(path).map_err(|error| error.to_string())?,
        )),
        None => None,
    };
    let instance_id = state.instance_id.clone();
    // Admin token 在一个共享的槽里（上面建好）：登记会话里 agent24d 可以用 `set_admin_token` 原子替换它（接口规范 §2.10.6）。
    // 发现文件的内容只组装一次：启动时的发布、运行期的自愈、`register` 帧里的实例标识用的是同一份，所以永远一致。
    let discovery_record: Option<Arc<discovery::DiscoveryRecord>> = match &discovery_target {
        Some(_) => Some(Arc::new(discovery::DiscoveryRecord {
            instance_id: instance_id.clone(),
            instance_nonce,
            pid: std::process::id(),
            data_port,
            admin_port: admin_actual_port,
            version: env!("CARGO_PKG_VERSION").to_string(),
            contract_version: idoris_contracts::CONTRACT_VERSION.to_string(),
            started_at_ms,
            launch: Some(launch_snapshot(
                &storage::canonical_process_db_path()?,
                discovery::resolve_state_dir().as_deref(),
                &components_dir,
                allocated_budget_bytes,
                &upstream_plans,
            )?),
        })),
        None => None,
    };
    // 登记（接口规范 §2.10）、发现文件自愈（§2.7.3）与孤儿计时（§2.10.8）。有发现文件才有这一整块：
    // 帧里的 `register_socket` 出现则 `discovery_path` 必填（帧校验已经保证）。任务在这里就启动，但都等发现文件首次
    // 发布成功（发布钩子里开闸）之后才开始工作。
    let registration = match (&discovery_target, &discovery_record) {
        (Some(target), Some(record)) => Some(Registration::start(RegistrationConfig {
            socket: launcher.register_socket.clone(),
            orphan_timeout: (launcher.orphan_timeout_s != 0)
                .then(|| Duration::from_secs(u64::from(launcher.orphan_timeout_s))),
            identity: register::Identity::from_record(record),
            nonce: record.instance_nonce.clone(),
            health: health_state.clone(),
            admin_token: admin_token.clone(),
            discovery: Some(SelfHeal {
                target: target.clone(),
                record: record.clone(),
            }),
            timings: register::Timings::default(),
            observer: None,
            log: register::stderr_log(),
        })),
        _ => None,
    };
    let serving_hook: Option<ServingHook> = match (&discovery_target, &discovery_record) {
        (Some(target), Some(record)) => {
            let (target, record) = (target.clone(), record.clone());
            let gate = registration.as_ref().map(Registration::publish_gate);
            Some(Box::new(move || {
                target.publish(&record).map_err(|error| error.to_string())?;
                // 发现文件已经发布：登记与自愈可以开始了（登记在写文件之后）。
                if let Some(gate) = gate {
                    gate.open();
                }
                Ok(())
            }))
        }
        _ => None,
    };

    if dev_no_key_enabled {
        say_error(
            "IDORIS_DEV_NO_KEY=1: unauthenticated chat is limited to free loopback local_only execution",
        );
    }
    if state
        .remote_kill_switch
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        say_error("IDORIS_REMOTE_KILL_SWITCH=1: every request is pinned to local_only");
    }
    say(
        std::io::stdout(),
        &format!(
            "idoris: 已注册组件 [{}]",
            if component_list.is_empty() {
                "无"
            } else {
                &component_list
            }
        ),
    );
    // 拉起引擎之前最后看一次信号（H1）：到过的信号一定在引擎拉起之前处理，不先把引擎拉起来、再立刻停掉。此刻还没有任何东西需要收尾
    // （发现文件没发布、没登记、没有引擎），监听在函数返回时关闭。
    if stop.is_set() {
        return stopped_during_startup("拉起引擎之前");
    }
    // 引擎管理器（接口规范 §2.7.6）：有托管卡时，各托管引擎在后台走启动决策；完整的 Router 等它们都落定（就绪，或终局的失败：降级放行）才替换上去。
    // 启动输入里 launcher 给的 `engine`（可执行文件、`stop_on_exit`）在这里才读到（帧在端口绑定之后读）。
    let engines = match &managed {
        Some(managed) => Some(managed.start(
            allocated_budget_bytes,
            &launcher.engine,
            instance_id.clone(),
            health_state.clone(),
        )),
        None => None,
    };
    let non_managed_plans: Vec<readiness::UpstreamPlan> = upstream_plans
        .iter()
        .filter(|plan| !plan.identity.managed)
        .cloned()
        .collect();
    // 上游就绪探测器（接口规范 §2.11.1）：`/health` 只读它写的快照，O(1)。托管上游由引擎管理器写，探测器不碰；
    // 有托管卡时探测器等门控完成之后才起（那时 Supervisor 表才有），之前数据面本来就是 503。
    let prober_cancel = CancellationToken::new();
    let prober_slot: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    // 停止的原因（接口规范 §2.7.5，勘误十二）：SIGTERM、SIGINT，登记客户端要求停止（`instance_conflict`、孤儿超时），自己拉起的引擎失效
    // （退出码 5），或门控创建完整服务体失败（启动失败）。它们走同一条停止路径，原因只在这里**锁存一次**（先到先得）；同一轮里几个同时
    // 成立时按 5 > 4 > 3 > 启动失败 > 信号取一个（`stop::StopSources`）。退出码、是否发 `bye`、对自有引擎的处置都从这一个结果推出；收尾的期限（`stop::STOP_DEADLINE`）从锁存那一刻起算。
    let stop_latch: Arc<StopLatch> = Arc::new(StopLatch::default());
    // 引擎的停止与 HTTP 排空并行（接口规范 §2.7.5 第 1 到 3 步）：停止原因一确定就在后台开始，之后等它做完。`stop_on_exit:"never"` 的
    // 信号停止是例外：排空期间保留所有权句柄，这里一直是空的，排空结束、退出结果出来之后才定（`stop::finish_engines`）。
    let engines_stopping: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(Mutex::new(None));
    let (gate, bodies) = match &engines {
        Some(engines) => {
            // 门控：数据面与 Admin 先服务「starting 体」。
            let data = SwapApp::new(idoris_router::build_starting_app(state.clone()));
            let admin = SwapApp::new(idoris_router::admin::build_admin_starting_app(
                state.clone(),
                admin_token.clone(),
            ));
            let finalize: lifecycle::gate::Finalize = {
                let admin_token = admin_token.clone();
                // 完整的 Admin 经它给 `upstreams` 的写接口下命令（`start|stop|restart`，规范 §2.11.4），读接口取它的只读快照。
                let admin_engines = engines.clone();
                let prober_slot = prober_slot.clone();
                let prober_cancel = prober_cancel.clone();
                let mut state = state.clone();
                let mut capabilities_inputs = capabilities_inputs;
                let prober_inputs = (
                    health_state.clone(),
                    non_managed_plans.clone(),
                    state.http_client.clone(),
                    state.remote_kill_switch.clone(),
                );
                Box::new(move |outcome: &lifecycle::GateOutcome| {
                    // 降级放行（有托管引擎终局失败，接口规范 §2.7.6 勘误六）：没就绪的托管卡不建 Supervisor——它会去采样一个没起来、
                    // 或者没通过属主校验的端点；路由到这些卡的请求由 `/health` 的实时快照（`HealthState::managed_failure`）直接
                    // 503（带原因），别的卡照常服务。
                    // 本地 runtime 配置从不绑托管卡（启动时 `validate_local_configs` 已拒绝，勘误十二（3））：配置表原样交给它，不需要投影；
                    // 适配器参数用启动时按原始卡集解析好的，建表走启动时干跑过的同一条路径（勘误十二（3））。
                    let runtimes = RuntimeRegistry::spawn_after_gate(
                        &state.cards,
                        &local_runtime_configs,
                        |provider_id| outcome.degraded.contains_key(provider_id),
                        allocated_budget_bytes,
                        remote_kill_switch,
                        &adapter_params,
                    )?;
                    state.runtimes = runtimes.clone();
                    state.capabilities = capabilities_inputs.take().map(|(catalog, facts)| {
                        Arc::new(
                            LiveCapabilitiesProvider::new(catalog, facts, runtimes.clone())
                                .with_allocated_budget_bytes(recommendation_budget_bytes),
                        ) as Arc<dyn CapabilitiesProvider>
                    });
                    let (health, plans, client, kill_switch) = prober_inputs;
                    let prober = readiness::spawn_prober(
                        readiness::ProberContext {
                            health,
                            plans,
                            runtimes: runtimes.clone(),
                            client,
                            remote_kill_switch: kill_switch,
                            timings: readiness::ProberTimings::default(),
                        },
                        prober_cancel,
                    );
                    *prober_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(prober);
                    Ok(lifecycle::gate::Finalized {
                        data: build_app(state.clone()),
                        admin: build_admin_app_with_engines(
                            state,
                            admin_token,
                            Some(admin_engines),
                        ),
                        runtimes,
                    })
                })
            };
            let gate = lifecycle::gate::spawn(
                engines.clone(),
                health_state.clone(),
                data.clone(),
                admin.clone(),
                finalize,
                prober_cancel.clone(),
            );
            (Some(gate), Some((data, admin)))
        }
        None => (None, None),
    };
    // 没有托管卡：与 v0.5.0 一样，探测器现在就起，服务体就是 `build_app` 的结果（下面）。
    if bodies.is_none() {
        let prober = readiness::spawn_prober(
            readiness::ProberContext {
                health: health_state.clone(),
                plans: non_managed_plans.clone(),
                runtimes: state.runtimes.clone(),
                client: state.http_client.clone(),
                remote_kill_switch: state.remote_kill_switch.clone(),
                timings: readiness::ProberTimings::default(),
            },
            prober_cancel.clone(),
        );
        *prober_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(prober);
    }
    let gate_failed = async move {
        match gate {
            Some(gate) => match gate.failed.await {
                Ok(message) => message,
                // 任务结束而没有失败（门控完成，或被取消）：永远不是失败。
                Err(_) => std::future::pending::<String>().await,
            },
            None => std::future::pending::<String>().await,
        }
    };
    let launcher_stop_on_exit = launcher.engine.stop_on_exit;
    let shutdown_signal = {
        let registration = registration.clone();
        let stop_latch = stop_latch.clone();
        let engines = engines.clone();
        let engines_stopping = engines_stopping.clone();
        let stop = stop.clone();
        async move {
            // 决定、锁存、开始收尾（通知登记客户端、开始停引擎）都在 `stop::decide_and_begin` 里：优先级、`bye` 与引擎处置从锁存下来的
            // 那一个结果推出、各来源接哪个 future，都在那里用假的登记客户端与引擎管理器测过。
            stop::decide_and_begin(
                engines.as_ref(),
                registration.as_ref(),
                gate_failed,
                stop.wait(),
                launcher_stop_on_exit,
                &stop_latch,
                &engines_stopping,
            )
            .await;
        }
    };
    let served = match (bodies, admin_listener) {
        // 常驻服务形式：单端口，数据面与 Admin 按路径前缀分派。
        (bodies, None) => {
            let subscriptions = state.subscriptions.clone();
            let app = match bodies {
                Some((data, admin)) => single_port_app(data.router(), admin.router()),
                None => single_port_app(
                    build_app(state.clone()),
                    build_admin_app_with_token(state, admin_token),
                ),
            };
            serve_single_port(data_listener, app, subscriptions, shutdown_signal).await
        }
        (Some((data, admin)), Some(admin_listener)) => {
            serve_apps_with_hooks(
                data_listener,
                admin_listener,
                data.router(),
                admin.router(),
                state.subscriptions.clone(),
                shutdown_signal,
                ServeHooks {
                    on_serving: serving_hook,
                },
            )
            .await
        }
        (None, Some(admin_listener)) => {
            serve_bound_with_hooks(
                data_listener,
                admin_listener,
                state,
                admin_token,
                shutdown_signal,
                ServeHooks {
                    on_serving: serving_hook,
                },
            )
            .await
        }
    };
    // 整个收尾共用一个期限（H2）：从停止原因锁存那一刻起 16 秒（没有锁存原因就从现在起），引擎、登记、发现文件、拆运行时各有一个绝对的结束时刻，
    // 前面的段超了，后面的段至少还有自己的预留；launcher 在 SIGTERM 之后 17 秒 SIGKILL。`main` 拆运行时只等期限里剩下的。
    let budgets = StopBudgets::for_latch(&stop_latch);
    exit_deadline.set(budgets.exit);
    prober_cancel.cancel();
    let prober = prober_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(prober) = prober {
        // 取消之后探测任务马上结束，1 秒只是上限；它也不能吃掉引擎那一段的时间。
        let wait = std::time::Duration::from_secs(1).min(
            budgets
                .engines
                .saturating_duration_since(tokio::time::Instant::now()),
        );
        let _ = tokio::time::timeout(wait, prober).await;
    }
    // 退出结果只在这里算一次：停止原因（锁存的那一个）与排空的结果都已经知道。引擎的收尾、退出码、日志行都从它来，没有第二处各自再判断。
    let verdict = stop_latch.get().cloned();
    let report = exit_report(verdict.as_ref(), served, launcher.orphan_timeout_s);
    // 引擎的收尾：停止在停止原因确定时就已经开始（与排空并行），这里等它做完；`stop_on_exit:"never"` 的信号停止一直保留着所有权句柄，
    // 到这里退出结果出来了才定：以 0 退出就移交，排空失败（退出 1）就停止并回收（接口规范 §2.7.5：保留引擎只限退出码 0）；
    // 服务自己倒了（没有锁存任何原因）时现在才停。
    if let Some(engines) = &engines {
        let started = engines_stopping
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let plan = verdict
            .as_ref()
            .map(|verdict| StopPlan::new(verdict, launcher_stop_on_exit).engines);
        stop::finish_engines(
            engines.as_ref(),
            started,
            plan,
            &report.result,
            Some(budgets.engines),
            &|line| say(std::io::stderr(), line),
        )
        .await;
    }
    // 登记客户端与自愈先收尾（`bye` 已在排空期间并行发出），之后才删发现文件：否则自愈可能在删除之后又把它写回来。
    // 只等到登记那一段的结束时刻：自愈卡在等旁路锁的一次重写里（最多 5 秒）时，不能把整个退出拖过期限。
    if let Some(registration) = &registration
        && !registration.finish_by(Some(budgets.registration)).await
    {
        say_error(
            "登记收尾超过期限，不再等待（自愈与登记客户端已中止；发现文件若没能删掉，留给下一个实例覆盖）",
        );
    }
    // 接口规范 §2.7.3「何时删」：监听关闭之后、实例锁释放之前（`_instance_lock` 在本函数返回时才释放），
    // 仅当文件里的 `instance_id` 等于自己。SIGKILL、panic、掉电走不到这里：那是「崩溃残留」。
    // 删除只拿到总期限里留给它的那一段：到了还没删成就留着（崩溃残留的语义：下一个拿到实例锁的实例覆盖它）。
    if let Some(target) = discovery_target {
        remove_discovery_file(target, instance_id, budgets.discovery).await;
    }
    for line in report.lines {
        match line {
            StopLine::Stdout(text) => say(std::io::stdout(), &text),
            StopLine::Stderr(text) => say(std::io::stderr(), &text),
        }
    }
    report.result
}

/// 退出时删发现文件：只在文件属于自己时删；删不掉（旁路锁不可用或等锁超时、IO 失败、预算用完）只留一行日志，文件成为崩溃残留，
/// 由下一个拿到实例锁的实例覆盖。日志不含路径与文件内容（`launcher_discovery.rs` 里两条进程级测试逐字断言了前两行）。
///
/// `deadline` 是总期限里留给这一步的结束时刻（H2）：等旁路锁只拿剩下的时间（上限仍是 `discovery.rs` 的 2 秒），预算为零就只试一次；
/// 文件系统调用本身卡住（阻塞线程取消不了）时，这里也只多等一点点就放弃，那个线程留给 `main` 拆运行时时处理。
async fn remove_discovery_file(
    target: Arc<discovery::DiscoveryTarget>,
    instance_id: String,
    deadline: tokio::time::Instant,
) {
    let budget = deadline.saturating_duration_since(tokio::time::Instant::now());
    let removal =
        tokio::task::spawn_blocking(move || target.remove_if_owner_within(&instance_id, budget));
    let outcome = match tokio::time::timeout(budget + REMOVE_OVERRUN, removal).await {
        Ok(outcome) => outcome,
        Err(_) => {
            say(
                std::io::stderr(),
                "[idoris] 发现文件未删除：超过收尾期限（文件保留，下一个实例会覆盖）",
            );
            return;
        }
    };
    match outcome {
        Ok(
            discovery::RemoveOutcome::Removed
            | discovery::RemoveOutcome::Absent
            | discovery::RemoveOutcome::NotOwned,
        ) => {}
        Ok(discovery::RemoveOutcome::LockUnavailable) => {
            say(
                std::io::stderr(),
                "[idoris] 发现文件未删除：旁路锁不可用或等待超时（文件保留，下一个实例会覆盖）",
            );
        }
        Ok(discovery::RemoveOutcome::Failed) | Err(_) => {
            say(
                std::io::stderr(),
                "[idoris] 发现文件未删除：删除失败（文件保留，下一个实例会覆盖）",
            );
        }
    }
}

/// 删发现文件的阻塞调用本身（读、比对、unlink）在预算之外多等多久：它们是毫秒级的，这只是给调度的余量。
const REMOVE_OVERRUN: std::time::Duration = std::time::Duration::from_millis(250);

/// 托管卡的计划（接口规范 §2.7.6）：有 `idoris_managed` 声明的卡由引擎管理器托管；没有任何托管卡时没有这个值，
/// 整个引擎管理与启动门控都不参与，行为与 v0.5.0 字节级一致。
struct ManagedEngines {
    plans: Vec<lifecycle::ManagedPlan>,
    state_dir: std::path::PathBuf,
}

impl ManagedEngines {
    /// 校验托管卡（endpoint 形状、引擎种类、端口不重复）与状态目录。出错是启动失败。
    /// `state_dir`：旧形式是 [`discovery::resolve_state_dir`]，常驻服务形式是 `<data_dir>/state`。
    fn plan(
        upstreams: &[readiness::UpstreamPlan],
        state_dir: Option<std::path::PathBuf>,
    ) -> Result<Option<Self>, String> {
        let plans = lifecycle::plan_managed(upstreams).map_err(|error| error.to_string())?;
        if plans.is_empty() {
            return Ok(None);
        }
        // 所有权记录、引擎日志、oMLX 自己的 base、加载围栏都在状态目录下：没有它就没法托管。
        let state_dir = state_dir.ok_or_else(|| {
            "托管引擎需要状态目录：请设置绝对路径的 IDORIS_STATE_DIR（或绝对路径的 HOME）"
                .to_string()
        })?;
        Ok(Some(Self { plans, state_dir }))
    }

    /// 启动各托管引擎的实例任务。`frame` 是 launcher 帧里的 `engine`（可执行文件与 `stop_on_exit`）。
    fn start(
        &self,
        allocated_budget_bytes: Option<u64>,
        frame: &launcher_frame::EngineFrame,
        launched_by: String,
        health: readiness::HealthState,
    ) -> Arc<lifecycle::EngineManager> {
        let stop_on_exit = match frame.stop_on_exit {
            launcher_frame::StopOnExit::Owned => idoris_upstream::engine::StopOnExit::Owned,
            launcher_frame::StopOnExit::Never => idoris_upstream::engine::StopOnExit::Never,
        };
        Arc::new(lifecycle::EngineManager::start(
            lifecycle::ManagerConfig {
                state_dir: self.state_dir.clone(),
                allocated_budget_bytes,
                stop_on_exit,
                executables: frame.executables.clone(),
                launched_by,
                timings: lifecycle::Timings::default(),
                inspector: Arc::new(idoris_upstream::engine::SystemInspector::new()),
                log: register::stderr_log(),
            },
            self.plans.clone(),
            health,
        ))
    }
}

/// serve 等 `idoris setup` 放开组件目录锁的上限：默认 [`components::DIR_LOCK_WAIT`]；
/// `IDORIS_COMPONENTS_LOCK_WAIT_MS`（毫秒，诊断与测试用）可以缩短或延长。
/// 取值不是毫秒数是启动错误（不悄悄退回默认），过大的值按上限截断（[`components::parse_lock_wait_ms`]）。
fn components_lock_wait() -> Result<std::time::Duration, String> {
    components::parse_lock_wait_ms(
        std::env::var("IDORIS_COMPONENTS_LOCK_WAIT_MS")
            .ok()
            .as_deref(),
    )
}

/// 加载 serve 的组件卡（接口规范 §2.7.3、§2.7.8，勘误十二（5））。`raw_dir` 是 `IDORIS_COMPONENTS_DIR` 的取值；它的 canonical 路径
/// 由 `components::canonical_components_dir` **只确定一次**（那是全仓唯一的一份），`load` 收到的就是这个路径（生产里是
/// `components::load_components_locked_canonical`：对它加共享锁、相对锁住的目录读卡），返回值的第一项也是它，调用方原样交给
/// [`launch_snapshot`]：**加锁、读卡、发布给 launcher 的 `launch.components_dir` 是同一个路径**，目录或符号链接中途被换掉也不会各指各的。
/// 路径解析或加载失败都是启动失败，说明沿用「无法加载组件目录」那一句（点名 `IDORIS_COMPONENTS_DIR`）。
fn load_serve_components<L>(
    raw_dir: &std::path::Path,
    load: L,
) -> Result<(std::path::PathBuf, Vec<idoris_contracts::ComponentCard>), ServeLoadError>
where
    L: FnOnce(
        &std::path::Path,
    ) -> Result<Vec<idoris_contracts::ComponentCard>, components::LoadError>,
{
    let failed = |error: &dyn std::fmt::Display| {
        ServeLoadError::Failed(format!(
            "无法加载组件目录 \"{}\"（IDORIS_COMPONENTS_DIR）：{error}",
            raw_dir.display()
        ))
    };
    let canonical =
        components::canonical_components_dir(raw_dir).map_err(|error| failed(&error))?;
    let cards = load(&canonical).map_err(|error| match error {
        // 被停止信号打断不是加载失败：没有读卡，调用方以退出码 0 退出（H1）。
        components::LoadError::Cancelled => ServeLoadError::Cancelled,
        other => failed(&other),
    })?;
    Ok((canonical, cards))
}

/// [`load_serve_components`] 没能返回卡集合的两种原因。
#[derive(Debug)]
enum ServeLoadError {
    /// 等组件目录锁的时候收到了停止信号。
    Cancelled,
    /// 加载失败（启动失败，退出码 1），带完整的说明。
    Failed(String),
}

/// 发现文件的 `launch`：启动输入快照（接口规范 §2.7.3）。`db_path` 是与实例锁用的同一个 canonical 基路径；`components_dir` 必须是
/// [`load_serve_components`] 返回的那个 canonical 路径（加锁与读卡用的那一个）：这里**不再**解析路径，原样发布。
///
/// 发现文件是 UTF-8 JSON：路径必须**原样**写进去（L11：此前用 `to_string_lossy`，非 UTF-8 的字节被悄悄换成 U+FFFD，发布出去的路径指向另一个
/// 不存在的位置，agent24d 读到的 `launch` 与 iDoris 实际用的不是同一个目录，还没有任何报错）。不是合法 UTF-8 就是启动失败，说明点名是哪个路径。
fn launch_snapshot(
    db_path: &std::path::Path,
    state_dir: Option<&std::path::Path>,
    components_dir: &std::path::Path,
    allocated_budget_bytes: Option<u64>,
    plans: &[readiness::UpstreamPlan],
) -> Result<discovery::LaunchSnapshot, String> {
    let utf8 = |what: &str, path: &std::path::Path| {
        path.to_str().map(str::to_owned).ok_or_else(|| {
            format!(
                "发现文件的 launch 要原样写出{what}，但它不是合法的 UTF-8（{}）：不能发布一个被悄悄改写过的路径",
                path.display()
            )
        })
    };
    Ok(discovery::LaunchSnapshot {
        db_path: utf8("数据库路径", db_path)?,
        state_dir: state_dir.map(|path| utf8("状态目录", path)).transpose()?,
        components_dir: utf8("组件目录", components_dir)?,
        allocated_budget_bytes,
        engines: plans
            .iter()
            .map(|plan| discovery::EngineEntry {
                id: plan.id.clone(),
                engine_kind: plan.identity.engine_kind.clone(),
                managed: plan.identity.managed,
            })
            .collect(),
    })
}

/// `idoris admin ... --token-stdin`：读一个 Admin token，10 秒内；这条命令没有「停止信号」，不会被取消。
fn read_admin_token_from_stdin() -> Result<AdminSessionToken, String> {
    read_admin_token_with_timeout(
        || read_admin_token(&mut std::io::stdin().lock()),
        std::time::Duration::from_secs(10),
    )
}

/// `idoris serve --admin-token-stdin`：同上，但 `cancel()` 为真（停止信号到了）就放弃，返回 `Ok(None)`（H1）。
fn read_admin_token_from_stdin_or_cancel(
    cancel: &dyn Fn() -> bool,
) -> Result<Option<AdminSessionToken>, String> {
    read_admin_token_or_cancel(
        || read_admin_token(&mut std::io::stdin().lock()),
        std::time::Duration::from_secs(10),
        cancel,
    )
}

fn read_admin_token_with_timeout<F>(
    read: F,
    timeout: std::time::Duration,
) -> Result<AdminSessionToken, String>
where
    F: FnOnce() -> Result<AdminSessionToken, String> + Send + 'static,
{
    // 永不取消，所以 `Ok(None)` 不会出现；真出现了就当作超时，不 panic。
    read_admin_token_or_cancel(read, timeout, &|| false)?
        .ok_or_else(|| "等待 launcher Admin session token 超时".to_string())
}

fn read_admin_token_or_cancel<F>(
    read: F,
    timeout: std::time::Duration,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<AdminSessionToken>, String>
where
    F: FnOnce() -> Result<AdminSessionToken, String> + Send + 'static,
{
    match launcher_frame::wait_on_thread("idoris-admin-token", read, timeout, cancel) {
        launcher_frame::Waited::Done(result) => result.map(Some),
        launcher_frame::Waited::Cancelled => Ok(None),
        launcher_frame::Waited::TimedOut => {
            Err("等待 launcher Admin session token 超时".to_string())
        }
        launcher_frame::Waited::Disconnected => {
            Err("Admin session token 读取任务异常结束".to_string())
        }
    }
}

fn read_admin_token(reader: &mut impl Read) -> Result<AdminSessionToken, String> {
    let mut framed = [0_u8; 65];
    reader
        .read_exact(&mut framed)
        .map_err(|_| "无法从 stdin 读取完整 Admin session token".to_string())?;
    if framed[64] != b'\n' {
        return Err("stdin Admin session token 缺少换行终止符".to_string());
    }
    AdminSessionToken::from_launcher_secret(&framed[..64]).map_err(|err| err.to_string())
}

const MAX_ADMIN_RESPONSE_BYTES: usize = 256 * 1024;

async fn admin_read(
    resource: cli::AdminResource,
    options: cli::AdminOptions,
) -> Result<(), String> {
    if !options.token_stdin {
        return Err("Admin CLI 必须显式使用 --token-stdin".to_string());
    }
    let token = read_admin_token_from_stdin()?;
    let admin_port = match std::env::var(ADMIN_PORT_ENV) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(format!("{ADMIN_PORT_ENV} 不是有效的 Unicode"));
        }
    };
    let bind = AdminBindConfig::parse(admin_port.as_deref()).map_err(|err| err.to_string())?;
    // 动态端口（`IDORIS_ADMIN_PORT=0`）只是给 serve 的请求值，连不上任何东西；规范 §2.7.9 不承诺本命令
    // 自动从发现文件取端口，所以明确拒绝，而不是去连端口 0。
    if bind.is_dynamic() {
        return Err(format!(
            "{ADMIN_PORT_ENV}=0 是动态端口的请求值，不是 Admin 的实际端口；请改用实际端口（发现文件里的 admin_port）"
        ));
    }
    let value = fetch_admin_resource(bind, &token, resource).await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&value).map_err(|_| "无法格式化 Admin 响应".to_string())?
    );
    Ok(())
}

async fn fetch_admin_resource(
    bind: AdminBindConfig,
    token: &AdminSessionToken,
    resource: cli::AdminResource,
) -> Result<serde_json::Value, String> {
    let client =
        idoris_upstream::http_client().map_err(|_| "无法初始化 Admin HTTP client".to_string())?;
    let url = format!("http://{}/admin/api/v1/{}", bind.addr(), resource.path());
    let response = client
        .get(url)
        .bearer_auth(token.expose_secret())
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
        .map_err(|_| "Admin 请求失败".to_string())?;
    if !response.status().is_success() {
        return Err(format!("Admin 返回 HTTP {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ADMIN_RESPONSE_BYTES as u64)
    {
        return Err("Admin 响应过大".to_string());
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "无法读取 Admin 响应".to_string())?;
        if body.len().saturating_add(chunk.len()) > MAX_ADMIN_RESPONSE_BYTES {
            return Err("Admin 响应过大".to_string());
        }
        body.extend_from_slice(&chunk);
    }
    let value: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| "Admin 返回无效 JSON".to_string())?;
    Ok(value)
}

/// 服务开始之后运行一次的工作（发现文件的发布）。在阻塞线程上执行。
type ServingHook = Box<dyn FnOnce() -> Result<(), String> + Send + 'static>;

#[derive(Default)]
struct ServeHooks {
    /// 数据面与 Admin 两个 serve future 都**已经被 poll 过**（accept 循环在跑、`/health` 能答）之后运行一次：
    /// 接口规范 §2.7.3「何时写」的第（c）条，发现文件在 `/health` 能答之后才出现。返回 `Err` 按启动失败处理：
    /// 先优雅停机，再把错误带出去（退出码 1，不允许「跑着但找不到」）。
    on_serving: Option<ServingHook>,
}

/// 驱动 [`ServeHooks::on_serving`]：第一次被 poll 时才把钩子交给阻塞线程，并一直等到它结束。
/// 可以被 `select!` 取消：join handle 留在调用方的槽里，取消后下一次 poll 或最终的收尾 await 仍能拿到它。
async fn drive_serving_hook(
    pending: &mut Option<ServingHook>,
    running: &mut Option<tokio::task::JoinHandle<Result<(), String>>>,
) -> Result<(), String> {
    if let Some(hook) = pending.take() {
        *running = Some(tokio::task::spawn_blocking(hook));
    }
    let Some(handle) = running.as_mut() else {
        return Ok(());
    };
    let joined = handle.await;
    *running = None;
    match joined {
        Ok(result) => result,
        Err(_) => Err("发现文件发布任务异常结束".to_string()),
    }
}

/// 没有钩子的形式：只有单元测试直接用它（生产走 [`serve_bound_with_hooks`]）。
#[cfg(test)]
async fn serve_bound<S>(
    data_listener: tokio::net::TcpListener,
    admin_listener: tokio::net::TcpListener,
    state: AppState,
    admin_token: AdminSessionToken,
    shutdown_signal: S,
) -> Result<(), String>
where
    S: Future<Output = ()>,
{
    serve_bound_with_hooks(
        data_listener,
        admin_listener,
        state,
        admin_token,
        shutdown_signal,
        ServeHooks::default(),
    )
    .await
}

async fn serve_bound_with_hooks<S>(
    data_listener: tokio::net::TcpListener,
    admin_listener: tokio::net::TcpListener,
    state: AppState,
    admin_token: impl Into<SharedAdminToken>,
    shutdown_signal: S,
    hooks: ServeHooks,
) -> Result<(), String>
where
    S: Future<Output = ()>,
{
    let subscriptions = state.subscriptions.clone();
    let data_app = build_app(state.clone());
    let admin_app = build_admin_app_with_token(state, admin_token.into());
    serve_apps_with_hooks(
        data_listener,
        admin_listener,
        data_app,
        admin_app,
        subscriptions,
        shutdown_signal,
        hooks,
    )
    .await
}

/// 常驻服务形式的单端口服务：一个监听、一个服务体（[`single_port_app`]）。排空、订阅收尾与 [`serve_apps_with_hooks`] 相同；
/// 没有发现文件，所以没有钩子。
async fn serve_single_port<S>(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    subscriptions: SubscriptionRuntimeRegistry,
    shutdown_signal: S,
) -> Result<(), String>
where
    S: Future<Output = ()>,
{
    let addr = listener
        .local_addr()
        .map_err(|err| format!("无法读取 data listener 地址：{err}"))?;
    let shutdown = CancellationToken::new();
    let listener = WriteTimeoutListener::new(
        ConnectionListener::new(listener, shutdown.clone())
            .map_err(|err| format!("无法启动连接监视器：{err}"))?,
        DEFAULT_WRITE_TIMEOUT,
    );
    say(
        std::io::stdout(),
        &format!("idoris listening on http://{addr}（Admin 在同一端口的 /admin）"),
    );
    let server_shutdown = shutdown.clone();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<ConnectionInfo>(),
    )
    .with_graceful_shutdown(async move { server_shutdown.cancelled().await })
    .into_future();
    tokio::pin!(server, shutdown_signal);
    let exited = tokio::select! {
        biased;
        result = &mut server => Some(result),
        _ = &mut shutdown_signal => None,
    };
    shutdown.cancel();
    let drain = async {
        let server_result = match exited {
            None => server
                .await
                .map_err(|err| format!("data server error: {err}")),
            Some(Ok(())) => Err("data server exited unexpectedly".to_string()),
            Some(Err(err)) => Err(format!("data server error: {err}")),
        };
        let subscription_result = subscriptions
            .shutdown_all()
            .await
            .map_err(|error| format!("subscription shutdown failed: {error}"));
        match (server_result, subscription_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(server), Ok(())) => Err(server),
            (Ok(()), Err(subscription)) => Err(subscription),
            (Err(server), Err(subscription)) => Err(format!("{server}; {subscription}")),
        }
    };
    tokio::time::timeout(SHUTDOWN_GRACE, drain)
        .await
        .unwrap_or_else(|_| Err(shutdown_timeout_message()))
}

/// 与 [`serve_bound_with_hooks`] 一样，只是服务体由调用方给：有托管卡时是两个 [`SwapApp::router`]（启动期服务
/// 「starting 体」，引擎就绪之后换成完整的 Router，接口规范 §2.7.6）。
async fn serve_apps_with_hooks<S>(
    data_listener: tokio::net::TcpListener,
    admin_listener: tokio::net::TcpListener,
    data_app: axum::Router,
    admin_app: axum::Router,
    subscriptions: SubscriptionRuntimeRegistry,
    shutdown_signal: S,
    hooks: ServeHooks,
) -> Result<(), String>
where
    S: Future<Output = ()>,
{
    let data_addr = data_listener
        .local_addr()
        .map_err(|err| format!("无法读取 data listener 地址：{err}"))?;
    let admin_addr = admin_listener
        .local_addr()
        .map_err(|err| format!("无法读取 Admin listener 地址：{err}"))?;
    let shutdown = CancellationToken::new();
    let data_listener = WriteTimeoutListener::new(
        ConnectionListener::new(data_listener, shutdown.clone())
            .map_err(|err| format!("无法启动连接监视器：{err}"))?,
        DEFAULT_WRITE_TIMEOUT,
    );
    let admin_listener = WriteTimeoutListener::new(admin_listener, DEFAULT_WRITE_TIMEOUT);
    say(
        std::io::stdout(),
        &format!("idoris listening on http://{data_addr}"),
    );
    say(
        std::io::stdout(),
        &format!("idoris admin listening on http://{admin_addr}"),
    );
    let data_shutdown = shutdown.clone();
    let admin_shutdown = shutdown.clone();
    let data_server = axum::serve(
        data_listener,
        data_app.into_make_service_with_connect_info::<ConnectionInfo>(),
    )
    .with_graceful_shutdown(async move { data_shutdown.cancelled().await })
    .into_future();
    let admin_server = axum::serve(admin_listener, admin_app)
        .with_graceful_shutdown(async move { admin_shutdown.cancelled().await })
        .into_future();
    tokio::pin!(data_server, admin_server, shutdown_signal);

    enum Exit {
        Signal,
        Data(std::io::Result<()>),
        Admin(std::io::Result<()>),
        /// 服务开始后要做的工作失败了（发现文件写不了）。
        Hook(String),
    }
    let mut pending_hook = hooks.on_serving;
    let mut running_hook: Option<tokio::task::JoinHandle<Result<(), String>>> = None;
    let exit = loop {
        // `biased`：两个 serve future 排在钩子之前，同一轮里它们先被 poll，钩子才被启动。
        tokio::select! {
            biased;
            result = &mut data_server => break Exit::Data(result),
            result = &mut admin_server => break Exit::Admin(result),
            _ = &mut shutdown_signal => break Exit::Signal,
            outcome = drive_serving_hook(&mut pending_hook, &mut running_hook),
                if pending_hook.is_some() || running_hook.is_some() =>
            {
                if let Err(message) = outcome {
                    break Exit::Hook(message);
                }
            }
        }
    };
    shutdown.cancel();

    let drain = async {
        let server_result = match exit {
            Exit::Signal => {
                let (data, admin) = tokio::join!(&mut data_server, &mut admin_server);
                match data {
                    Err(err) => Err(format!("data server error: {err}")),
                    Ok(()) => admin.map_err(|err| format!("admin server error: {err}")),
                }
            }
            Exit::Hook(message) => {
                let (data, admin) = tokio::join!(&mut data_server, &mut admin_server);
                let _ = (data, admin);
                Err(message)
            }
            Exit::Data(result) => {
                let _peer = admin_server.await;
                match result {
                    Ok(()) => Err("data server exited unexpectedly".to_string()),
                    Err(err) => Err(format!("data server error: {err}")),
                }
            }
            Exit::Admin(result) => {
                let _peer = data_server.await;
                match result {
                    Ok(()) => Err("admin server exited unexpectedly".to_string()),
                    Err(err) => Err(format!("admin server error: {err}")),
                }
            }
        };
        let subscription_result = subscriptions
            .shutdown_all()
            .await
            .map_err(|error| format!("subscription shutdown failed: {error}"));
        match (server_result, subscription_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(server), Ok(())) => Err(server),
            (Ok(()), Err(subscription)) => Err(subscription),
            (Err(server), Err(subscription)) => Err(format!("{server}; {subscription}")),
        }
    };
    let result = tokio::time::timeout(SHUTDOWN_GRACE, drain)
        .await
        .unwrap_or_else(|_| Err(shutdown_timeout_message()));
    // 信号来得比发布更早：让正在进行的发布走完，调用方随后的「仅当 instance_id 匹配才删」才能看到它的最终状态，
    // 而不是和一个还在 rename 的后台线程赛跑。这一步在上面 `SHUTDOWN_GRACE` 的超时之外：等旁路锁至多 5 秒
    // （`discovery.rs` 的 `PUBLISH_LOCK_WAIT`），文件系统调用本身（`fsync`、`renameat`）没有时限。
    if let Some(handle) = running_hook.take() {
        let _ = handle.await;
    }
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    /// D1：父进程变成 1，或与启动时记下的不同，都算父进程不在了。
    #[test]
    fn parent_gone_when_reparented_or_changed() {
        assert!(!parent_gone(4242, 4242));
        assert!(parent_gone(4242, 1));
        assert!(parent_gone(4242, 4243));
        assert!(parent_gone(1, 1));
    }

    /// D1 单端口：只有 `/admin` 与 `/admin/…` 交给 Admin。
    #[test]
    fn only_the_admin_prefix_goes_to_admin() {
        for path in ["/admin", "/admin/", "/admin/api/v1/status", "/admin/x"] {
            assert!(is_admin_path(path), "{path}");
        }
        for path in ["/", "/health", "/administrator", "/v1/admin/x", "/adminx"] {
            assert!(!is_admin_path(path), "{path}");
        }
    }

    /// D1 单端口：两边的回退各自生效，`/admin/*` 下没有的路径是 Admin 的 404，其余落到数据面。
    #[tokio::test]
    async fn single_port_app_dispatches_by_prefix_and_keeps_both_fallbacks() {
        use tower::ServiceExt;
        let data = axum::Router::new()
            .route("/health", axum::routing::get(|| async { "data-health" }))
            .fallback(|| async { (axum::http::StatusCode::IM_A_TEAPOT, "data-fallback") });
        let admin = axum::Router::new()
            .route("/admin/", axum::routing::get(|| async { "admin-console" }))
            .fallback(axum::http::StatusCode::NOT_FOUND);
        let app = single_port_app(data, admin);
        for (uri, status) in [
            ("/health", 200),
            ("/v1/models", 418),
            ("/administrator", 418),
            ("/admin/", 200),
            ("/admin/nope", 404),
            ("/admin", 404),
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(uri)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), status, "{uri}");
        }
    }

    /// D1 启动密钥：一行 64 位小写 hex；其余一律是同一句固定文案，不回显内容。
    #[test]
    fn launch_secret_line_is_64_lower_hex() {
        let secret = "0123456789abcdef".repeat(4);
        let token = read_launch_secret(&mut format!("{secret}\nrest").as_bytes()).unwrap();
        assert!(token.matches(&secret));
        for bad in [
            secret.clone(),
            format!("{}\n", secret.to_uppercase()),
            format!("{}\n", &secret[..63]),
            format!("{secret}0\n"),
            format!(" {secret}\n"),
            "\n".to_string(),
            String::new(),
            "a".repeat(5000),
        ] {
            let error = read_launch_secret(&mut bad.as_bytes()).err().unwrap();
            assert_eq!(error, LAUNCH_SECRET_INVALID);
        }
        assert_eq!(
            read_launch_secret_or_cancel(
                || -> Result<AdminSessionToken, String> {
                    std::thread::sleep(Duration::from_secs(5));
                    Err("unreachable".into())
                },
                Duration::from_millis(50),
                &|| false,
            )
            .err()
            .unwrap(),
            LAUNCH_SECRET_TIMEOUT
        );
    }

    #[test]
    fn stop_timeout_is_labelled_as_stop_failure_not_startup_failure() {
        assert_eq!(shutdown_timeout_message(), "优雅停机超过 10s，强制退出");
        assert_eq!(serve_failure_label(&shutdown_timeout_message()), "停止失败");
        assert_eq!(serve_failure_label("无法绑定 127.0.0.1:1"), "启动失败");
    }

    const CONFLICT_LINE: &str =
        "idoris: 登记被 agent24d 以 instance_conflict 拒绝（已有另一个健康实例），已停止";
    const ENGINE_FAILED_LINE: &str =
        "idoris: 自己拉起的引擎已失效，无法在进程内恢复，已停止（退出码 5，由启动器重启）";

    fn stderr(text: &str) -> StopLine {
        StopLine::Stderr(text.to_string())
    }

    /// 排空成功：每种原因都照原因退出，只写原因对应的那一行（信号写 stdout，另两种写 stderr）。没有记下原因而排空成功只可能是
    /// 信号停止，按信号处理。
    #[test]
    fn a_clean_drain_exits_with_the_cause_code_and_writes_only_the_cause_line() {
        for cause in [Some(StopCause::Signal), None] {
            assert_eq!(
                stop_report(cause, Ok(()), 0),
                StopReport {
                    lines: vec![StopLine::Stdout("idoris: 已停止".to_string())],
                    result: Ok(0),
                }
            );
        }
        assert_eq!(
            stop_report(Some(StopCause::InstanceConflict), Ok(()), 0),
            StopReport {
                lines: vec![stderr(CONFLICT_LINE)],
                result: Ok(3),
            }
        );
        assert_eq!(
            stop_report(Some(StopCause::OrphanTimeout), Ok(()), 900),
            StopReport {
                lines: vec![stderr("idoris: 无启动器登记超过 900 秒，已停止")],
                result: Ok(4),
            }
        );
        // 自己拉起的引擎失效（规范 §2.7.5）：退出码 5，原因行写 stderr，说明无法在进程内恢复、由启动器重启。
        assert_eq!(
            stop_report(Some(StopCause::EngineFailed), Ok(()), 0),
            StopReport {
                lines: vec![stderr(ENGINE_FAILED_LINE)],
                result: Ok(5),
            }
        );
    }

    /// 信号停止（或没有记下原因）而排空失败：仍是「停止失败」，退出码 1（`real_main` 打印并退出），错误原样带出去，不写原因行。
    /// 这是 §2.7.5 原本的行为，加上已知原因的例外之后它必须不变。
    #[test]
    fn a_failed_drain_after_a_signal_stop_is_still_a_stop_failure_that_exits_1() {
        for cause in [Some(StopCause::Signal), None] {
            let report = stop_report(cause, Err(shutdown_timeout_message()), 0);
            assert_eq!(
                report,
                StopReport {
                    lines: Vec::new(),
                    result: Err(shutdown_timeout_message()),
                }
            );
        }
        assert_eq!(
            stop_report(None, Err("data server exited unexpectedly".to_string()), 0).result,
            Err("data server exited unexpectedly".to_string())
        );
    }

    /// 已知原因（`instance_conflict`、孤儿超时）而排空超时：退出码仍是 3、4，原因行照写，另有一行说明排空超时。
    /// launcher 把 1 当崩溃重启：3 变成 1，就是让后来者再撞一次冲突。
    #[test]
    fn a_drain_timeout_does_not_turn_a_known_stop_cause_into_exit_code_1() {
        assert_eq!(
            stop_report(
                Some(StopCause::InstanceConflict),
                Err(shutdown_timeout_message()),
                0
            ),
            StopReport {
                lines: vec![
                    stderr(CONFLICT_LINE),
                    stderr(
                        "[idoris] 停止失败：优雅停机超过 10s，强制退出（停止原因已确定，退出码仍为 3）"
                    ),
                ],
                result: Ok(3),
            }
        );
        assert_eq!(
            stop_report(
                Some(StopCause::OrphanTimeout),
                Err(shutdown_timeout_message()),
                900
            ),
            StopReport {
                lines: vec![
                    stderr("idoris: 无启动器登记超过 900 秒，已停止"),
                    stderr(
                        "[idoris] 停止失败：优雅停机超过 10s，强制退出（停止原因已确定，退出码仍为 4）"
                    ),
                ],
                result: Ok(4),
            }
        );
    }

    /// 退出码 5 与 3、4 一样：原因已经确定，排空超时不把它变成 1（launcher 把 1 当崩溃，而 5 要让界面显示「模型引擎异常」）。
    #[test]
    fn a_drain_timeout_does_not_turn_an_engine_failure_into_exit_code_1() {
        assert_eq!(
            stop_report(
                Some(StopCause::EngineFailed),
                Err(shutdown_timeout_message()),
                0
            ),
            StopReport {
                lines: vec![
                    stderr(ENGINE_FAILED_LINE),
                    stderr(
                        "[idoris] 停止失败：优雅停机超过 10s，强制退出（停止原因已确定，退出码仍为 5）"
                    ),
                ],
                result: Ok(5),
            }
        );
    }

    /// 排空失败也可能不是超时（订阅停不下来、服务报错）：同样不盖掉已知的原因；说明里是原来的错误文本。
    #[test]
    fn any_drain_failure_is_reported_next_to_a_known_cause_instead_of_replacing_it() {
        let report = stop_report(
            Some(StopCause::InstanceConflict),
            Err("subscription shutdown failed: closed".to_string()),
            0,
        );
        assert_eq!(report.result, Ok(3));
        assert_eq!(
            report.lines,
            vec![
                stderr(CONFLICT_LINE),
                stderr(
                    "[idoris] 停止失败：subscription shutdown failed: closed（停止原因已确定，退出码仍为 3）"
                ),
            ]
        );
    }

    /// 退出结果与引擎的处置从同一个锁存的结果来（H4、H5）：门控启动失败是退出 1（排空的结果不重要），预期的停止按原因退出；
    /// `stop_on_exit:"never"` 的信号停止，引擎只在以退出码 0 退出时保留，排空失败（退出 1）就停止并回收。
    #[test]
    fn the_exit_report_and_the_engine_fate_both_come_from_the_one_latched_verdict() {
        let drain_failed = || Err(shutdown_timeout_message());
        // 启动失败：`Err`（退出码 1），没有原因行；排空也失败时，它的错误并进同一条退出信息（不丢）；引擎一律停。
        for (served, message) in [
            (Ok(()), "门控失败".to_string()),
            (
                drain_failed(),
                format!("门控失败（排空也失败了：{}）", shutdown_timeout_message()),
            ),
        ] {
            let report = exit_report(
                Some(&StopVerdict::StartupFailed("门控失败".to_string())),
                served,
                900,
            );
            assert_eq!(
                report,
                StopReport {
                    lines: Vec::new(),
                    result: Err(message),
                }
            );
            assert!(stop::engines_stop_after_drain(&report.result));
        }
        // 信号停止：排空成功是退出码 0，引擎（`never`）保留；排空失败是 `Err`（退出码 1），引擎停止并回收。
        let clean = exit_report(Some(&StopVerdict::Stop(StopCause::Signal)), Ok(()), 0);
        assert_eq!(clean.result, Ok(0));
        assert!(!stop::engines_stop_after_drain(&clean.result));
        let failed = exit_report(
            Some(&StopVerdict::Stop(StopCause::Signal)),
            drain_failed(),
            0,
        );
        assert_eq!(failed.result, Err(shutdown_timeout_message()));
        assert!(stop::engines_stop_after_drain(&failed.result));
        // 3、4、5：排空成功与否退出码都不变，引擎都停（这些原因一确定就已经在并行地停了）。
        for (cause, code) in [
            (StopCause::InstanceConflict, 3),
            (StopCause::OrphanTimeout, 4),
            (StopCause::EngineFailed, 5),
        ] {
            for served in [Ok(()), drain_failed()] {
                let report = exit_report(Some(&StopVerdict::Stop(cause)), served, 900);
                assert_eq!(report.result, Ok(code), "{cause:?}");
                assert!(stop::engines_stop_after_drain(&report.result), "{cause:?}");
            }
        }
        // 没有锁存任何原因（服务自己倒了）：排空的错误带出去，退出码 1。
        assert_eq!(
            exit_report(None, Err("data server exited unexpectedly".to_string()), 0).result,
            Err("data server exited unexpectedly".to_string())
        );
    }

    /// 勘误十二（5）：发布的 `launch.components_dir` 就是加载用的那个 canonical 路径，`launch_snapshot` 自己从不解析路径。
    #[cfg(unix)]
    #[test]
    fn the_snapshot_publishes_the_path_it_is_given_without_resolving_it_again() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        std::fs::create_dir(&first).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let resolved = components::canonical_components_dir(&link).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&first).unwrap());

        // 发布的是加载用的那个 canonical 路径，数据库路径、状态目录与额度原样带上。
        let snapshot = launch_snapshot(
            std::path::Path::new("/db/idoris.sqlite3"),
            Some(std::path::Path::new("/state")),
            &resolved,
            Some(7),
            &[],
        )
        .unwrap();
        assert_eq!(snapshot.components_dir, resolved.to_string_lossy());
        assert_eq!(snapshot.db_path, "/db/idoris.sqlite3");
        assert_eq!(snapshot.state_dir.as_deref(), Some("/state"));
        assert_eq!(snapshot.allocated_budget_bytes, Some(7));
        // 给它符号链接本身，发布的就是这个字符串（解析是 `components::canonical_components_dir` 的事，而且只在启动时做一次）。
        // 再解析一次的实现会在这里把链接换成真实目录，这条断言就红。
        assert_eq!(
            launch_snapshot(std::path::Path::new("/db"), None, &link, None, &[])
                .unwrap()
                .components_dir,
            link.to_string_lossy()
        );
        // 发布时**不再**做 I/O：一个根本不存在的路径也原样发布（调用方负责给 canonical 的）。
        let ghost = std::path::Path::new("/definitely/not/there");
        assert_eq!(
            launch_snapshot(std::path::Path::new("/db"), None, ghost, None, &[])
                .unwrap()
                .components_dir,
            "/definitely/not/there"
        );
    }

    /// L11：发现文件是 UTF-8 JSON，路径要**原样**写进去。不是合法 UTF-8 的路径（unix 的路径是任意字节）此前被 `to_string_lossy` 悄悄把坏字节换成
    /// U+FFFD，发布出去的 `launch` 指向另一个不存在的位置，没有任何报错。现在是启动失败，说明点名是哪个路径。三个路径各试一次，
    /// 每一次另外两个都是好的，所以失败只可能来自被试的那一个。（不用真的建这样的文件：macOS 的 APFS 不允许非 UTF-8 的文件名，`Path` 本身可以由字节构造。）
    #[cfg(unix)]
    #[test]
    fn a_launch_path_that_is_not_utf8_is_a_startup_failure_naming_it_never_a_silently_rewritten_path()
     {
        use std::os::unix::ffi::OsStrExt;
        let bad = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/tmp/idoris-\xff\xfe-dir"));
        assert!(bad.to_str().is_none());
        let good = std::path::Path::new("/good");
        let plans: [readiness::UpstreamPlan; 0] = [];

        let error = launch_snapshot(bad, Some(good), good, None, &plans).unwrap_err();
        assert!(error.contains("数据库路径"), "{error}");
        assert!(error.contains("UTF-8"), "{error}");
        let error = launch_snapshot(good, Some(bad), good, None, &plans).unwrap_err();
        assert!(error.contains("状态目录"), "{error}");
        let error = launch_snapshot(good, Some(good), bad, None, &plans).unwrap_err();
        assert!(error.contains("组件目录"), "{error}");
        // 没有状态目录（`None`）不是错误；三个都是好的就成功，原样发布。
        let snapshot = launch_snapshot(good, None, good, None, &plans).unwrap();
        assert_eq!(snapshot.state_dir, None);
        assert_eq!(snapshot.db_path, "/good");
    }

    /// 勘误十二（5）、§2.7.8：**加锁、读卡、发布给 launcher 的 `launch.components_dir` 是同一个路径**。加载进行到一半（目录已经打开、锁还没拿）
    /// 时部署把 `current` 这个符号链接切到另一个目录：
    /// - 锁：挂钩在「已打开」与「已加锁」两个阶段看到的目录都是 canonical 的那一个，不是符号链接，也不是切过去的那个；
    /// - 读卡：读到的是原来那个目录里的卡，不是链接此刻指向的目录里的；
    /// - 发布：快照里的 `components_dir` 就是这个 canonical 路径（再解析一次的实现会拿到切过去的那个）。
    #[cfg(unix)]
    #[test]
    fn the_lock_the_card_reads_and_the_published_components_dir_are_one_and_the_same_path() {
        use std::cell::RefCell;

        let root = tempfile::tempdir().unwrap();
        let card = |id: &str| {
            include_str!("../../../../config/components/omlx.yaml").replacen(
                "id: omlx",
                &format!("id: {id}"),
                1,
            )
        };
        let dir_a = root.path().join("a");
        let dir_b = root.path().join("b");
        for (dir, id) in [(&dir_a, "card-a"), (&dir_b, "card-b")] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("card.yaml"), card(id)).unwrap();
        }
        let link = root.path().join("current");
        std::os::unix::fs::symlink(&dir_a, &link).unwrap();
        let canonical_a = std::fs::canonicalize(&dir_a).unwrap();
        let canonical_b = std::fs::canonicalize(&dir_b).unwrap();

        let seen = RefCell::new(Vec::new());
        let hook = |phase: components::LoadPhase, dir: &std::path::Path| {
            seen.borrow_mut().push((phase, dir.to_path_buf()));
            if phase == components::LoadPhase::Opened {
                // 部署此刻把 `current` 切到另一个目录。
                std::fs::remove_file(&link).unwrap();
                std::os::unix::fs::symlink(&dir_b, &link).unwrap();
            }
        };
        let (components_dir, cards) = load_serve_components(&link, |canonical| {
            components::load_components_locked_with_hook(
                canonical,
                false,
                std::time::Duration::from_secs(5),
                Some(&hook),
            )
        })
        .unwrap();

        // 链接此刻确实指向另一个目录：这个测试里「各指各的」是真的会发生的。
        assert_eq!(std::fs::canonicalize(&link).unwrap(), canonical_b);
        // 锁：打开与加锁用的都是 canonical 路径。
        assert_eq!(
            *seen.borrow(),
            vec![
                (components::LoadPhase::Opened, canonical_a.clone()),
                (components::LoadPhase::Locked, canonical_a.clone()),
            ]
        );
        // 读卡：读到的是原来那个目录里的卡。
        assert_eq!(
            cards
                .iter()
                .map(|card| card.provider.id.as_str())
                .collect::<Vec<_>>(),
            ["card-a"]
        );
        // 发布：交给快照的路径就是它，快照原样发布。
        assert_eq!(components_dir, canonical_a);
        assert_ne!(components_dir, canonical_b);
        let snapshot = launch_snapshot(
            std::path::Path::new("/db/idoris.sqlite3"),
            None,
            &components_dir,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(snapshot.components_dir, canonical_a.to_string_lossy());
    }

    /// 路径解析失败是启动失败（点名 `IDORIS_COMPONENTS_DIR` 与路径，不退回绝对路径），而且不会去加载；相对路径解析成绝对的 canonical 路径。
    #[test]
    fn a_components_dir_that_cannot_be_resolved_is_a_startup_failure_and_nothing_is_loaded() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        let error = failed_message(
            load_serve_components(&missing, |_| {
                panic!("nothing may be loaded when the directory cannot be resolved")
            })
            .unwrap_err(),
        );
        assert!(error.starts_with("无法加载组件目录"), "{error}");
        assert!(error.contains("IDORIS_COMPONENTS_DIR"), "{error}");
        assert!(error.contains(&missing.display().to_string()), "{error}");
        // 一个相对路径：解析成绝对的 canonical 路径（相对 cwd），不是原样保留；加载收到的也是它。
        let (relative, _) = load_serve_components(std::path::Path::new("."), |canonical| {
            assert_eq!(canonical, std::fs::canonicalize(".").unwrap());
            Ok(Vec::new())
        })
        .unwrap();
        assert!(relative.is_absolute());
        assert_eq!(relative, std::fs::canonicalize(".").unwrap());
        // 加载失败也是启动失败，说明里带着原始路径。
        let error = failed_message(
            load_serve_components(std::path::Path::new("."), |_| {
                Err(components::LoadError::DirLocked {
                    dir: "x".to_string(),
                    waited_ms: 7,
                })
            })
            .unwrap_err(),
        );
        assert!(error.starts_with("无法加载组件目录"), "{error}");
    }

    fn failed_message(error: ServeLoadError) -> String {
        match error {
            ServeLoadError::Failed(message) => message,
            ServeLoadError::Cancelled => panic!("expected a load failure, got a cancellation"),
        }
    }

    /// H1：等组件目录锁的时候被停止信号打断，不是加载失败：它有自己的结果（`run` 以退出码 0 退出），不带「启动失败」的说明。
    #[test]
    fn a_cancelled_wait_for_the_components_lock_is_not_a_load_failure() {
        let result = load_serve_components(std::path::Path::new("."), |_| {
            Err(components::LoadError::Cancelled)
        });
        assert!(
            matches!(result, Err(ServeLoadError::Cancelled)),
            "{result:?}"
        );
    }

    #[cfg(unix)]
    fn process_alive(pid: u32) -> bool {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout);
        let stat = stat.trim();
        !stat.is_empty() && !stat.starts_with('Z')
    }

    /// Forced-stop path: a task that never finishes (a stuck graceful stop)
    /// still owns a local runtime process group. Dropping the runtime the way
    /// `main` does must reap it, unlike `process::exit`.
    #[cfg(unix)]
    #[test]
    fn dropping_runtime_after_stuck_task_reaps_local_runtime_children() {
        use idoris_upstream::{LocalRuntimeKind, LocalRuntimeLaunch, ManagedRuntimeProcess};
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-runtime.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 60\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let launch = LocalRuntimeLaunch::new(
            LocalRuntimeKind::MlxLmServer,
            &script,
            dir.path().join("model"),
            18999,
        )
        .unwrap();

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let process = ManagedRuntimeProcess::spawn(&launch).unwrap();
            tx.send(process.id().unwrap()).unwrap();
            let _owned = process;
            std::future::pending::<()>().await;
        });
        let pid = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(process_alive(pid));

        stop_runtime(runtime, std::time::Duration::from_secs(2));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while process_alive(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "runtime child {pid} survived runtime drop"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn allocated_budget_env_preserves_absence_zero_and_exact_bytes_and_rejects_invalid_values() {
        assert_eq!(parse_allocated_budget(None).unwrap(), None);
        for (raw, expected) in [
            ("0", 0),
            ("2000000002", 2_000_000_002),
            ("18446744073709551615", u64::MAX),
        ] {
            assert_eq!(
                parse_allocated_budget(Some(raw.as_ref())).unwrap(),
                Some(expected)
            );
        }
        for raw in ["", "-1", "1.5", "GB", "18446744073709551616"] {
            assert!(
                parse_allocated_budget(Some(raw.as_ref()))
                    .unwrap_err()
                    .contains(ALLOCATED_BUDGET_ENV)
            );
        }
    }

    #[test]
    fn launcher_token_validation_never_echoes_secret() {
        let secret = "A".repeat(64);
        let error = AdminSessionToken::from_launcher_secret(secret.as_bytes()).unwrap_err();
        let rendered = error.to_string();
        assert!(!rendered.contains(&secret));
        assert!(!rendered.contains("Bearer"));
    }

    #[test]
    fn launcher_token_frame_is_bounded_and_newline_terminated() {
        let secret = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mut valid = secret.to_vec();
        valid.push(b'\n');
        let token = read_admin_token(&mut valid.as_slice()).unwrap();
        assert!(token.matches(std::str::from_utf8(secret).unwrap()));

        let mut wrong_terminator = secret.to_vec();
        wrong_terminator.push(b'X');
        for invalid in [secret[..63].to_vec(), secret.to_vec(), wrong_terminator] {
            let error = read_admin_token(&mut invalid.as_slice()).unwrap_err();
            assert!(!error.contains(std::str::from_utf8(secret).unwrap()));
        }
    }

    #[test]
    fn launcher_token_read_timeout_is_bounded_and_sanitized() {
        let error = read_admin_token_with_timeout(
            || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                Err("SECRET_SENTINEL".to_string())
            },
            std::time::Duration::from_millis(10),
        )
        .unwrap_err();
        assert_eq!(error, "等待 launcher Admin session token 超时");
        assert!(!error.contains("SECRET_SENTINEL"));
    }

    /// H1：`serve --admin-token-stdin` 等 token 的时候被停止信号打断，在一个轮询间隔之内放弃，不等 10 秒的读超时；没取消时照常返回 token。
    #[test]
    fn the_admin_token_wait_can_be_cancelled_and_otherwise_reads_the_token() {
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let started = std::time::Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(150));
                cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            read_admin_token_or_cancel(
                || {
                    std::thread::sleep(std::time::Duration::from_secs(30));
                    Err("never".to_string())
                },
                std::time::Duration::from_secs(4),
                &|| cancelled.load(std::sync::atomic::Ordering::SeqCst),
            )
        });
        assert!(matches!(result, Ok(None)), "cancelled is not an error");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "gave up promptly, not at the 4 s limit: {:?}",
            started.elapsed()
        );
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let token = read_admin_token_or_cancel(
            || {
                AdminSessionToken::from_launcher_secret(secret.as_bytes())
                    .map_err(|e| e.to_string())
            },
            std::time::Duration::from_secs(5),
            &|| false,
        )
        .unwrap()
        .unwrap_or_else(|| panic!("not cancelled: the token"));
        assert!(token.matches(secret));
    }

    #[tokio::test]
    async fn admin_status_transport_rejects_error_body_redirect_and_oversize() {
        let token = AdminSessionToken::from_launcher_secret(
            b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap();

        let error_server = MockServer::start().await;
        let sentinel = "UPSTREAM_SECRET_SENTINEL";
        Mock::given(method("GET"))
            .and(path("/admin/api/v1/status"))
            .respond_with(ResponseTemplate::new(401).set_body_string(sentinel))
            .mount(&error_server)
            .await;
        let error_bind =
            AdminBindConfig::parse(Some(&error_server.address().port().to_string())).unwrap();
        let error = fetch_admin_resource(error_bind, &token, cli::AdminResource::Status)
            .await
            .unwrap_err();
        assert!(error.contains("HTTP 401"));
        assert!(!error.contains(sentinel));
        assert!(!error.contains(token.expose_secret()));

        let redirect_target = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/admin/api/v1/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "unexpected": true
            })))
            .expect(0)
            .mount(&redirect_target)
            .await;
        let redirect_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/admin/api/v1/status"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", redirect_target.uri()),
            )
            .mount(&redirect_server)
            .await;
        let redirect_bind =
            AdminBindConfig::parse(Some(&redirect_server.address().port().to_string())).unwrap();
        let error = fetch_admin_resource(redirect_bind, &token, cli::AdminResource::Status)
            .await
            .unwrap_err();
        assert!(error.contains("HTTP 302"));
        redirect_target.verify().await;

        let large_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/admin/api/v1/status"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![
                b'x';
                MAX_ADMIN_RESPONSE_BYTES
                    + 1
            ]))
            .mount(&large_server)
            .await;
        let large_bind =
            AdminBindConfig::parse(Some(&large_server.address().port().to_string())).unwrap();
        assert_eq!(
            fetch_admin_resource(large_bind, &token, cli::AdminResource::Status)
                .await
                .unwrap_err(),
            "Admin 响应过大"
        );
    }

    #[tokio::test]
    async fn bound_servers_serve_both_surfaces_and_stop_on_injected_signal() {
        let data_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let data_port = data_listener.local_addr().unwrap().port();
        let admin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let admin_port = admin_listener.local_addr().unwrap().port();
        let token = AdminSessionToken::mint();
        let secret = token.expose_secret().to_string();
        let signal = CancellationToken::new();
        let signal_wait = signal.clone();
        let task = tokio::spawn(serve_bound(
            data_listener,
            admin_listener,
            AppState::default(),
            token,
            async move { signal_wait.cancelled().await },
        ));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let health = client
            .get(format!("http://127.0.0.1:{data_port}/health"))
            .send()
            .await
            .unwrap();
        assert!(health.status().is_success());
        let health: serde_json::Value = health.json().await.unwrap();
        let admin = client
            .get(format!("http://127.0.0.1:{admin_port}/admin/api/v1/status"))
            .header("authorization", format!("Bearer {secret}"))
            .send()
            .await
            .unwrap();
        assert!(admin.status().is_success());
        let admin: serde_json::Value = admin.json().await.unwrap();
        assert_eq!(health["instance_id"], admin["instance_id"]);
        let data_admin = client
            .get(format!("http://127.0.0.1:{data_port}/admin/api/v1/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(data_admin.status(), reqwest::StatusCode::NOT_FOUND);

        signal.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    async fn bind_pair() -> (tokio::net::TcpListener, tokio::net::TcpListener, u16, u16) {
        let data = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let admin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (data_port, admin_port) = (
            data.local_addr().unwrap().port(),
            admin.local_addr().unwrap().port(),
        );
        (data, admin, data_port, admin_port)
    }

    /// Blocking `GET /health` over a raw socket, to be called from the (blocking-thread) serving hook.
    fn blocking_health_status_line(port: u16) -> std::io::Result<String> {
        use std::io::{Read, Write};
        let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream =
            std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_secs(5))?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        Ok(response.lines().next().unwrap_or_default().to_string())
    }

    /// 接口规范 §2.7.3「何时写」第（c）条：钩子（发现文件的发布）运行时，`/health` 已经能答。
    /// 钩子本身就在阻塞线程里对数据面发一个真实的 `GET /health`。本测试跑在单线程运行时上：若钩子**同步地**先于
    /// 服务运行（直接在运行时线程上调用），它会占住运行时线程，这个请求拿不到应答。它钉不住更细的次序：
    /// 钩子经 `spawn_blocking` 先于两个 serve future 的第一次 poll 启动时，请求仍会被答复。这个次序由
    /// `serve_bound_with_hooks` 里 `select!` 的 `biased` 排列保证。
    #[tokio::test]
    async fn serving_hook_runs_only_once_health_can_answer() {
        let (data, admin, data_port, _admin_port) = bind_pair().await;
        let seen = Arc::new(std::sync::Mutex::new(None));
        let hook_seen = seen.clone();
        let signal = CancellationToken::new();
        let signal_wait = signal.clone();
        let task = tokio::spawn(serve_bound_with_hooks(
            data,
            admin,
            AppState::default(),
            AdminSessionToken::mint(),
            async move { signal_wait.cancelled().await },
            ServeHooks {
                on_serving: Some(Box::new(move || {
                    *hook_seen.lock().unwrap() = Some(blocking_health_status_line(data_port));
                    Ok(())
                })),
            },
        ));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while seen.lock().unwrap().is_none() {
            assert!(std::time::Instant::now() < deadline, "hook never ran");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        signal.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let status_line = seen.lock().unwrap().take().unwrap().unwrap();
        assert!(status_line.starts_with("HTTP/1.1 200"), "{status_line}");
    }

    /// 钩子失败（发现文件写不了）= 启动失败：两个监听器都停下，错误原样带出去，退出码由调用方定为 1。
    #[tokio::test]
    async fn a_failing_serving_hook_stops_both_servers_and_surfaces_its_error() {
        let (data, admin, data_port, _admin_port) = bind_pair().await;
        let state = AppState::default();
        let our_instance_id = state.instance_id.clone();
        let signal = CancellationToken::new();
        let signal_wait = signal.clone();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            serve_bound_with_hooks(
                data,
                admin,
                state,
                AdminSessionToken::mint(),
                async move { signal_wait.cancelled().await },
                ServeHooks {
                    on_serving: Some(Box::new(|| {
                        Err("发现文件不可用（write_failed）".to_string())
                    })),
                },
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("a failing hook must end the serve loop on its own"));
        assert_eq!(result.unwrap_err(), "发现文件不可用（write_failed）");
        // 我们这个实例不再应答。不能断言「端口一定拒绝连接」：端口一释放，机器上别的进程（比如并行的测试）
        // 随时可能把它重新绑走；所以只要求「没有应答，或应答的不是我们的 instance_id」。
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        if let Ok(response) = client
            .get(format!("http://127.0.0.1:{data_port}/health"))
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await
        {
            let body: serde_json::Value = response.json().await.unwrap_or_default();
            assert_ne!(
                body["instance_id"],
                serde_json::json!(our_instance_id),
                "the failed instance must not keep serving"
            );
        }
    }

    /// 信号比发布来得更早：`serve_bound_with_hooks` 返回之前必须等发布走完，调用方随后的清理才不会和
    /// 一个还在写的后台线程赛跑。
    #[tokio::test]
    async fn a_signal_arriving_during_the_hook_still_waits_for_the_hook_to_finish() {
        let (data, admin, _data_port, _admin_port) = bind_pair().await;
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook_finished = finished.clone();
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook_started = started.clone();
        let signal = CancellationToken::new();
        let signal_wait = signal.clone();
        let task = tokio::spawn(serve_bound_with_hooks(
            data,
            admin,
            AppState::default(),
            AdminSessionToken::mint(),
            async move { signal_wait.cancelled().await },
            ServeHooks {
                on_serving: Some(Box::new(move || {
                    hook_started.store(true, std::sync::atomic::Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    hook_finished.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                })),
            },
        ));
        while !started.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        signal.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            finished.load(std::sync::atomic::Ordering::SeqCst),
            "serve_bound_with_hooks returned while the hook was still running"
        );
    }

    /// 接口规范 §2.10.6：Admin 监听器用的是共享的 token 槽。另一个任务（登记会话里的 `set_admin_token`）替换它之后，
    /// 同一个监听器（没有重建）上旧 token 立即 401、新 token 200。
    #[tokio::test]
    async fn the_admin_listener_follows_a_replaced_shared_token() {
        let (data, admin, _data_port, admin_port) = bind_pair().await;
        let old = AdminSessionToken::mint();
        let old_secret = old.expose_secret().to_string();
        let shared = SharedAdminToken::new(old);
        let signal = CancellationToken::new();
        let signal_wait = signal.clone();
        let task = tokio::spawn(serve_bound_with_hooks(
            data,
            admin,
            AppState::default(),
            shared.clone(),
            async move { signal_wait.cancelled().await },
            ServeHooks::default(),
        ));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let status_with = |secret: String| {
            let client = client.clone();
            async move {
                client
                    .get(format!("http://127.0.0.1:{admin_port}/admin/api/v1/status"))
                    .header("authorization", format!("Bearer {secret}"))
                    .send()
                    .await
                    .unwrap()
                    .status()
            }
        };
        let new = AdminSessionToken::mint();
        let new_secret = new.expose_secret().to_string();
        assert!(status_with(old_secret.clone()).await.is_success());
        assert_eq!(
            status_with(new_secret.clone()).await,
            reqwest::StatusCode::UNAUTHORIZED
        );

        shared.replace(new);

        assert_eq!(
            status_with(old_secret).await,
            reqwest::StatusCode::UNAUTHORIZED,
            "the old token is dead the moment the slot is replaced"
        );
        assert!(status_with(new_secret).await.is_success());
        signal.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    /// 没有钩子时和以前完全一样：信号之前一直服务，信号之后干净退出。
    #[tokio::test]
    async fn without_a_hook_serve_bound_with_hooks_behaves_like_the_plain_serve() {
        let (data, admin, data_port, _admin_port) = bind_pair().await;
        let signal = CancellationToken::new();
        let signal_wait = signal.clone();
        let task = tokio::spawn(serve_bound_with_hooks(
            data,
            admin,
            AppState::default(),
            AdminSessionToken::mint(),
            async move { signal_wait.cancelled().await },
            ServeHooks::default(),
        ));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let health = client
            .get(format!("http://127.0.0.1:{data_port}/health"))
            .send()
            .await
            .unwrap();
        assert!(health.status().is_success());
        signal.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

#[cfg(test)]
mod bind_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn bind_host_is_ip_literal_only_and_rejects_wildcards() {
        assert_eq!(parse_bind_host(None).unwrap(), BIND_HOST);
        assert_eq!(
            parse_bind_host(Some("100.64.0.5")).unwrap(),
            "100.64.0.5".parse::<IpAddr>().unwrap()
        );
        assert!(parse_bind_host(Some("localhost")).is_err());
        assert!(parse_bind_host(Some("0.0.0.0")).is_err());
        assert!(parse_bind_host(Some("::")).is_err());
        assert!(parse_bind_host(Some("192.168.1.20")).is_err());
        assert!(parse_bind_host(Some("8.8.8.8")).is_err());
        assert!(parse_bind_host(Some("fd7a:115c:a1e0::1")).is_ok());
    }

    #[test]
    fn non_loopback_requires_active_key_and_never_allows_dev_no_key() {
        let remote: IpAddr = "100.64.0.5".parse().unwrap();
        assert!(
            validate_bind_authority(BIND_HOST, idoris_contracts::DeployMode::Tenant, true, false)
                .is_ok()
        );
        assert!(
            validate_bind_authority(remote, idoris_contracts::DeployMode::Personal, false, true)
                .is_ok()
        );
        assert!(
            validate_bind_authority(remote, idoris_contracts::DeployMode::Personal, false, false)
                .is_err()
        );
        assert!(
            validate_bind_authority(remote, idoris_contracts::DeployMode::Personal, true, true)
                .is_err()
        );
        assert!(
            validate_bind_authority(remote, idoris_contracts::DeployMode::Tenant, false, true)
                .is_err()
        );
    }
}
