//! 把 Agent24 安装根里的旧状态拷进新的 `data_dir`（D1，旧状态导入）。
//!
//! 只在旧根目录存在，且 `data_dir` 里还没有 `idoris.sqlite3` 和 `components/` 时动手。
//! 库用只读连接 `VACUUM INTO` 到同级临时文件（WAL 一并进来）；当前代组件卡和
//! `device.json` 也先落到同级临时路径，三项都就绪后再 rename。失败时清掉临时文件和
//! 本次已经改名的成品，把 `Err` 交给调用方记日志。

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

const DB_FILE: &str = "idoris.sqlite3";
const DB_TMP: &str = ".idoris.sqlite3.import-tmp";
const COMPONENTS_DIR: &str = "components";
const COMPONENTS_TMP: &str = ".components.import-tmp";
const CLOUD_TIER_DIR: &str = "cloud-tier";
const DEVICE_FILE: &str = "device.json";
const DEVICE_TMP: &str = ".device.json.import-tmp";

/// 一次导入的结果。源里没有的项不是失败，对应标志为 `false`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportOutcome {
    /// 没拷任何东西。字符串给调用方打日志。
    Skipped(&'static str),
    /// 三项各自是否已经出现在 `data_dir`。
    Imported {
        db: bool,
        components: bool,
        cloud_device: bool,
    },
}

/// `$HOME/Library/Application Support/Agent24/idoris`。
pub fn default_legacy_root(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("Agent24")
        .join("idoris")
}

/// 把 `legacy_root` 里的库、当前代组件卡、云层设备凭证导入 `data_dir`。
///
/// 旧根不存在，或 `data_dir` 已经有 `idoris.sqlite3` / `components/`，返回 [`ImportOutcome::Skipped`]。
/// 某一项拷贝或改名失败返回 `Err`，不留下这次的半成品。
pub fn import_legacy_once(legacy_root: &Path, data_dir: &Path) -> io::Result<ImportOutcome> {
    let db_final = data_dir.join(DB_FILE);
    let components_final = data_dir.join(COMPONENTS_DIR);
    if path_exists(&db_final) || path_exists(&components_final) {
        return Ok(ImportOutcome::Skipped("数据目录已有库或组件目录"));
    }
    if !legacy_root.is_dir() {
        return Ok(ImportOutcome::Skipped("旧目录不存在"));
    }

    fs::create_dir_all(data_dir)?;
    // 临时名带进程号：同一个空 data_dir 上并发起两个进程时，各写各的临时文件，互不丢弃对方的半成品。
    let pid = std::process::id();
    let db_tmp = data_dir.join(format!("{DB_TMP}.{pid}"));
    let components_tmp = data_dir.join(format!("{COMPONENTS_TMP}.{pid}"));
    let device_dir = data_dir.join(CLOUD_TIER_DIR);
    let device_tmp = device_dir.join(format!("{DEVICE_TMP}.{pid}"));
    let device_final = device_dir.join(DEVICE_FILE);
    let mut rollback = Rollback::arm([db_tmp.clone(), components_tmp.clone(), device_tmp.clone()]);

    // `installation.json` 坏了、指向的目录不在了：只是不导组件卡，库照样导入。否则这次失败后
    // 启动会建出空库，以后每次都走 Skipped，旧库再也导不进来。
    let components_src = locate_components(legacy_root).ok().flatten();
    let db = stage_db(&legacy_root.join("data").join(DB_FILE), &db_tmp)?;
    let components = stage_components(components_src.as_deref(), &components_tmp)?;
    let cloud_device = stage_device(
        &legacy_root
            .join("data")
            .join(CLOUD_TIER_DIR)
            .join(DEVICE_FILE),
        &device_dir,
        &device_tmp,
    )?;

    if db {
        match publish_file(&mut rollback, &db_tmp, &db_final) {
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                return Ok(ImportOutcome::Skipped("另一个进程已经导入"));
            }
            other => other?,
        }
    }
    if components {
        publish(&mut rollback, &components_tmp, &components_final)?;
    }
    if cloud_device {
        publish_file(&mut rollback, &device_tmp, &device_final)?;
    }
    rollback.commit();
    Ok(ImportOutcome::Imported {
        db,
        components,
        cloud_device,
    })
}

fn stage_db(src: &Path, tmp: &Path) -> io::Result<bool> {
    if !src.is_file() {
        return Ok(false);
    }
    discard(tmp);
    vacuum_into(src, tmp)?;
    Ok(true)
}

