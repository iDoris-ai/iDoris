//! 常驻服务首次自动配置：空目录生成托管卡并绑定已安装的推荐模型；推荐模型没装就不绑；
//! 目录里已经有托管卡则不重跑。
//!
//! 不起 `idoris` 进程、不拉起 oMLX。家目录、模型目录和可执行文件都注入到 `OmlxSetup`：
//! 显式可执行文件不走 codesign（与 `setup_omlx_flows` 相同）。catalog 用仓库里的 `config/catalog.yaml`。
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/ports.rs"]
mod ports;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use http_body_util::BodyExt;
use idoris_recommender::chat_recommendation::{GIB, MODEL_8B};
use idoris_router::setup_omlx::{OmlxSetup, configure_managed_omlx_if_absent};
use ports::free_port;
use serde_json::Value;
use tempfile::TempDir;
use tower::util::ServiceExt;

/// 16–48 GiB 档的默认推荐是 8B，且按这份内存放得下。
const RAM_BYTES: u64 = 32 * GIB;

struct Rig {
    root: TempDir,
}

impl Rig {
    fn new() -> Self {
        let rig = Self {
            root: TempDir::new().unwrap(),
        };
        std::fs::create_dir_all(rig.home()).unwrap();
        rig
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn components(&self) -> PathBuf {
        self.root.path().join("data").join("components")
    }

    fn marker(&self) -> PathBuf {
        self.root.path().join("executed")
    }

    /// 假的 `omlx-cli`：一执行就记一行。显式路径不校验签名。
    fn fake_executable(&self) -> PathBuf {
        let dir = self.root.path().join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("omlx-cli");
        std::fs::write(
            &exe,
            format!(
                "#!/bin/sh\necho ran >> '{}'\n[ \"$1\" = --version ] && echo 0.6.4-fake || exit 9\n",
                self.marker().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        exe
    }

    fn setup(&self) -> OmlxSetup {
        // 托管端口从测试的私有端口区间里取一个（`support/ports.rs`），不占用默认的 19000，避免和别的托管测试抢端口。
        let port = free_port();
        OmlxSetup::new(Some(self.home()))
            .with_explicit_executable(self.fake_executable())
            .with_managed_port_range(port..=port)
    }

    fn install(&self, id: &str) {
        let dir = self.home().join(".omlx/models").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), "{}").unwrap();
        std::fs::write(dir.join("model.safetensors"), b"w").unwrap();
    }

    fn card(&self) -> Value {
        let raw = std::fs::read_to_string(self.components().join("omlx.yaml")).unwrap();
        serde_yaml::from_str(&raw).unwrap()
    }
}

fn catalog() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config/catalog.yaml")
}

