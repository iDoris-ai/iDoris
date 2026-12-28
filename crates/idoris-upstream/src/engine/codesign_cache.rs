//! 签名校验结果的缓存（owner 2026-12-28）：`codesign --verify --strict` 对 oMLX.app（约 4.6 万个文件、1.7 GB）要做全量哈希，
//! 空闲时约 6 秒、占近 4 个核，机器忙时会超过时限。完整校验通过之后，对 bundle 做一次 `lstat` 遍历，记下每个条目的身份与属性
//! （清单）；下次发现同一个 bundle 时先遍历比对，**完全一致**才跳过 `--verify --strict`。`codesign -d` 读 Team ID 很快，每次照做。
//!
//! # 威胁模型（owner 2026-12-28 拍板：接受「不防同一用户」的风险）
//!
//! 清单防的是两件事：**其他用户**改动 bundle 或伪造清单（清单目录 0700、文件 0600、读的时候核对属主与权限；别的用户写不进来），
//! 以及 bundle **被意外改动**（oMLX 升级、磁盘或复制损坏、被别的工具改过）。依据是 `ctime`：文件的内容、权限、属主、链接数一变，
//! 内核就把 `ctime` 设成当前时间，`utimes` 改不回去；换一个文件会得到新的 inode 与新的 `ctime`；增删条目会改变条目集合与所在目录的
//! `mtime`/`ctime`。所以「这次遍历与一份可信的清单完全一致」说明 bundle 相对那次完整校验没有变过。
//!
//! **不防以同一用户身份运行的恶意程序**：它改得了 bundle，也改得了状态目录里的清单（把新的 dev、inode、mtime、ctime 写进去，团队与
//! 工具路径填期望值），磁盘上的清单没有签名，也没有只有 iDoris 才能写的绑定。接受这一点的理由：这样的程序本来就能直接读 oMLX 的
//! key、聊天记录和 iDoris 的状态目录，跳过一次签名校验并不给它更多东西。注意 `codesign -d` 只读出签名里记的 Team ID，**不校验
//! 哈希**：改过的 Mach-O 照样打出原来的团队，所以命中清单时内容是否被改过，只靠上面的属性比对。也**不防 root**（改系统时钟、
//! 直接写块设备、换文件系统都绕得过 `ctime`；能这样做的人本来也能替换 `/usr/bin/codesign`）。
//!
//! 清单存放在 iDoris 自己的状态目录里（[`SIGNATURE_CACHE_DIR`]，0700），文件 0600、原子写入（临时文件加改名）。读的时候属主不是
//! 当前用户、权限比 0600 宽、不是普通文件、格式不对、版本不对，一律当作没有缓存。

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};

use super::fsutil::{effective_uid, ensure_private_dir};

/// 清单目录在状态目录下的名字：`<状态目录>/engines-codesign/`，与 `engines-owned/`、`logs/` 同级。
pub const SIGNATURE_CACHE_DIR: &str = "engines-codesign";

/// 清单格式的版本：字段或语义变了就加一，旧清单自动作废（重新完整校验）。
const FORMAT: u64 = 1;
/// 读清单的大小上限：4.6 万个条目约 6 MB，留足余量；更大的当作损坏。
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
/// 清单文件名（百分号编码的 bundle 路径）太长就不缓存：文件名有 255 字节的上限。
const MAX_NAME_BYTES: usize = 200;

/// 一个条目（或 bundle 根目录本身，路径是 `.`）的身份与属性，都取自 `lstat`（不跟随符号链接）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    /// 相对 bundle 根目录的路径。
    path: String,
    /// `f` 普通文件、`d` 目录、`l` 符号链接、`o` 其他。
    kind: char,
    size: u64,
    mode: u32,
    uid: u32,
    dev: u64,
    ino: u64,
    mtime_ns: i64,
    ctime_ns: i64,
}

/// 遍历的结果：根目录在前，其余按路径排序。
pub(super) type Scan = Vec<Entry>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Manifest {
    tool: PathBuf,
    team_id: String,
    bundle: PathBuf,
    entries: Scan,
}

/// 遍历失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScanError {
    /// 在时限内没走完：调用方按签名校验超时处理。
    TimedOut,
    /// 读不了（权限、非 UTF-8 的路径、时间戳溢出……）：不用缓存，照常完整校验。
    Unusable,
}

fn memory() -> &'static Mutex<HashMap<PathBuf, Manifest>> {
    static MEMORY: OnceLock<Mutex<HashMap<PathBuf, Manifest>>> = OnceLock::new();
    MEMORY.get_or_init(Mutex::default)
}