fn stage_components(src: Option<&Path>, tmp: &Path) -> io::Result<bool> {
    let Some(src) = src else {
        return Ok(false);
    };
    discard(tmp);
    copy_regular_tree(src, tmp)?;
    Ok(true)
}

fn stage_device(src: &Path, dir: &Path, tmp: &Path) -> io::Result<bool> {
    if !src.is_file() {
        return Ok(false);
    }
    fs::create_dir_all(dir)?;
    set_mode(dir, 0o700)?;
    discard(tmp);
    fs::copy(src, tmp)?;
    set_mode(tmp, 0o600)?;
    Ok(true)
}

/// 文件不覆盖已有的目标：`hard_link` 在目标存在时返回 `AlreadyExists`，然后删掉临时名。
fn publish_file(rollback: &mut Rollback, from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    rollback.track(to);
    discard(from);
    Ok(())
}

fn publish(rollback: &mut Rollback, from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    rollback.track(to);
    Ok(())
}

/// 只读打开源库。`VACUUM INTO` 走 SQLite 自己的读路径，WAL 里还没 checkpoint 的页也会进新文件。
fn vacuum_into(src: &Path, dest: &Path) -> io::Result<()> {
    let conn =
        Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(io_err)?;
    let quoted = sql_quote(dest)?;
    conn.execute(&format!("VACUUM INTO {quoted}"), [])
        .map_err(io_err)?;
    Ok(())
}

fn sql_quote(path: &Path) -> io::Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "数据库路径不是 UTF-8"))?;
    Ok(format!("'{}'", text.replace('\'', "''")))
}

