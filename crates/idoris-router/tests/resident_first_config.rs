//! 常驻服务首次自动配置：空目录生成托管卡并绑定已安装的推荐模型；推荐模型没装就不绑；
//! 目录里已经有托管卡则不重跑。
//!
//! 不起 `idoris` 进程、不拉起 oMLX。家目录、模型目录和可执行文件都注入到 `OmlxSetup`：
//! 显式可执行文件不走 codesign（与 `setup_omlx_flows` 相同）。catalog 用仓库里的 `config/catalog.yaml`。
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/ports.rs"]
mod ports;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use http_body_util::BodyExt;
use idoris_recommender::chat_recommendation::{GIB, MODEL_8B};
use idoris_router::setup_omlx::{
    EMBED_MODEL, OmlxSetup, bind_embed_if_absent, configure_managed_omlx_if_absent,
};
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

// ---------------------------------------------------------------------------------------------
// 嵌入模型的自动绑定（`bind_embed_if_absent`）
// ---------------------------------------------------------------------------------------------

/// 目录里每个文件的名字与内容。
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

/// 一次常驻启动里写卡的两步，顺序与 `bin/idoris.rs` 的 `run()` 一致。
async fn start_up(rig: &Rig) -> (Option<String>, Option<String>) {
    let setup = rig.setup();
    let outcome = configure_managed_omlx_if_absent(
        &setup,
        &rig.components(),
        Some(&catalog()),
        Some(RAM_BYTES),
    )
    .await;
    assert!(rig.components().join("omlx.yaml").exists(), "{outcome:?}");
    (
        outcome.daily_unbound_reason,
        bind_embed_if_absent(&setup, &rig.components()),
    )
}

/// 首次配置：`embed` 绑没绑上与 `daily` 绑没绑上互不影响，四种组合都成立。
#[tokio::test(flavor = "multi_thread")]
async fn first_config_binds_embed_exactly_when_the_model_is_installed_whatever_daily_does() {
    for (daily, embed) in [(true, true), (false, true), (true, false), (false, false)] {
        let rig = Rig::new();
        if daily {
            rig.install(MODEL_8B);
        }
        if embed {
            rig.install(EMBED_MODEL);
        }
        let (daily_reason, log) = start_up(&rig).await;
        assert_eq!(
            daily_reason.as_deref(),
            (!daily).then_some("model_not_installed"),
            "daily={daily} embed={embed}"
        );
        let main = rig.card();
        assert_eq!(
            main["extensions"]["idoris_role_models"]["daily"].as_str(),
            daily.then_some(MODEL_8B)
        );
        let companion = rig.components().join("omlx-embed.yaml");
        assert_eq!(companion.exists(), embed, "daily={daily} embed={embed}");
        assert_eq!(log.is_some(), embed, "{log:?}");
        if embed {
            let card: Value =
                serde_yaml::from_str(&std::fs::read_to_string(&companion).unwrap()).unwrap();
            assert_eq!(card["provider"]["id"], "omlx-embed");
            assert_eq!(card["endpoint"], main["endpoint"]);
            assert_eq!(
                card["extensions"]["idoris_role_models"],
                serde_json::json!({"embed": "bge-m3-mlx-fp16"})
            );
            assert!(card["extensions"].get("idoris_managed").is_none());
        }
    }
}

/// 以前就配置好的目录，后来装上了模型：补绑只新增伴生卡，别的文件逐字节不变；再启动一次什么都不做。
#[tokio::test(flavor = "multi_thread")]
async fn a_later_start_adds_only_the_companion_card_and_then_has_nothing_to_do() {
    let rig = Rig::new();
    rig.install(MODEL_8B);
    assert_eq!(start_up(&rig).await, (None, None));
    // 用户改过主卡（注释、格式）也原样保留。
    let main = rig.components().join("omlx.yaml");
    let text = std::fs::read_to_string(&main).unwrap();
    std::fs::write(&main, format!("# USER-EDIT\n{text}")).unwrap();
    std::fs::write(rig.components().join("notes.txt"), "mine").unwrap();
    let before = files(&rig.components());

    rig.install(EMBED_MODEL);
    let log = bind_embed_if_absent(&rig.setup(), &rig.components()).unwrap();
    assert!(log.starts_with("已自动绑定 embed"), "{log}");
    let mut after = files(&rig.components());
    let companion = after.remove("omlx-embed.yaml").unwrap();
    assert_eq!(after, before);
    let companion: Value = serde_yaml::from_slice(&companion).unwrap();
    assert_eq!(companion["endpoint"], rig.card()["endpoint"]);
    // 没有留下暂存目录。
    assert_eq!(
        std::fs::read_dir(rig.components().parent().unwrap())
            .unwrap()
            .count(),
        1
    );

    let bound = files(&rig.components());
    assert_eq!(bind_embed_if_absent(&rig.setup(), &rig.components()), None);
    assert_eq!(files(&rig.components()), bound);
}