fn nanos(secs: i64, nsec: i64) -> Option<i64> {
    secs.checked_mul(1_000_000_000)?.checked_add(nsec)
}

fn entry(path: String, meta: &std::fs::Metadata) -> Option<Entry> {
    let file_type = meta.file_type();
    let kind = if file_type.is_symlink() {
        'l'
    } else if file_type.is_dir() {
        'd'
    } else if file_type.is_file() {
        'f'
    } else {
        'o'
    };
    Some(Entry {
        path,
        kind,
        size: meta.size(),
        mode: meta.mode(),
        uid: meta.uid(),
        dev: meta.dev(),
        ino: meta.ino(),
        mtime_ns: nanos(meta.mtime(), meta.mtime_nsec())?,
        ctime_ns: nanos(meta.ctime(), meta.ctime_nsec())?,
    })
}

/// 同步遍历（在阻塞线程里跑）：不跟随符号链接，过了 `deadline` 就停。
fn walk(bundle: &Path, deadline: Instant) -> Result<Scan, ScanError> {
    let root = std::fs::symlink_metadata(bundle).map_err(|_| ScanError::Unusable)?;
    if !root.file_type().is_dir() {
        return Err(ScanError::Unusable);
    }
    let mut entries = vec![entry(".".to_owned(), &root).ok_or(ScanError::Unusable)?];
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let dir = std::fs::read_dir(bundle.join(&relative)).map_err(|_| ScanError::Unusable)?;
        for item in dir {
            if Instant::now() >= deadline {
                return Err(ScanError::TimedOut);
            }
            let item = item.map_err(|_| ScanError::Unusable)?;
            let child = relative.join(item.file_name());
            let meta =
                std::fs::symlink_metadata(bundle.join(&child)).map_err(|_| ScanError::Unusable)?;
            let path = child.to_str().ok_or(ScanError::Unusable)?.to_owned();
            if meta.file_type().is_dir() {
                pending.push(child);
            }
            entries.push(entry(path, &meta).ok_or(ScanError::Unusable)?);
        }
    }
    if Instant::now() >= deadline {
        return Err(ScanError::TimedOut);
    }
    entries[1..].sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// 对 `bundle` 做一次 `lstat` 遍历，至多用 `timeout`。
pub(super) async fn scan(bundle: &Path, timeout: Duration) -> Result<Scan, ScanError> {
    #[cfg(test)]
    if slow_scan_now(bundle) {
        return Err(ScanError::TimedOut);
    }
    let deadline = Instant::now() + timeout;
    let bundle = bundle.to_owned();
    let walking = tokio::task::spawn_blocking(move || walk(&bundle, deadline));
    // 遍历自己会在截止时刻停下；外面再包一层，防一次卡住的 `lstat`（例如网络文件系统）把调用方也拖住。
    match tokio::time::timeout(timeout + Duration::from_millis(200), walking).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(ScanError::Unusable),
        Err(_) => Err(ScanError::TimedOut),
    }
}

/// 一个 bundle 在某个清单目录里的缓存位置。
pub(super) struct Slot {
    dir: PathBuf,
    file: PathBuf,
    bundle: PathBuf,
}

impl Slot {
    /// `bundle` 是 canonical 路径。路径太长时没有缓存位置（照常每次完整校验）。
    pub(super) fn new(dir: &Path, bundle: &Path) -> Option<Self> {
        let name = utf8_percent_encode(bundle.to_str()?, NON_ALPHANUMERIC).to_string();
        if name.len() > MAX_NAME_BYTES {
            return None;
        }
        Some(Self {
            dir: dir.to_owned(),
            file: dir.join(format!("{name}.json")),
            bundle: bundle.to_owned(),
        })
    }

