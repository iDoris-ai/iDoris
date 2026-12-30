//! D1 常驻服务形式：`idoris serve --port <n> --data-dir <abs> --launch-secret-stdin`。
//!
//! 按 Agent24 内核的方式起进程：清空环境，只留 `PATH`、`HOME`、`TMPDIR`、`LANG`（另故意设一个指向别处的 `IDORIS_PORT`，
//! 断言它不生效），stdin 写一行启动密钥后关闭。没有组件目录（空目录启动），不拉起任何引擎。
//!
//! 空目录启动会先跑首次自动配置：找到并校验了 oMLX 的 `omlx-cli` 就生成托管卡、随后拉起引擎。测试的 `HOME` 是临时目录，
//! `~/Applications` 下没有 oMLX；系统级的 `/Applications/oMLX.app` 无法靠 `HOME` 挡住，所以本机装了它时主用例跳过
//! （否则会拉起真实的 oMLX），没装时（CI）首次配置失败只记日志、不建组件目录，断言原样成立。
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/child_guard.rs"]
mod child_guard;
#[path = "support/ports.rs"]
mod ports;
#[path = "support/startup_wait.rs"]
mod startup_wait;

use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use child_guard::{ChildGuard, SpawnGuarded};
use idoris_contracts::common::PrivacyClass;
use idoris_tenancy::virtual_key::VirtualKeySecret;
use idoris_tenancy::virtual_key::store::{VirtualKeyScope, VirtualKeyStore};
use ports::free_port;
use tempfile::TempDir;

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const WRONG: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const STORED_KEY: &str = "idk_cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

struct Fixture {
    _root: TempDir,
    exe: PathBuf,
    data_dir: PathBuf,
    home: PathBuf,
}

/// 可执行文件拷到临时目录，旁边放随包的 `config/`（catalog、routing-policy）；常驻服务形式只认这里。
fn fixture() -> Fixture {
    let root = TempDir::new().unwrap();
    let bin = root.path().join("bin");
    fs::create_dir_all(bin.join("config")).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_idoris"), bin.join("idoris")).unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
    for file in ["routing-policy.yaml", "catalog.yaml"] {
        fs::copy(repo.join(file), bin.join("config").join(file)).unwrap();
    }
    let data_dir = root.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let exe = bin.join("idoris");
    startup_wait::warm_exec(&exe);
    Fixture {
        _root: root,
        exe,
        data_dir,
        home,
    }
}

/// 库里事先放一把 virtual key：导入的旧 key 在新形式下仍然有效。
fn seed_stored_key(data_dir: &Path) {
    let store = VirtualKeyStore::open(data_dir.join("idoris.sqlite3")).unwrap();
    let secret = VirtualKeySecret::parse(STORED_KEY).unwrap();
    store
        .insert_active(
            "vk_resident_test",
            secret.hash(),
            &VirtualKeyScope {
                owner: "resident-test".into(),
                tenant_id: None,
                allowed_privacy: vec![PrivacyClass::LocalOnly],
                allowed_roles: vec!["fast".into()],
                budget_ref: None,
                expires_at_ms: None,
                admin_scopes: Vec::new(),
            },
        )
        .unwrap();
}

fn spawn(fixture: &Fixture, port: u16, decoy_port: u16) -> ChildGuard {
    spawn_with(fixture, port, decoy_port, &[], SECRET)
}

