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
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn_guarded().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(format!("{SECRET}\n").as_bytes()).unwrap();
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