fn runs(marker: &Path) -> usize {
    std::fs::read_to_string(marker)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_dir_writes_a_managed_card_and_binds_daily_to_the_installed_recommendation() {
    let rig = Rig::new();
    rig.install(MODEL_8B);
    let started = Instant::now();
    let outcome = configure_managed_omlx_if_absent(
        &rig.setup(),
        &rig.components(),
        Some(&catalog()),
        Some(RAM_BYTES),
    )
    .await;
    let elapsed = started.elapsed();
    eprintln!("first config elapsed: {elapsed:?}");
    assert!(
        elapsed.as_secs() < 10,
        "写卡不应接近内核 60 秒就绪时限，实际 {elapsed:?}"
    );
    assert!(outcome.ran);
    assert_eq!(outcome.daily_unbound_reason, None);
    assert_eq!(runs(&rig.marker()), 1, "只问了一次 --version，没有拉起引擎");
    let card = rig.card();
    assert!(card["extensions"]["idoris_managed"].is_object());
    assert_eq!(card["load_policy"]["mode"], "on_demand");
    assert_eq!(card["extensions"]["idoris_role_models"]["daily"], MODEL_8B);
    assert!(
        card["extensions"]["idoris_role_models"]
            .get("deep")
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_uninstalled_recommendation_is_not_bound_and_health_shows_the_reason() {
    let rig = Rig::new();
    let outcome = configure_managed_omlx_if_absent(
        &rig.setup(),
        &rig.components(),
        Some(&catalog()),
        Some(RAM_BYTES),
    )
    .await;
    assert!(outcome.ran);
    assert_eq!(
        outcome.daily_unbound_reason.as_deref(),
        Some("model_not_installed")
    );
    let card = rig.card();
    assert!(card["extensions"]["idoris_managed"].is_object());
    assert!(card["extensions"].get("idoris_role_models").is_none());
    assert!(
        card["extensions"]["idoris_role_models"]
            .get("deep")
            .is_none()
    );

    let state = idoris_router::AppState {
        daily_unbound_reason: outcome.daily_unbound_reason,
        ..Default::default()
    };
    let response = idoris_router::build_app(state)
        .oneshot(
            axum::http::Request::builder()
                .uri("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["daily_unbound_reason"], "model_not_installed");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_existing_managed_card_is_left_alone() {
    let rig = Rig::new();
    rig.install(MODEL_8B);
    let first = configure_managed_omlx_if_absent(
        &rig.setup(),
        &rig.components(),
        Some(&catalog()),
        Some(RAM_BYTES),
    )
    .await;
    assert!(first.ran);
    assert_eq!(
        first
            .log
            .as_deref()
            .map(|l| l.starts_with("首次配置已写好")),
        Some(true),
        "{:?}",
        first.log
    );
    let before = std::fs::read(rig.components().join("omlx.yaml")).unwrap();
    std::fs::remove_file(rig.marker()).unwrap();
    let second = configure_managed_omlx_if_absent(
        &rig.setup(),
        &rig.components(),
        Some(&catalog()),
        Some(RAM_BYTES),
    )
    .await;
    assert!(!second.ran);
    assert_eq!(second.daily_unbound_reason, None);
    assert_eq!(second.log, None);
    assert_eq!(runs(&rig.marker()), 0);
    assert_eq!(
        std::fs::read(rig.components().join("omlx.yaml")).unwrap(),
        before
    );
}

#[tokio::test]
async fn health_omits_the_reason_when_daily_was_not_left_unbound() {
    let response = idoris_router::build_app(idoris_router::AppState::default())
        .oneshot(
            axum::http::Request::builder()
                .uri("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(json.get("daily_unbound_reason").is_none());
}

/// 找不到 `omlx-cli` 时首次配置失败：只给一行日志和原因，不建组件目录（托管卡要求找到并校验可执行文件）。
/// 显式路径只看它、不回退，所以本机装没装 oMLX.app 都一样。
#[tokio::test(flavor = "multi_thread")]
async fn without_an_omlx_executable_nothing_is_written_and_startup_goes_on() {
    let rig = Rig::new();
    rig.install(MODEL_8B);
    let setup = OmlxSetup::new(Some(rig.home()))
        .with_explicit_executable(rig.root.path().join("missing").join("omlx-cli"))
        .with_managed_port_range({
            let port = free_port();
            port..=port
        });
    let outcome = configure_managed_omlx_if_absent(
        &setup,
        &rig.components(),
        Some(&catalog()),
        Some(RAM_BYTES),
    )
    .await;
    assert!(outcome.ran);
    assert!(outcome.log.is_some());
    assert!(outcome.daily_unbound_reason.is_some());
    assert!(!rig.components().exists(), "没有写任何东西");
}

/// 目录里有用户自己的（非托管）`omlx.yaml` 或改过的 `subscription.yaml` 时，首次配置一个字节都不写，
/// 也不跑 setup；原因报在 `daily_unbound_reason` 里。导入来的旧组件目录就是这种情况（#673 评审 B1）。
#[tokio::test(flavor = "multi_thread")]
async fn unmanaged_cards_already_in_the_dir_are_never_overwritten() {
    let user_omlx = "# USER-EDIT\nid: omlx\nendpoint: http://127.0.0.1:9777\n";
    let user_sub = "# USER-EDIT subscription\n";
    for files in [
        vec![("omlx.yaml", user_omlx), ("subscription.yaml", user_sub)],
        vec![("subscription.yaml", user_sub)],
        vec![("omlx.yaml", user_omlx)],
    ] {
        let rig = Rig::new();
        rig.install(MODEL_8B);
        std::fs::create_dir_all(rig.components()).unwrap();
        for (name, body) in &files {
            std::fs::write(rig.components().join(name), body).unwrap();
        }
        let outcome = configure_managed_omlx_if_absent(
            &rig.setup(),
            &rig.components(),
            Some(&catalog()),
            Some(RAM_BYTES),
        )
        .await;
        assert!(!outcome.ran, "{files:?}");
        assert_eq!(
            outcome.daily_unbound_reason.as_deref(),
            Some("unmanaged_cards_present"),
            "{files:?}"
        );
        assert_eq!(runs(&rig.marker()), 0, "{files:?}");
        for (name, body) in &files {
            assert_eq!(
                std::fs::read_to_string(rig.components().join(name)).unwrap(),
                *body,
                "{name} 被改了"
            );
        }
        let names: Vec<_> = std::fs::read_dir(rig.components())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), files.len(), "多写了文件：{names:?}");
    }
}