fn spawn_with(
    fixture: &Fixture,
    port: u16,
    decoy_port: u16,
    extra: &[&str],
    secret: &str,
) -> ChildGuard {
    let mut command = Command::new(&fixture.exe);
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &fixture.home)
        .env("TMPDIR", std::env::temp_dir())
        .env("LANG", "en_US.UTF-8")
        // 旧形式会读这些；常驻服务形式必须不看它们。
        .env("IDORIS_PORT", decoy_port.to_string())
        .env("IDORIS_DEV_NO_KEY", "1")
        .current_dir(&fixture.data_dir)
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--data-dir",
            fixture.data_dir.to_str().unwrap(),
            "--launch-secret-stdin",
        ])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn_guarded().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(format!("{secret}\n").as_bytes()).unwrap();
    drop(stdin);
    child
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn wait_health(child: &mut ChildGuard, port: u16) -> serde_json::Value {
    let deadline = Instant::now() + startup_wait::startup_observe_limit();
    loop {
        if let Ok(response) = client()
            .get(format!("http://127.0.0.1:{port}/health"))
            .timeout(startup_wait::HTTP_PROBE_TIMEOUT)
            .send()
            .await
            && response.status() == reqwest::StatusCode::OK
        {
            return response.json().await.unwrap();
        }
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!("resident serve exited early ({status}): {stderr}");
        }
        assert!(Instant::now() < deadline, "health readiness timed out");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn status_of(port: u16, path: &str, bearer: Option<&str>) -> u16 {
    let mut request = client()
        .get(format!("http://127.0.0.1:{port}{path}"))
        .timeout(Duration::from_secs(5));
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn resident_serve_uses_one_port_and_the_launch_secret_on_both_planes() {
    if Path::new(idoris_upstream::omlx::engine::SYSTEM_APP_EXECUTABLE).exists() {
        eprintln!(
            "skipped: {} exists, so first-run setup would write a managed card and start the real oMLX",
            idoris_upstream::omlx::engine::SYSTEM_APP_EXECUTABLE
        );
        return;
    }
    let fixture = fixture();
    seed_stored_key(&fixture.data_dir);
    let port = free_port();
    let decoy = loop {
        let candidate = free_port();
        if candidate != port {
            break candidate;
        }
    };
    let mut child = spawn(&fixture, port, decoy);
    let health = wait_health(&mut child, port).await;
    assert_eq!(health["service"], "idoris");
    assert_eq!(
        health["contract_version"],
        idoris_contracts::CONTRACT_VERSION
    );
    assert_eq!(
        health["dev_no_key_enabled"], false,
        "IDORIS_DEV_NO_KEY 不生效"
    );
    // `IDORIS_PORT` 指向的端口上没有任何东西在听。
    assert!(
        client()
            .get(format!("http://127.0.0.1:{decoy}/health"))
            .timeout(Duration::from_millis(500))
            .send()
            .await
            .is_err()
    );

    // 数据面：启动密钥与库里的 virtual key 都认；没有、错的都是 401。
    assert_eq!(status_of(port, "/v1/models", Some(SECRET)).await, 200);
    assert_eq!(status_of(port, "/v1/models", Some(STORED_KEY)).await, 200);
    assert_eq!(status_of(port, "/v1/models", None).await, 401);
    assert_eq!(status_of(port, "/v1/models", Some(WRONG)).await, 401);

    // Admin 在同一端口的 /admin 下，只认启动密钥。
    let status = "/admin/api/v1/status";
    assert_eq!(status_of(port, status, Some(SECRET)).await, 200);
    assert_eq!(status_of(port, status, None).await, 401);
    assert_eq!(status_of(port, status, Some(WRONG)).await, 401);
    assert_eq!(status_of(port, status, Some(STORED_KEY)).await, 401);
    // /admin 前缀下没有的路径走 Admin 的 404（不落到数据面的鉴权或回退）。
    assert_eq!(status_of(port, "/admin/nope", None).await, 404);
    assert_eq!(status_of(port, "/admin/", None).await, 200);

    // 不写发现文件、不建组件目录；SIGTERM 走优雅停止，退出码 0。
    assert!(!fixture.data_dir.join("components").exists());
    assert!(fixture.data_dir.join("idoris.sqlite3").exists());
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_malformed_launch_secret_is_a_usage_error_without_echoing_it() {
    let fixture = fixture();
    let port = free_port();
    let mut command = Command::new(&fixture.exe);
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &fixture.home)
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--data-dir",
            fixture.data_dir.to_str().unwrap(),
            "--launch-secret-stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn_guarded().unwrap();
    let leaked = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(format!("{leaked}\n").as_bytes());
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("--launch-secret-stdin"), "{stderr}");
    assert!(!stderr.contains(leaked), "{stderr}");
}

/// 首次配置写出的那种托管主卡，端口由测试给。
fn write_managed_card(fixture: &Fixture, port: u16) -> PathBuf {
    let components = fixture.data_dir.join("components");
    fs::create_dir_all(&components).unwrap();
    let mut card: serde_json::Value =
        serde_yaml::from_str(include_str!("../../../config/components/omlx.yaml")).unwrap();
    card["endpoint"] = format!("http://127.0.0.1:{port}").into();
    card["extensions"] = serde_json::json!({
        "_degradation": "test",
        "idoris_managed": {"engine": "omlx", "mode": "auto"},
    });
    fs::write(
        components.join("omlx.yaml"),
        serde_yaml::to_string(&card).unwrap(),
    )
    .unwrap();
    components
}

fn install_embed_model(fixture: &Fixture) {
    let dir = fixture.home.join(".omlx/models/bge-m3-mlx-fp16");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config.json"), "{}").unwrap();
    fs::write(dir.join("model.safetensors"), b"w").unwrap();
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn stop(child: ChildGuard) -> String {
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    stderr
}

async fn embed_binding(port: u16) -> serde_json::Value {
    let roles: serde_json::Value = client()
        .get(format!("http://127.0.0.1:{port}/admin/api/v1/roles"))
        .bearer_auth(SECRET)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    roles
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["role"] == "embed")
        .unwrap()["bound_model"]
        .clone()
}

/// 常驻启动会给已有的托管卡补上嵌入伴生卡。启动密钥故意给错：进程在拉起引擎之前就以用法错误退出，
/// 所以本机装没装真的 oMLX 都不会被拉起。
#[test]
fn a_resident_start_adds_the_embed_companion_to_an_existing_managed_card() {
    let fixture = fixture();
    let components = write_managed_card(&fixture, free_port());
    install_embed_model(&fixture);
    let main = fs::read(components.join("omlx.yaml")).unwrap();
    let child = spawn_with(&fixture, free_port(), free_port(), &[], "not-a-secret");
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("已自动绑定 embed"), "{stderr}");
    assert_eq!(names(&components), ["omlx-embed.yaml", "omlx.yaml"]);
    assert_eq!(fs::read(components.join("omlx.yaml")).unwrap(), main);
}