/// `installation.json` 的 `components_dir`。文件不在、字段空着，或者目录不在旧根下面，返回 `None`。
fn locate_components(legacy_root: &Path) -> io::Result<Option<PathBuf>> {
    let installation = legacy_root.join("installation.json");
    if !installation.is_file() {
        return Ok(None);
    }
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&installation)?)
        .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
    let Some(text) = value
        .get("components_dir")
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(None);
    };
    if text.is_empty() {
        return Ok(None);
    }
    let raw = Path::new(text);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        legacy_root.join(raw)
    };
    let root = fs::canonicalize(legacy_root)?;
    match fs::canonicalize(&candidate) {
        Ok(real) if real.starts_with(&root) && real != root => Ok(Some(real)),
        Ok(_) => Ok(None),
        Err(err) if outside_legacy(&root, legacy_root, &candidate) => {
            let _ = err;
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

fn outside_legacy(root_canon: &Path, legacy_root: &Path, candidate: &Path) -> bool {
    let lexical = normalize_lexical(candidate);
    let legacy_lexical = normalize_lexical(legacy_root);
    let inside = (lexical.starts_with(root_canon) || lexical.starts_with(&legacy_lexical))
        && lexical != root_canon
        && lexical != legacy_lexical;
    !inside
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 整代目录：普通文件原样拷，符号链接和其他非常规文件跳过，不跟着链接走。
fn copy_regular_tree(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir(dst)?;
    copy_children(src, dst)
}

fn copy_children(src: &Path, dst: &Path) -> io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            fs::create_dir(&target)?;
            copy_children(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::symlink_metadata(path)?.permissions();
        perms.set_mode(mode);
        fs::set_permissions(path, perms)?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn discard(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || meta.is_file() {
        let _ = fs::remove_file(path);
    } else if meta.is_dir() {
        let _ = fs::remove_dir_all(path);
    }
}

fn io_err(err: rusqlite::Error) -> io::Error {
    io::Error::other(err)
}

/// 失败时删掉本次的临时路径和已经 rename 到位的成品，让下次还能再导。
struct Rollback {
    active: bool,
    paths: Vec<PathBuf>,
}

impl Rollback {
    fn arm(paths: [PathBuf; 3]) -> Self {
        Self {
            active: true,
            paths: paths.into(),
        }
    }

    fn track(&mut self, path: &Path) {
        self.paths.push(path.to_path_buf());
    }

    fn commit(mut self) {
        self.active = false;
    }
}

impl Drop for Rollback {
    fn drop(&mut self) {
        if self.active {
            for path in self.paths.iter().rev() {
                discard(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn mode_bits(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn write_source_db(path: &Path, value: &str, wal: bool) -> Option<Connection> {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        if wal {
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.pragma_update(None, "wal_autocheckpoint", 0i64)
                .unwrap();
        }
        conn.execute("CREATE TABLE kept(v TEXT NOT NULL)", [])
            .unwrap();
        conn.execute("INSERT INTO kept(v) VALUES (?1)", [value])
            .unwrap();
        if wal { Some(conn) } else { None }
    }

    fn kept_value(path: &Path) -> String {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.query_row("SELECT v FROM kept", [], |row| row.get(0))
            .unwrap()
    }

    fn write_installation(legacy: &Path, components_dir: Option<&Path>) {
        let body = json!({
            "version": "0.7.3",
            "components_dir": components_dir.map(|path| path.to_str().unwrap().to_owned()),
            "desired_running": false
        });
        fs::write(
            legacy.join("installation.json"),
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn default_legacy_root_is_agent24_idoris() {
        let home = Path::new("/Users/doris");
        assert_eq!(
            default_legacy_root(home),
            PathBuf::from("/Users/doris/Library/Application Support/Agent24/idoris")
        );
    }

    #[test]
    fn empty_data_dir_imports_db_components_and_device() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy");
        let data_dir = root.path().join("data");
        let generation = legacy.join("instances").join("gen-a");
        fs::create_dir_all(generation.join("nested")).unwrap();
        fs::write(generation.join("omlx.yaml"), "daily: kept\n").unwrap();
        fs::write(generation.join("nested").join("card.yaml"), "card\n").unwrap();
        std::os::unix::fs::symlink("omlx.yaml", generation.join("link.yaml")).unwrap();
        std::os::unix::fs::symlink(root.path(), generation.join("outside-link")).unwrap();
        write_source_db(&legacy.join("data").join(DB_FILE), "from-db", false);
        write_installation(&legacy, Some(&generation));
        fs::create_dir_all(legacy.join("data").join(CLOUD_TIER_DIR)).unwrap();
        fs::write(
            legacy.join("data").join(CLOUD_TIER_DIR).join(DEVICE_FILE),
            b"{\"device\":1}",
        )
        .unwrap();
        fs::write(legacy.join("operations.json"), b"nope").unwrap();
        fs::write(legacy.join("run.lock"), b"nope").unwrap();
        fs::create_dir_all(legacy.join("state")).unwrap();
        fs::write(legacy.join("state").join("fence"), b"nope").unwrap();
        fs::create_dir_all(legacy.join("run")).unwrap();
        fs::write(legacy.join("run").join("pid"), b"nope").unwrap();

        let outcome = import_legacy_once(&legacy, &data_dir).unwrap();
        assert_eq!(
            outcome,
            ImportOutcome::Imported {
                db: true,
                components: true,
                cloud_device: true,
            }
        );
        assert_eq!(kept_value(&data_dir.join(DB_FILE)), "from-db");
        assert_eq!(
            fs::read_to_string(data_dir.join(COMPONENTS_DIR).join("omlx.yaml")).unwrap(),
            "daily: kept\n"
        );
        assert_eq!(
            fs::read_to_string(
                data_dir
                    .join(COMPONENTS_DIR)
                    .join("nested")
                    .join("card.yaml")
            )
            .unwrap(),
            "card\n"
        );
        assert!(!data_dir.join(COMPONENTS_DIR).join("link.yaml").exists());
        assert!(!data_dir.join(COMPONENTS_DIR).join("outside-link").exists());
        let device = data_dir.join(CLOUD_TIER_DIR).join(DEVICE_FILE);
        assert_eq!(fs::read(&device).unwrap(), b"{\"device\":1}");
        assert_eq!(mode_bits(&device), 0o600);
        assert_eq!(mode_bits(&data_dir.join(CLOUD_TIER_DIR)), 0o700);
        assert!(!data_dir.join("operations.json").exists());
        assert!(!data_dir.join("run.lock").exists());
        assert!(!data_dir.join("state").exists());
        assert!(!data_dir.join("run").exists());
        assert!(legacy.join("data").join(DB_FILE).is_file());
        assert!(legacy.join("operations.json").is_file());
        assert!(!data_dir.join(DB_TMP).exists());
        assert!(!data_dir.join(COMPONENTS_TMP).exists());
    }

    #[test]
    fn skips_when_data_dir_already_has_db() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy");
        let data_dir = root.path().join("data");
        write_source_db(&legacy.join("data").join(DB_FILE), "from-legacy", false);
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join(DB_FILE), b"already").unwrap();

        let outcome = import_legacy_once(&legacy, &data_dir).unwrap();
        assert_eq!(outcome, ImportOutcome::Skipped("数据目录已有库或组件目录"));
        assert_eq!(fs::read(data_dir.join(DB_FILE)).unwrap(), b"already");
        assert!(!data_dir.join(COMPONENTS_DIR).exists());
    }

    #[test]
    fn skips_when_legacy_root_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let outcome =
            import_legacy_once(&root.path().join("missing"), &root.path().join("data")).unwrap();
        assert_eq!(outcome, ImportOutcome::Skipped("旧目录不存在"));
        assert!(!root.path().join("data").exists());
    }

    #[test]
    fn missing_installation_imports_only_the_db() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy");
        let data_dir = root.path().join("data");
        write_source_db(&legacy.join("data").join(DB_FILE), "only-db", false);

        let outcome = import_legacy_once(&legacy, &data_dir).unwrap();
        assert_eq!(
            outcome,
            ImportOutcome::Imported {
                db: true,
                components: false,
                cloud_device: false,
            }
        );
        assert_eq!(kept_value(&data_dir.join(DB_FILE)), "only-db");
        assert!(!data_dir.join(COMPONENTS_DIR).exists());
        assert!(!data_dir.join(CLOUD_TIER_DIR).exists());
    }

    /// 评审 B1：installation.json 指向旧根里一个已经不在的目录，库仍要导进来（否则以后永远 Skipped）。
    #[test]
    fn dangling_components_dir_still_imports_the_db() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy");
        let data_dir = root.path().join("data");
        write_source_db(&legacy.join("data").join(DB_FILE), "kept", false);
        write_installation(&legacy, Some(&legacy.join("instances").join("gone")));

        let outcome = import_legacy_once(&legacy, &data_dir).unwrap();
        assert_eq!(
            outcome,
            ImportOutcome::Imported {
                db: true,
                components: false,
                cloud_device: false,
            }
        );
        assert_eq!(kept_value(&data_dir.join(DB_FILE)), "kept");
    }

    /// 评审 B1：installation.json 不是合法 JSON，同样只是不导组件卡。
    #[test]
    fn unreadable_installation_still_imports_the_db() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy");
        let data_dir = root.path().join("data");
        write_source_db(&legacy.join("data").join(DB_FILE), "kept", false);
        fs::write(legacy.join("installation.json"), b"{not json").unwrap();

        let outcome = import_legacy_once(&legacy, &data_dir).unwrap();
        assert!(matches!(outcome, ImportOutcome::Imported { db: true, .. }));
    }

    /// 评审 B2：发布时目标库已被另一个进程放好，不覆盖它，也不留下自己的临时文件。
    #[test]
    fn an_existing_target_db_is_not_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let tmp = data_dir.join("tmp-db");
        let target = data_dir.join(DB_FILE);
        fs::write(&tmp, b"mine").unwrap();
        fs::write(&target, b"theirs").unwrap();
        let mut rollback = Rollback::arm([tmp.clone(), tmp.clone(), tmp.clone()]);

        let err = publish_file(&mut rollback, &tmp, &target).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        drop(rollback);
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
        assert!(!tmp.exists());
    }

    #[test]
    fn components_dir_outside_legacy_root_is_skipped() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy");
        let outside = root.path().join("outside");
        let data_dir = root.path().join("data");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("omlx.yaml"), b"foreign").unwrap();
        write_source_db(&legacy.join("data").join(DB_FILE), "kept", false);
        write_installation(&legacy, Some(&outside));

        let outcome = import_legacy_once(&legacy, &data_dir).unwrap();
        assert_eq!(
            outcome,
            ImportOutcome::Imported {
                db: true,
                components: false,
                cloud_device: false,
            }
        );
        assert_eq!(kept_value(&data_dir.join(DB_FILE)), "kept");
        assert!(!data_dir.join(COMPONENTS_DIR).exists());
        assert_eq!(fs::read(outside.join("omlx.yaml")).unwrap(), b"foreign");
    }

    #[test]
    fn wal_source_keeps_uncheckpointed_rows() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy");
        let data_dir = root.path().join("data");
        let db_path = legacy.join("data").join(DB_FILE);
        let writer = write_source_db(&db_path, "from-wal", true).unwrap();
        let wal = PathBuf::from(format!("{}-wal", db_path.display()));
        assert!(wal.is_file());
        assert!(fs::metadata(&wal).unwrap().len() > 0);

        let outcome = import_legacy_once(&legacy, &data_dir).unwrap();
        assert_eq!(
            outcome,
            ImportOutcome::Imported {
                db: true,
                components: false,
                cloud_device: false,
            }
        );
        assert_eq!(kept_value(&data_dir.join(DB_FILE)), "from-wal");
        drop(writer);
    }
}