    /// 上次完整校验通过时记下的清单（同一个 codesign 工具、同一个团队）与这次的遍历完全一致。
    pub(super) fn matches(&self, tool: &Path, team_id: &str, scan: &Scan) -> bool {
        let wanted = |manifest: &Manifest| {
            manifest.tool == tool
                && manifest.team_id == team_id
                && manifest.bundle == self.bundle
                && manifest.entries == *scan
        };
        let remembered = memory()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&self.file)
            .map(wanted);
        if remembered == Some(true) {
            return true;
        }
        match self.read() {
            Some(manifest) if wanted(&manifest) => {
                memory()
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(self.file.clone(), manifest);
                true
            }
            _ => false,
        }
    }

    /// 完整校验刚刚通过：记下清单（内存与文件）。写不进去不是错误，只是下次还要完整校验。
    pub(super) fn store(&self, tool: &Path, team_id: &str, scan: Scan) {
        let manifest = Manifest {
            tool: tool.to_owned(),
            team_id: team_id.to_owned(),
            bundle: self.bundle.clone(),
            entries: scan,
        };
        let _ = self.write(&manifest);
        memory()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(self.file.clone(), manifest);
    }

    /// 签名没通过：忘掉这个 bundle 的清单。
    pub(super) fn forget(&self) {
        memory()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.file);
        let _ = std::fs::remove_file(&self.file);
    }

    fn read(&self) -> Option<Manifest> {
        let meta = std::fs::symlink_metadata(&self.file).ok()?;
        if !meta.file_type().is_file()
            || meta.uid() != effective_uid()
            || meta.mode() & 0o077 != 0
            || meta.len() > MAX_MANIFEST_BYTES
        {
            return None;
        }
        let bytes = std::fs::read(&self.file).ok()?;
        parse(&serde_json::from_slice(&bytes).ok()?)
    }

    fn write(&self, manifest: &Manifest) -> std::io::Result<()> {
        ensure_private_dir(&self.dir).map_err(|_| std::io::Error::other("insecure cache dir"))?;
        let temporary = self
            .file
            .with_extension(format!("json.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&temporary);
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&temporary)?;
        let written = serde_json::to_vec(&render(manifest))
            .map_err(std::io::Error::other)
            .and_then(|bytes| out.write_all(&bytes))
            .and_then(|()| out.sync_all())
            .and_then(|()| std::fs::rename(&temporary, &self.file));
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        written
    }
}

fn render(manifest: &Manifest) -> Value {
    let entries: Vec<Value> = manifest
        .entries
        .iter()
        .map(|e| {
            json!([
                e.path,
                e.kind.to_string(),
                e.size,
                e.mode,
                e.uid,
                e.dev,
                e.ino,
                e.mtime_ns,
                e.ctime_ns
            ])
        })
        .collect();
    json!({
        "format": FORMAT,
        "tool": manifest.tool.to_str(),
        "team_id": manifest.team_id,
        "bundle": manifest.bundle.to_str(),
        "entries": entries,
    })
}

fn parse(value: &Value) -> Option<Manifest> {
    if value.get("format")?.as_u64()? != FORMAT {
        return None;
    }
    let entries = value
        .get("entries")?
        .as_array()?
        .iter()
        .map(|item| {
            let fields = item.as_array()?;
            if fields.len() != 9 {
                return None;
            }
            let mut kind = fields[1].as_str()?.chars();
            let entry = Entry {
                path: fields[0].as_str()?.to_owned(),
                kind: kind.next()?,
                size: fields[2].as_u64()?,
                mode: u32::try_from(fields[3].as_u64()?).ok()?,
                uid: u32::try_from(fields[4].as_u64()?).ok()?,
                dev: fields[5].as_u64()?,
                ino: fields[6].as_u64()?,
                mtime_ns: fields[7].as_i64()?,
                ctime_ns: fields[8].as_i64()?,
            };
            kind.next().is_none().then_some(entry)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Manifest {
        tool: PathBuf::from(value.get("tool")?.as_str()?),
        team_id: value.get("team_id")?.as_str()?.to_owned(),
        bundle: PathBuf::from(value.get("bundle")?.as_str()?),
        entries,
    })
}

/// 测试：清空这个进程里的内存副本（模拟 iDoris 重启之后只剩文件）。
#[cfg(test)]
pub(super) fn forget_memory_for_tests() {
    memory()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// 测试：让这个 bundle 的第 `pass + 1` 次遍历超时（前 `pass` 次照常）。按 bundle 分开，并行的测试互不影响。
#[cfg(test)]
pub(super) fn time_out_scan_after(bundle: &Path, pass: usize) {
    slow_scans()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(bundle.to_owned(), pass);
}

#[cfg(test)]
fn slow_scans() -> &'static Mutex<HashMap<PathBuf, usize>> {
    static SLOW: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
    SLOW.get_or_init(Mutex::default)
}

#[cfg(test)]
fn slow_scan_now(bundle: &Path) -> bool {
    let mut slow = slow_scans().lock().unwrap_or_else(PoisonError::into_inner);
    match slow.get_mut(bundle) {
        Some(0) => {
            slow.remove(bundle);
            true
        }
        Some(pass) => {
            *pass -= 1;
            false
        }
        None => false,
    }
}