/// 补绑在读卡之前做完：同一次启动里 `GET roles` 就报告了绑定。本机装了真的 oMLX 时跳过（同本文件的主用例）。
#[tokio::test]
async fn the_embed_companion_is_loaded_by_the_very_start_that_added_it() {
    if Path::new(idoris_upstream::omlx::engine::SYSTEM_APP_EXECUTABLE).exists() {
        eprintln!("skipped: the real oMLX is installed and would be started");
        return;
    }
    let fixture = fixture();
    write_managed_card(&fixture, free_port());
    install_embed_model(&fixture);
    let port = free_port();
    let mut child = spawn(&fixture, port, free_port());
    // 引擎没装：门控降级放行之后才有完整的 Admin。
    let deadline = Instant::now() + startup_wait::startup_observe_limit();
    while wait_health(&mut child, port).await["phase"] != "degraded"
        || status_of(port, "/admin/api/v1/roles", Some(SECRET)).await != 200
    {
        assert!(Instant::now() < deadline, "the gate never opened");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(embed_binding(port).await, "bge-m3-mlx-fp16");
    stop(child);
}

/// `--test-isolated`，空的数据目录：旧状态在、模型也装好了，仍然不导入、不写卡；`/health` 是 200，启动密钥与 Admin 照常。
#[tokio::test]
async fn test_isolated_imports_nothing_and_configures_nothing() {
    let fixture = fixture();
    install_embed_model(&fixture);
    let legacy = fixture
        .home
        .join("Library/Application Support/Agent24/idoris/data");
    fs::create_dir_all(&legacy).unwrap();
    seed_stored_key(&legacy);
    let port = free_port();
    let mut child = spawn_with(&fixture, port, free_port(), &["--test-isolated"], SECRET);
    let health = wait_health(&mut child, port).await;
    assert_eq!(health["status"], "ok");
    assert_eq!(health["phase"], "degraded", "{health}");
    assert_eq!(health["ready"], false);
    assert_eq!(health["upstreams"], serde_json::json!([]));
    assert!(health.get("daily_unbound_reason").is_none(), "{health}");
    assert_eq!(status_of(port, "/v1/models", Some(SECRET)).await, 200);
    assert_eq!(status_of(port, "/v1/models", None).await, 401);
    assert_eq!(
        status_of(port, "/v1/models", Some(STORED_KEY)).await,
        401,
        "旧库没有导入"
    );
    assert_eq!(embed_binding(port).await, serde_json::Value::Null);
    let stderr = stop(child);
    assert!(
        stderr.contains("测试隔离模式（--test-isolated）"),
        "{stderr}"
    );
    assert!(!fixture.data_dir.join("components").exists());
    assert!(fixture.data_dir.join("idoris.sqlite3").exists());
}

/// `--test-isolated`，组件目录里已有托管卡和常驻的伴生卡：不拉起、不探测，请求也不转发（卡指向的端口上一个连接都没有），
/// 目录原样。
#[tokio::test]
async fn test_isolated_ignores_the_cards_and_never_connects_to_their_endpoint() {
    let fixture = fixture();
    let engine = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    engine.set_nonblocking(true).unwrap();
    let components = write_managed_card(&fixture, engine.local_addr().unwrap().port());
    install_embed_model(&fixture);
    let main = fs::read_to_string(components.join("omlx.yaml")).unwrap();
    let mut resident: serde_json::Value = serde_yaml::from_str(&main).unwrap();
    resident["provider"]["id"] = "resident".into();
    resident["load_policy"] = serde_json::json!(
        {"mode": "resident", "keepalive": {"pinned": true}, "admission": "coexist"}
    );
    resident["extensions"] =
        serde_json::json!({"_degradation": "test", "idoris_role_models": {"daily": "m"}});
    fs::write(
        components.join("resident.yaml"),
        serde_yaml::to_string(&resident).unwrap(),
    )
    .unwrap();

    let port = free_port();
    let mut child = spawn_with(&fixture, port, free_port(), &["--test-isolated"], SECRET);
    let health = wait_health(&mut child, port).await;
    assert_eq!(health["upstreams"], serde_json::json!([]));
    for (path, body) in [
        (
            "/v1/embeddings",
            serde_json::json!({"model": "idoris/embed", "input": "hi"}),
        ),
        (
            "/v1/chat/completions",
            serde_json::json!({"model": "idoris/daily", "messages": [{"role": "user", "content": "hi"}]}),
        ),
    ] {
        let status = client()
            .post(format!("http://127.0.0.1:{port}{path}"))
            .bearer_auth(SECRET)
            .json(&body)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, 503, "{path}");
    }
    stop(child);
    // 连接会留在监听队列里：全程一个都没有。
    assert_eq!(
        engine.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(names(&components), ["omlx.yaml", "resident.yaml"]);
    assert_eq!(
        fs::read_to_string(components.join("omlx.yaml")).unwrap(),
        main
    );
}