/// 只认 `bge-m3-mlx-fp16`：装的是别的嵌入模型、或者它只下载了一半，都保持未绑定。
#[tokio::test(flavor = "multi_thread")]
async fn another_embedding_model_or_a_half_downloaded_one_is_not_bound() {
    let rig = Rig::new();
    rig.install("bge-m3-mlx-8bit");
    rig.install(EMBED_MODEL);
    let model = rig.home().join(".omlx/models").join(EMBED_MODEL);
    std::fs::write(model.join("model.safetensors.incomplete"), b"w").unwrap();
    assert_eq!(start_up(&rig).await.1, None);
    assert!(!rig.components().join("omlx-embed.yaml").exists());
    // 对照：下载完成之后就绑上。
    std::fs::remove_file(model.join("model.safetensors.incomplete")).unwrap();
    assert!(bind_embed_if_absent(&rig.setup(), &rig.components()).is_some());
    assert!(rig.components().join("omlx-embed.yaml").exists());
}

/// 已有别的卡绑了 `embed`、伴生卡文件已在（哪怕它没绑 `embed`）、主卡不是 iDoris 托管的：都不写。
#[tokio::test(flavor = "multi_thread")]
async fn an_existing_embed_binding_a_companion_file_or_an_unmanaged_card_is_left_alone() {
    for case in ["bound", "companion_file", "unmanaged"] {
        let rig = Rig::new();
        start_up(&rig).await;
        rig.install(EMBED_MODEL);
        let mut other = rig.card();
        other["extensions"]
            .as_object_mut()
            .unwrap()
            .remove("idoris_managed");
        let name = match case {
            "bound" => {
                other["provider"]["id"] = "mine".into();
                other["load_policy"] = serde_json::json!(
                    {"mode": "resident", "keepalive": {"pinned": true}, "admission": "coexist"}
                );
                other["extensions"]["idoris_role_models"] =
                    serde_json::json!({"embed": "my-embedder"});
                "mine.yaml"
            }
            "companion_file" => {
                other["provider"]["id"] = "omlx-embed".into();
                "omlx-embed.yaml"
            }
            _ => "omlx.yaml",
        };
        std::fs::write(
            rig.components().join(name),
            serde_yaml::to_string(&other).unwrap(),
        )
        .unwrap();
        idoris_router::components::load_components(&rig.components(), false).unwrap();
        let before = files(&rig.components());
        assert_eq!(
            bind_embed_if_absent(&rig.setup(), &rig.components()),
            None,
            "{case}"
        );
        assert_eq!(files(&rig.components()), before, "{case}");
    }
}

/// 目录锁正被别的 setup 拿着：不等，这次跳过；锁放掉之后下一次启动就补上。
#[tokio::test(flavor = "multi_thread")]
async fn a_held_directory_lock_skips_the_binding_instead_of_waiting() {
    let rig = Rig::new();
    start_up(&rig).await;
    rig.install(EMBED_MODEL);
    let before = files(&rig.components());
    let lock = idoris_router::setup_engine::lock_out_dir(&rig.components()).unwrap();
    let log = bind_embed_if_absent(&rig.setup(), &rig.components()).unwrap();
    assert!(log.contains("正被占用"), "{log}");
    assert_eq!(files(&rig.components()), before);
    drop(lock);
    assert!(bind_embed_if_absent(&rig.setup(), &rig.components()).is_some());
    assert!(rig.components().join("omlx-embed.yaml").exists());
}

/// 带着托管声明、但不是 loopback 的卡不归引擎管理器管：endpoint 仍取真正托管的那张。
#[tokio::test(flavor = "multi_thread")]
async fn the_companion_follows_the_card_the_engine_manager_actually_manages() {
    let rig = Rig::new();
    start_up(&rig).await;
    rig.install(EMBED_MODEL);
    let mut lan = rig.card();
    lan["provider"]["id"] = "a-lan".into();
    lan["provider"]["locality"] = "lan".into();
    lan["endpoint"] = "http://127.0.0.1:1".into();
    std::fs::write(
        rig.components().join("a-lan.yaml"),
        serde_yaml::to_string(&lan).unwrap(),
    )
    .unwrap();
    let log = bind_embed_if_absent(&rig.setup(), &rig.components()).unwrap();
    let companion: Value = serde_yaml::from_str(
        &std::fs::read_to_string(rig.components().join("omlx-embed.yaml")).expect(&log),
    )
    .unwrap();
    assert_eq!(companion["endpoint"], rig.card()["endpoint"]);
}

/// 写不成只有一行日志，目录原样。这里用一张指向目录之外的符号链接卡：加载器读得了，`write_added` 的整体核对拒绝。
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_write_is_only_a_log_line_and_changes_nothing() {
    let rig = Rig::new();
    start_up(&rig).await;
    rig.install(EMBED_MODEL);
    let mut other = rig.card();
    other["provider"]["id"] = "outside".into();
    other["extensions"]
        .as_object_mut()
        .unwrap()
        .remove("idoris_managed");
    let outside = rig.root.path().join("outside.yaml");
    std::fs::write(&outside, serde_yaml::to_string(&other).unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, rig.components().join("outside.yaml")).unwrap();
    let before = files(&rig.components());
    let log = bind_embed_if_absent(&rig.setup(), &rig.components()).unwrap();
    assert!(log.contains("没有写成（validation_failed）"), "{log}");
    assert_eq!(files(&rig.components()), before);
}
