//! 服务层 —— 原 Tauri 的 38 个命令改为普通函数，UI 直接调用。
//!
//! 逻辑体与原 `commands.rs` 保持一致（`state.read/write` 闭包原样搬运）；
//! Tauri 事件（vault-unlocked/locked）改成 `AppState::lock_signal` 标志位，
//! 由 UI 每帧轮询；媒体流播管线（hmac token / vault:// 协议）随 WebView 一起废弃，
//! 视频改由 `media` 模块从内存解码播放（不落盘），音频仍走「导出到本地打开」。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use zeroize::Zeroizing;

use eframe::egui;
use serde::Serialize;

use crate::backup::{self, BackupReport};
use crate::capture;
use crate::error::{Error, Result};
use crate::license::{self, LicenseView};
use crate::search;
use crate::state::AppState;
use crate::store::{classify, now_ts, Entry, Settings, Vault};
use crate::vault;

// ─────────────────────────── 数据视图（与原前端拿到的 JSON 同构） ───────────────────────────

#[derive(Serialize, Clone)]
pub struct Status {
    pub exists: bool,
    pub unlocked: bool,
    pub path: String,
    pub files: usize,
    pub bytes: u64,
    pub vault_bytes: u64,
}

#[derive(Serialize, Clone)]
pub struct EntryView {
    pub id: String,
    /// 所在文件夹 id（`root` = 根目录）。「移动到…」用它标出当前所在位置。
    pub parent: String,
    pub name: String,
    pub kind: String,
    pub mime: String,
    pub size: u64,
    pub created_at: i64,
    pub modified_at: i64,
    pub version_count: usize,
    pub deleted_at: Option<i64>,
    pub preview: String,
}

#[derive(Serialize, Clone)]
pub struct TextPayload {
    pub content: String,
    pub size: u64,
    pub truncated: bool,
}

#[derive(Serialize, Clone)]
pub struct VersionView {
    pub id: String,
    pub size: u64,
    pub created_at: i64,
    pub pinned: bool,
    pub current: bool,
}

#[derive(Serialize, Default, Clone)]
#[allow(dead_code)] // 与 Tauri 版返回结构保持同构：界面改用 ImportOutcome，这里留给脚本/测试
pub struct ImportResult {
    pub imported: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

#[derive(Serialize)]
pub struct AppPrefs {
    pub capture_guard: bool,
}

#[derive(Serialize, Clone)]
pub struct SearchReport {
    pub docs: usize,
    pub truncated: bool,
    pub ms: u128,
    pub built: bool,
    pub built_at: i64,
}

#[derive(Serialize, Clone)]
pub struct Crumb {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Clone)]
pub struct Locate {
    pub entry: EntryView,
    pub trail: Vec<Crumb>,
}

// ─────────────────────────── 应用数据目录与便携模式（com.hope02.xvault / ./data） ───────────────────────────

pub const APP_ID: &str = "com.hope02.xvault";

/// 程序所在目录（exe 同级目录）。
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

/// 根据给定的程序目录解析便携目录 `<base>/data`（存在且为文件夹时生效）。
pub fn portable_dir_in(base: &Path) -> Option<PathBuf> {
    let d = base.join("data");
    d.is_dir().then_some(d)
}

/// 若程序同级存在 `data` 文件夹（`<exe_dir>/data`），则自动启用便携模式：
/// 配置文件、日志与默认保险库（`data/vault`）全部存放在 `data` 目录下。
pub fn portable_data_dir() -> Option<PathBuf> {
    exe_dir().and_then(|b| portable_dir_in(&b))
}

/// 当前是否处于便携模式（`<exe_dir>/data` 目录存在）。
pub fn is_portable_mode() -> bool {
    portable_data_dir().is_some()
}

pub fn app_config_dir() -> PathBuf {
    if let Some(d) = portable_data_dir() {
        return d;
    }
    dirs::config_dir().unwrap_or_default().join(APP_ID)
}

pub fn app_local_data_dir() -> PathBuf {
    if let Some(d) = portable_data_dir() {
        return d;
    }
    dirs::data_local_dir().unwrap_or_default().join(APP_ID)
}

/// 一键开启便携模式：在程序同级创建 `data` 目录，并把当前配置写入 `data/config.json`。
pub fn enable_portable_mode(state: &AppState) -> Result<PathBuf> {
    let base = exe_dir().ok_or_else(|| Error::Msg("无法定位程序所在目录".into()))?;
    let data_dir = base.join("data");
    std::fs::create_dir_all(&data_dir)?;
    let cfg_path = data_dir.join("config.json");
    {
        let mut cfg = state.config.lock().unwrap();
        let pv = data_dir.join("vault");
        if (cfg.vault_path.is_empty() || !vault::exists(Path::new(&cfg.vault_path)))
            && vault::exists(&pv)
        {
            let p = pv.display().to_string();
            cfg.vault_path = p.clone();
            remember_vault(&mut cfg, &p);
        }
    }
    *state.config_path.lock().unwrap() = cfg_path;
    state.save_config()?;
    Ok(data_dir)
}

// ─────────────────────────── 启动初始化与后台线程 ───────────────────────────

/// 读取 config.json 与 license.json。签名校验失败只当作未授权，不拦启动。
pub fn init(state: &AppState) {
    let dir = app_config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let cfg_path = dir.join("config.json");
    let mut cfg: crate::state::Config = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    // 便携模式下若整包拷到新盘符/新电脑，旧绝对路径失效时自动接回 data/vault
    if let Some(pdir) = portable_data_dir() {
        let pv = pdir.join("vault");
        if (cfg.vault_path.is_empty() || !vault::exists(Path::new(&cfg.vault_path)))
            && vault::exists(&pv)
        {
            let p = pv.display().to_string();
            cfg.vault_path = p.clone();
            remember_vault(&mut cfg, &p);
        }
    }

    let mut lic = license::LicenseState::load(&dir);
    lic.set_trial_started(cfg.trial_started);

    *state.config.lock().unwrap() = cfg;
    *state.config_path.lock().unwrap() = cfg_path;
    *state.license.lock().unwrap() = lic;
}

/// 启动时是否应该打开反截屏（需要「用户没关开关」且「授权含 noscreen 能力」）。
/// 真正应用要等拿到窗口 HWND 之后，由 UI 在首帧执行。
pub fn startup_capture_wanted(state: &AppState) -> bool {
    let guard_on = state.config.lock().unwrap().capture_guard;
    guard_on && state.license.lock().unwrap().has("noscreen")
}

/// 空闲自动锁定线程：每 5 秒轮询，超时则锁库并通知 UI 重绘。
pub fn spawn_idle_locker(state: Arc<AppState>, ctx: egui::Context) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(5));
        if !state.is_unlocked() {
            continue;
        }
        let mins = state
            .read(|v| Ok(v.index.settings.auto_lock_minutes))
            .unwrap_or(5);
        if mins > 0 && state.idle_secs() > (mins as i64) * 60 {
            state.lock_now();
            state.lock_signal.store(true, Ordering::SeqCst);
            ctx.request_repaint();
        }
    });
}

/// 实时镜像同步的后台消费者。事件由 `AppState::kick_sync` 投递。
pub fn spawn_sync_worker(state: Arc<AppState>, ctx: egui::Context) {
    crate::sync::spawn(state, ctx);
}

/// 退出前把积压的同步尽量送出去；超过 `limit` 就不再等。
pub fn flush_sync_on_exit(state: &AppState, limit: std::time::Duration) {
    crate::sync::flush_on_exit(state, limit);
}

pub fn sync_report(state: &AppState) -> Option<crate::sync::SyncReport> {
    state.sync_report.lock().unwrap().clone()
}

// ─────────────────────────── 保险库生命周期 ───────────────────────────

fn status_of(state: &AppState) -> Status {
    let cfg = state.config.lock().unwrap().clone();
    let root = PathBuf::from(&cfg.vault_path);
    let unlocked = state.is_unlocked();
    let (files, bytes) = if unlocked {
        state.read(|v| Ok(v.stats())).unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    let vault_bytes = if root.as_os_str().is_empty() || !root.exists() {
        0
    } else {
        backup::dir_size(&root)
    };
    Status {
        exists: vault::exists(&root),
        unlocked,
        path: cfg.vault_path,
        files,
        bytes,
        vault_bytes,
    }
}

pub fn vault_status(state: &AppState) -> Status {
    status_of(state)
}

/// 建库。`second` 是可选第二口令：填了就在同一目录里再开一套完全独立的内容，
/// 两个口令各自打开自己那一套（互相看不见）。
pub fn create_vault(
    state: &AppState,
    path: &str,
    password: &str,
    second: Option<&str>,
) -> Result<Status> {
    // 不限制口令复杂度（长度、字符种类都不限），只要求非空
    if password.trim().is_empty() {
        return Err(Error::Msg("密码不能为空".into()));
    }
    let root = if path.trim().is_empty() {
        // 默认放在 LocalAppData 而不是 Documents：
        // Documents 常被 OneDrive / 坚果云 同步，密文会被自动上云；
        // 也会被 Windows Search 索引，无谓地暴露文件数量与访问时间。
        app_local_data_dir().join("vault")
    } else {
        PathBuf::from(path.trim())
    };
    vault::create(&root, password, second)?;
    {
        let path = root.display().to_string();
        let mut cfg = state.config.lock().unwrap();
        cfg.vault_path = path.clone();
        remember_vault(&mut cfg, &path);
    }
    state.save_config()?;
    let unlocked = vault::unlock_full(&root, password)?;
    let meta = vault::meta_dir(&root)?;
    let v = Vault::open_at(root, meta, unlocked.dek, &unlocked.index_file)?;
    *state.vault.lock().unwrap() = Some(v);
    state.touch();
    Ok(status_of(state))
}

/// 打开一个**已存在**的保险库：把配置指向该目录，之后走正常解锁流程。
///
/// 重装系统 / 换电脑 / 配置文件丢失时，这是找回旧数据的唯一入口——
/// 加密只依赖库目录里的 `vault.json` 和 `blobs/`，与程序本身无关。
pub fn open_vault_at(state: &AppState, path: &str) -> Result<Status> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(Error::Msg("请选择库所在的目录".into()));
    }
    let root = PathBuf::from(trimmed);
    if !vault::exists(&root) {
        return Err(Error::Msg(
            "这个目录里没有 vault.json，不像是小舟保险库的库".into(),
        ));
    }
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.vault_path = root.display().to_string();
        let p = cfg.vault_path.clone();
        remember_vault(&mut cfg, &p);
    }
    state.save_config()?;
    Ok(status_of(state))
}

pub fn unlock(state: &AppState, password: &str) -> Result<Status> {
    let cfg = state.config.lock().unwrap().clone();
    if cfg.vault_path.is_empty() {
        return Err(Error::Msg("还没有创建保险库".into()));
    }
    let root = PathBuf::from(&cfg.vault_path);
    let unlocked = vault::unlock_full(&root, password)?;
    let meta = vault::meta_dir(&root)?;
    let v = Vault::open_at(root, meta, unlocked.dek, &unlocked.index_file)?;
    *state.vault.lock().unwrap() = Some(v);
    state.touch();
    // 补上一轮退出时没传完的改动；没开同步时是空操作。
    state.kick_sync_now();
    Ok(status_of(state))
}

/// 记住最近打开过的库（登录页菜单栏用），最新的排最前，最多 8 个。
fn remember_vault(cfg: &mut crate::state::Config, path: &str) {
    if path.is_empty() {
        return;
    }
    cfg.recent_vaults.retain(|p| !p.eq_ignore_ascii_case(path));
    cfg.recent_vaults.insert(0, path.to_string());
    cfg.recent_vaults.truncate(8);
}

pub fn lock(state: &AppState) {
    state.lock_now();
}

#[allow(dead_code)] // UI 直接调 state.touch()，接口保留对齐
pub fn touch(state: &AppState) {
    state.touch();
}

// ─────────────────────────── 列表与条目 ───────────────────────────

fn to_view(e: &Entry) -> EntryView {
    EntryView {
        id: e.id.clone(),
        parent: e.parent.clone(),
        name: e.name.clone(),
        kind: e.kind.clone(),
        mime: e.mime.clone(),
        size: e.size,
        created_at: e.created_at,
        modified_at: e.modified_at,
        version_count: e.versions.len(),
        deleted_at: e.deleted_at,
        preview: if e.kind == "dir" {
            "dir".into()
        } else {
            classify(&e.mime, &e.name).to_string()
        },
    }
}

/// 把条目批量转成视图，顺手补上文件夹的递归大小。
///
/// 文件夹的 `size` 在索引里一直是 0（它不占密文空间），
/// 列表和元信息条要显示的是「里面一共多少」——这里一次算完整棵树的合计。
fn to_views(v: &Vault, entries: &[Entry], deleted: bool) -> Vec<EntryView> {
    let sizes = if entries.iter().any(|e| e.kind == "dir") {
        v.folder_sizes(deleted)
    } else {
        std::collections::HashMap::new()
    };
    entries
        .iter()
        .map(|e| {
            let mut view = to_view(e);
            if view.kind == "dir" {
                view.size = sizes.get(&e.id).copied().unwrap_or(0);
            }
            view
        })
        .collect()
}

pub fn list_dir(state: &AppState, parent: &str) -> Result<Vec<EntryView>> {
    state.read(|v| {
        let entries = v.children(parent, false);
        Ok(to_views(v, &entries, false))
    })
}

/// 单个文件夹的递归大小。`deleted` 为真时算回收站里的子树。
///
/// 用在「当前正看着这个文件夹」的场景：它不在父目录列表里，
/// 没法从列表视图里顺手带出来，只能单独问一次。
pub fn folder_size(state: &AppState, id: &str, deleted: bool) -> Result<u64> {
    state.read(|v| Ok(v.folder_sizes(deleted).get(id).copied().unwrap_or(0)))
}

pub fn list_trash(state: &AppState) -> Result<Vec<EntryView>> {
    state.read(|v| {
        let mut all: Vec<Entry> = v
            .index
            .entries
            .values()
            .filter(|e| e.deleted_at.is_some())
            .cloned()
            .collect();
        all.sort_by_key(|e| std::cmp::Reverse(e.deleted_at.unwrap_or(0)));
        Ok(to_views(v, &all, true))
    })
}

pub fn list_by_kind(state: &AppState, kind: &str) -> Result<Vec<EntryView>> {
    state.read(|v| {
        let mut all: Vec<Entry> = v
            .index
            .entries
            .values()
            .filter(|e| e.kind == "file" && e.deleted_at.is_none())
            .filter(|e| classify(&e.mime, &e.name) == kind)
            .cloned()
            .collect();
        all.sort_by_key(|e| std::cmp::Reverse(e.modified_at));
        Ok(to_views(v, &all, false))
    })
}

fn unique_name(v: &Vault, parent: &str, name: &str) -> String {
    v.unique_child_name(parent, name, "")
}

/// 一次后台任务的进度快照（导入、导出共用）。
///
/// 统计阶段（`scanning`）只数源目录，不动库；数完才知道总量，
/// 所以 UI 在这之前画不定长进度（转圈即可）。
#[derive(Clone, Debug, Default)]
pub struct TaskProgress {
    pub scanning: bool,
    pub total_items: usize,
    pub done_items: usize,
    pub total_bytes: u64,
    pub done_bytes: u64,
    /// 当前正在处理的文件/文件夹名
    pub current: String,
}

impl TaskProgress {
    /// 已完成比例；总量还没数出来时返回 `None`。
    pub fn frac(&self) -> Option<f32> {
        if self.total_items == 0 {
            return if self.done_items > 0 { Some(1.0) } else { None };
        }
        Some((self.done_items as f32 / self.total_items as f32).clamp(0.0, 1.0))
    }
}

/// 一次导入的结果。`cancelled` 为真时 `imported` 是已经落盘的部分。
#[derive(Clone, Debug, Default)]
pub struct ImportOutcome {
    pub imported: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
    pub cancelled: bool,
}

/// 一次导出的结果。`dest` 是实际写入的位置（文件夹导出时可能带了「(2)」后缀）。
#[derive(Clone, Debug, Default)]
pub struct ExportOutcome {
    pub files: usize,
    pub bytes: u64,
    pub errors: Vec<String>,
    pub cancelled: bool,
    pub dest: PathBuf,
}

/// 导入时的目录深度上限。异常深的树（或符号链接环）到这就停，不会无限递归。
const IMPORT_MAX_DEPTH: usize = 64;

/// 后台导入：加密在库锁之外做，锁只用来登记条目，UI 不会被长任务顶住。
///
/// 进度回调在**调用线程**上同步执行（也就是后台任务线程），
/// 调用方在回调里往 UI 发消息即可。
pub fn import_paths_task(
    state: &AppState,
    paths: &[String],
    parent: &str,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(TaskProgress),
) -> Result<ImportOutcome> {
    use std::collections::{HashSet, VecDeque};
    use std::sync::atomic::Ordering;

    // 快照库目录与数据密钥：之后的加密都不持锁，锁只留给「登记条目」那一瞬。
    let (root, dek) = state.read(|v| Ok((v.root.clone(), v.dek.clone())))?;
    let skip = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());

    let sources: Vec<PathBuf> = paths
        .iter()
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .collect();

    // 1) 清点：只读源盘
    let mut p = TaskProgress { scanning: true, ..Default::default() };
    progress(p.clone());
    {
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut stack: Vec<(PathBuf, usize)> =
            sources.iter().map(|s| (s.clone(), 0usize)).collect();
        while let Some((src, depth)) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if depth > IMPORT_MAX_DEPTH {
                continue;
            }
            let canon = std::fs::canonicalize(&src).unwrap_or_else(|_| src.clone());
            if canon.starts_with(&skip) {
                continue;
            }
            if src.is_dir() {
                if !seen.insert(canon) {
                    continue;
                }
                p.total_items += 1;
                if let Ok(rd) = std::fs::read_dir(&src) {
                    for e in rd.flatten() {
                        stack.push((e.path(), depth + 1));
                    }
                }
            } else if src.is_file() {
                p.total_items += 1;
                p.total_bytes += std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    p.scanning = false;
    progress(p.clone());

    let mut out = ImportOutcome::default();
    if cancel.load(Ordering::Relaxed) {
        out.cancelled = true;
        return Ok(out);
    }

    // 2) 逐个处理。目录立刻建条目（子项排队），文件先加密再登记。
    let mut pending = 0usize; // 还没落盘的条目数
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut queue: VecDeque<(PathBuf, String, usize)> = sources
        .iter()
        .map(|s| (s.clone(), parent.to_string(), 0usize))
        .collect();

    while let Some((src, dir_id, depth)) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            out.cancelled = true;
            break;
        }
        if depth > IMPORT_MAX_DEPTH {
            continue;
        }
        let canon = std::fs::canonicalize(&src).unwrap_or_else(|_| src.clone());
        if canon.starts_with(&skip) {
            out.skipped += 1;
            continue;
        }
        let raw_name = src
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "未命名".into());

        if src.is_dir() {
            // 环/重复目录只进来一次
            if !seen.insert(canon) {
                out.skipped += 1;
                continue;
            }
            let created = state.write(|v| {
                // 任务启动后用户可能锁库并换到另一个库：根目录对不上就不能往里写
                if v.root != root {
                    return Err(Error::Locked);
                }
                let n = v.unique_child_name(&dir_id, &raw_name, "");
                v.create_folder(&dir_id, &n)
            });
            match created {
                Ok(dir) => {
                    out.imported += 1;
                    pending += 1;
                    p.done_items += 1;
                    p.current = raw_name;
                    progress(p.clone());
                    if let Ok(rd) = std::fs::read_dir(&src) {
                        for e in rd.flatten() {
                            queue.push_back((e.path(), dir.id.clone(), depth + 1));
                        }
                    }
                }
                Err(e) => {
                    let locked = matches!(e, Error::Locked);
                    out.errors.push(format!("{raw_name}: {e}"));
                    // 库被锁/被换掉：后面的条目都写不进去，别再空转
                    if locked {
                        out.cancelled = true;
                        break;
                    }
                }
            }
        } else if src.is_file() {
            // 先把「正在加密谁」报给界面：大文件加密期间名字会换，
            // 进度条虽然不动，但用户知道它在干活。
            p.current = raw_name.clone();
            progress(p.clone());

            let entry_id = uuid::Uuid::new_v4().simple().to_string();
            match crate::store::stage_blob(&dek[..], &root, &entry_id, &src) {
                Ok((blob_id, size, hash)) => {
                    // 加密期间点了取消：这份密文直接丢掉，别登记一条「取消了还进来」的条目
                    if cancel.load(Ordering::Relaxed) {
                        let _ =
                            std::fs::remove_file(crate::store::blob_disk_path(&root, &blob_id));
                        out.cancelled = true;
                        break;
                    }
                    let cleanup = blob_id.clone();
                    let inserted = state.write(|v| {
                        if v.root != root {
                            return Err(Error::Locked);
                        }
                        let n = v.unique_child_name(&dir_id, &raw_name, "");
                        Ok(v.insert_file_entry(
                            &entry_id,
                            &dir_id,
                            &n,
                            blob_id.clone(),
                            size,
                            hash.clone(),
                        ))
                    });
                    match inserted {
                        Ok(_) => {
                            out.imported += 1;
                            pending += 1;
                            p.done_items += 1;
                            p.done_bytes += size;
                            p.current = raw_name;
                            progress(p.clone());
                        }
                        Err(e) => {
                            // 条目没登记上（例如中途锁库），把刚写好的密文删掉，不留孤儿
                            let _ = std::fs::remove_file(crate::store::blob_disk_path(&root, &cleanup));
                            out.errors.push(format!("{raw_name}: {e}"));
                            if matches!(e, Error::Locked) {
                                out.cancelled = true;
                                break;
                            }
                        }
                    }
                }
                Err(e) => out.errors.push(format!("{raw_name}: {e}")),
            }
        } else {
            // 管道、设备文件之类：跳过，不算失败
            out.skipped += 1;
        }

        // 分批落盘：一次存索引要重写整个加密索引，按批摊开
        if pending >= 24 {
            match state.write(|v| {
                if v.root != root {
                    return Err(Error::Locked);
                }
                v.save_index()
            }) {
                Ok(()) => pending = 0,
                Err(e) => {
                    out.errors.push(format!("保存索引失败：{e}"));
                    break;
                }
            }
        }
    }

    // 3) 收尾：把剩下的条目落盘
    let _ = state.write(|v| {
        if v.root != root {
            return Err::<(), Error>(Error::Locked);
        }
        v.save_index()
    });
    Ok(out)
}

/// 同步导入（测试与脚本入口）。界面一律走后台任务版本 [`import_paths_task`]，
/// 这样界面线程不会被加密工作顶住。
#[allow(dead_code)]
pub fn import_paths(state: &AppState, paths: &[String], parent: &str) -> Result<ImportResult> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let out = import_paths_task(state, paths, parent, &cancel, &mut |_| {})?;
    Ok(ImportResult {
        imported: out.imported,
        skipped: out.skipped,
        errors: out.errors,
    })
}

pub fn create_folder(state: &AppState, parent: &str, name: &str) -> Result<EntryView> {
    state.write(|v| {
        let n = unique_name(v, parent, name.trim());
        let e = v.create_folder(parent, &n)?;
        v.save_index()?;
        Ok(to_view(&e))
    })
}

/// 把条目移到另一个文件夹（拖拽 / 面包屑）。
pub fn move_entry(state: &AppState, id: &str, new_parent: &str) -> Result<EntryView> {
    state.write(|v| Ok(to_view(&v.move_entry(id, new_parent)?)))
}

/// 批量移动多个条目到目标文件夹。
pub fn move_entries(state: &AppState, ids: &[String], new_parent: &str) -> Result<Vec<EntryView>> {
    state.write(|v| {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let e = v.move_entry(id, new_parent)?;
            out.push(to_view(&e));
        }
        Ok(out)
    })
}

pub fn rename_entry(state: &AppState, id: &str, name: &str) -> Result<EntryView> {
    state.write(|v| {
        let parent = v.index.entries.get(id).ok_or(Error::NotFound)?.parent.clone();
        let n = unique_name(v, &parent, name.trim());
        let e = v.index.entries.get_mut(id).ok_or(Error::NotFound)?;
        e.name = n;
        e.modified_at = now_ts();
        let out = e.clone();
        v.save_index()?;
        Ok(to_view(&out))
    })
}

/// 把条目改成「本目录里下一个可用序号」：001、002 …
///
/// 扫同目录（不含回收站）已有名字：文件夹看全名、文件看去掉扩展名后的主干，
/// 取其中纯数字名的最大值往后数；补零宽度跟已有数字名一致（至少 3 位）。
/// 文件保留扩展名（`照片.jpg` → `003.jpg`），文件夹不带扩展名；
/// 撞上别的名字就继续往后跳，不会出现 ` (2)` 式后缀。
pub fn rename_to_next_number(state: &AppState, id: &str) -> Result<EntryView> {
    state.write(|v| {
        let cur = v.index.entries.get(id).ok_or(Error::NotFound)?.clone();
        if cur.deleted_at.is_some() {
            return Err(Error::Msg("回收站里的条目不能改名".into()));
        }
        let siblings: Vec<(String, bool)> = v
            .index
            .entries
            .values()
            .filter(|e| e.parent == cur.parent && e.deleted_at.is_none())
            .map(|e| (e.name.clone(), e.kind == "dir"))
            .collect();
        let ext = if cur.kind == "dir" { "" } else { split_ext(&cur.name).1 };
        let new_name = next_numbered_name(&siblings, ext);
        let e = v.index.entries.get_mut(id).ok_or(Error::NotFound)?;
        e.name = new_name;
        e.modified_at = now_ts();
        let out = e.clone();
        v.save_index()?;
        Ok(to_view(&out))
    })
}

/// 拆扩展名：最后一个「.」且不在开头才算（`.gitignore` 没有扩展名），
/// 与批量重命名的约定一致。
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// 从同目录已有名字算下一个可用序号名。
///
/// `siblings` 是（名字, 是否文件夹）；只有「纯数字」的主干参与计数：
/// 文件夹取全名，文件先去掉扩展名。补零宽度取已有数字名最长的那位
/// （至少 3 位，这样目录里是 0007 时下一个是 0008 而不是 008）。
pub fn next_numbered_name(siblings: &[(String, bool)], ext: &str) -> String {
    let mut max = 0u64;
    let mut width = 3usize;
    for (name, is_dir) in siblings {
        let stem = if *is_dir { name.as_str() } else { split_ext(name).0 };
        if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(n) = stem.parse::<u64>() {
            max = max.max(n);
            width = width.max(stem.len());
        }
    }
    let mut n = max.saturating_add(1);
    loop {
        let cand = format!("{:0width$}{}", n, ext, width = width);
        if !siblings.iter().any(|(name, _)| name == &cand) {
            return cand;
        }
        n = n.saturating_add(1);
    }
}

/// 文件夹树里的一项（「移动到…」的目标列表）。
#[derive(Serialize, Clone)]
pub struct FolderView {
    pub id: String,
    pub name: String,
    pub parent: String,
    /// 从根往下的显示路径，如「全部文件 / 资料 / 2024」
    pub path: String,
    pub depth: usize,
}

/// 全库未进回收站的文件夹，按树序展开（父在前、子随后），根永远第一项。
pub fn list_folder_tree(state: &AppState) -> Result<Vec<FolderView>> {
    state.read(|v| {
        use std::collections::HashMap;
        let mut children: HashMap<&str, Vec<&Entry>> = HashMap::new();
        for e in v.index.entries.values() {
            if e.kind == "dir" && e.deleted_at.is_none() {
                children.entry(e.parent.as_str()).or_default().push(e);
            }
        }
        for list in children.values_mut() {
            list.sort_by(|a, b| a.name.cmp(&b.name));
        }
        let mut out = vec![FolderView {
            id: "root".into(),
            name: "全部文件".into(),
            parent: String::new(),
            path: "全部文件".into(),
            depth: 0,
        }];
        // 深度优先展开。递归带深度上限，索引异常成环时也不会无限转下去。
        fn walk(
            parent: &str,
            parent_path: &str,
            depth: usize,
            children: &std::collections::HashMap<&str, Vec<&Entry>>,
            out: &mut Vec<FolderView>,
        ) {
            if depth > 64 {
                return;
            }
            let Some(kids) = children.get(parent) else { return };
            for e in kids {
                let path = format!("{parent_path} / {}", e.name);
                out.push(FolderView {
                    id: e.id.clone(),
                    name: e.name.clone(),
                    parent: parent.to_string(),
                    path: path.clone(),
                    depth,
                });
                walk(&e.id, &path, depth + 1, children, out);
            }
        }
        walk("root", "全部文件", 1, &children, &mut out);
        Ok(out)
    })
}

/// 一次批量改名的结果。
#[derive(Serialize, Clone)]
pub struct BatchRenameReport {
    pub renamed: usize,
    /// 新旧名字相同、无事可做的项
    pub skipped: usize,
    /// 改名后的条目视图（按传入顺序），UI 拿来同步页签/选中项的名字
    pub entries: Vec<EntryView>,
}

/// 批量改名：一批条目在**一次写盘**里改完，要么全成、要么不动。
///
/// 冲突按「同一文件夹内不能重名」校验：本批不改名的条目名字照常占位；
/// 要改名的条目**统一先让出旧名**，再按传入顺序占用新名——这样 A↔B 互换也能通过。
/// 任何一项不合法（重名 / 空名 / 带路径分隔符 / 在回收站里）整批拒绝。
/// 注意 `state.write` 没有回滚，所以这里必须**两遍式**：先只读校验 + 在占用表里
/// 模拟，全部通过才动内存索引和磁盘。
pub fn batch_rename(state: &AppState, updates: &[(String, String)]) -> Result<BatchRenameReport> {
    state.write(|v| {
        use std::collections::HashSet;
        // 名字占用表：(父目录, 名字)。所有未删除条目的旧名先全部占位。
        let mut taken: HashSet<(String, String)> = HashSet::new();
        for e in v.index.entries.values() {
            if e.deleted_at.is_none() {
                taken.insert((e.parent.clone(), e.name.clone()));
            }
        }
        let mut skipped = 0usize;
        let mut planned: Vec<(String, String, String, String)> = Vec::new(); // (id, parent, 旧名, 新名)
        for (id, name) in updates {
            let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
            if e.deleted_at.is_some() {
                return Err(Error::Msg(format!("「{}」在回收站里，不能改名", e.name)));
            }
            let (parent, old) = (e.parent.clone(), e.name.clone());
            let new = name.trim();
            if new.is_empty() {
                return Err(Error::Msg("新名称不能为空，整批未执行".into()));
            }
            if new.contains('\\') || new.contains('/') {
                return Err(Error::Msg(format!("新名称不能包含 \\ 或 /：「{new}」，整批未执行")));
            }
            if new == old {
                skipped += 1;
                continue; // 名字不变：旧名继续占位
            }
            planned.push((id.clone(), parent, old, new.to_string()));
        }
        // 统一让出整批的旧名，再按顺序占新名（互换因此合法）
        for (_, parent, old, _) in &planned {
            taken.remove(&(parent.clone(), old.clone()));
        }
        for (_, parent, _, new) in &planned {
            let key = (parent.clone(), new.clone());
            if taken.contains(&key) {
                return Err(Error::Msg(format!("「{new}」在目标文件夹里已存在，整批未执行")));
            }
            taken.insert(key);
        }
        // 第二遍：全部合法，一次性落库
        let mut entries = Vec::with_capacity(planned.len());
        for (id, _, _, new) in planned {
            let e = v.index.entries.get_mut(&id).ok_or(Error::NotFound)?;
            e.name = new;
            e.modified_at = now_ts();
            let out = e.clone();
            entries.push(to_view(&out));
        }
        if !entries.is_empty() {
            v.save_index()?;
        }
        Ok(BatchRenameReport { renamed: entries.len(), skipped, entries })
    })
}

// ─────────────────────────── 内容读写 ───────────────────────────

pub fn read_text(state: &AppState, id: &str) -> Result<TextPayload> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    state.read(|v| {
        let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
        let ver = e.current_version().ok_or(Error::NotFound)?;
        let size = ver.size;
        let data = if size > LIMIT {
            v.read_blob_range(&e.id, &ver.blob, 0, LIMIT)?
        } else {
            v.read_blob(&e.id, &ver.blob)?
        };
        Ok(TextPayload {
            content: String::from_utf8_lossy(&data[..]).to_string(),
            size,
            truncated: size > LIMIT,
        })
    })
}

pub fn save_text(state: &AppState, id: &str, content: &str, allow_truncate: bool) -> Result<EntryView> {
    state.write(|v| {
        const LIMIT: u64 = 4 * 1024 * 1024;
        // 借用必须在可变借用之前结束
        let cur_size = {
            let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
            e.current_version().ok_or(Error::NotFound)?.size
        };
        if cur_size > LIMIT && !allow_truncate {
            return Err(Error::Msg(
                "原文件超过 4 MB，编辑器只加载了前 4 MB。已阻止覆盖保存，请用「导出」另存后编辑。"
                    .into(),
            ));
        }
        let e = v.save_text(id, content)?;
        Ok(to_view(&e))
    })
}

/// 解密图片，返回 (mime, 原始字节)。UI 用 `image` crate 解码后上纹理。
pub fn read_image(state: &AppState, id: &str) -> Result<(String, Vec<u8>)> {
    const LIMIT: u64 = 24 * 1024 * 1024;
    state.read(|v| {
        let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
        let ver = e.current_version().ok_or(Error::NotFound)?;
        if ver.size > LIMIT {
            return Err(Error::Msg("图片太大，超过 24 MB".into()));
        }
        let data = v.read_blob(&e.id, &ver.blob)?;
        let mime = if e.mime.is_empty() {
            "image/png".to_string()
        } else {
            e.mime.clone()
        };
        Ok((mime, data.to_vec()))
    })
}

/// 打开视频/音频的按需解密数据源。
///
/// 不再把整个文件解密进内存：解码器读到哪，就从保险库解出那一段（4 MB 一个窗口），
/// 内存占用与文件大小无关，几个 GB 的视频也能直接播。
pub fn open_media(state: &AppState, id: &str) -> Result<(String, Arc<dyn crate::media::Source>)> {
    state.read(|v| {
        let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
        let ver = e.current_version().ok_or(Error::NotFound)?;
        let src = VaultSource {
            dek: Zeroizing::new(*v.dek),
            path: v.blob_path(&ver.blob),
            entry_id: e.id.clone(),
            size: ver.size,
            cache: Mutex::new(Cache::default()),
        };
        Ok((e.mime.clone(), Arc::new(src) as Arc<dyn crate::media::Source>))
    })
}

/// 解密窗口大小：每次换窗都要重开一次密文文件并解 1 MB 的块，太小会频繁 IO，
/// 太大浪费内存。4 MB 足够覆盖 Media Foundation 的常规读取量。
const MEDIA_WINDOW: u64 = 4 << 20;

/// 从保险库按偏移解密的只读数据源。明文只在这个窗口里存在。
struct VaultSource {
    dek: Zeroizing<[u8; 32]>,
    path: PathBuf,
    entry_id: String,
    size: u64,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    start: u64,
    data: Zeroizing<Vec<u8>>,
}

impl crate::media::Source for VaultSource {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::result::Result<usize, String> {
        if buf.is_empty() || offset >= self.size {
            return Ok(0);
        }
        let want = buf.len().min((self.size - offset) as usize);
        let mut done = 0usize;
        while done < want {
            let pos = offset + done as u64;
            let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            let wstart = pos / MEDIA_WINDOW * MEDIA_WINDOW;
            if c.start != wstart || c.data.is_empty() {
                let wend = (wstart + MEDIA_WINDOW).min(self.size);
                let data =
                    crate::blob::decrypt_range(&self.dek[..], &self.path, &self.entry_id, wstart, wend)
                        .map_err(|e| e.to_string())?;
                *c = Cache { start: wstart, data };
            }
            let lo = (pos - c.start) as usize;
            if lo >= c.data.len() {
                break;
            }
            let n = (c.data.len() - lo).min(want - done);
            buf[done..done + n].copy_from_slice(&c.data[lo..lo + n]);
            done += n;
        }
        Ok(done)
    }
}

/// 同步导出单个文件（脚本/测试入口）。界面走后台任务版本 [`export_file_to`]。
#[allow(dead_code)]
pub fn export_entry(state: &AppState, id: &str, dest: &str) -> Result<()> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let out = export_file_to(state, id, Path::new(dest), &cancel, &mut |_| {})?;
    if let Some(first) = out.errors.first() {
        return Err(Error::Msg(first.clone()));
    }
    Ok(())
}


/// 解密一个 blob 写到 `dst`。按 4 MiB 分块，内存占用与文件大小无关；
/// 每块之间看一眼取消标志，取消时把写了一半的文件删掉。
/// 返回 (写出的字节数, 是否被取消)。
fn export_blob(
    dek: &[u8],
    root: &Path,
    entry_id: &str,
    blob: &str,
    size: u64,
    dst: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(u64, bool)> {
    use std::io::Write;
    use std::sync::atomic::Ordering;

    let src = crate::store::blob_disk_path(root, blob);
    if !src.exists() {
        return Err(Error::NotFound);
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = std::fs::File::create(dst)?;
    let step = 4 * 1024 * 1024u64;
    let mut pos = 0u64;
    while pos < size {
        if cancel.load(Ordering::Relaxed) {
            drop(out);
            let _ = std::fs::remove_file(dst);
            return Ok((pos, true));
        }
        let end = (pos + step).min(size);
        let chunk = crate::blob::decrypt_range(dek, &src, entry_id, pos, end)?;
        out.write_all(&chunk[..])?;
        pos = end;
    }
    out.sync_all()?;
    Ok((size, false))
}

/// 导出目标不能落在库目录（或外置的索引目录）里：明文和密文混在一起，
/// 实时同步/备份会把明文一并镜像出去。
fn ensure_outside_dir(dir: &Path, dest: &Path, what: &str) -> Result<()> {
    let canon_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    // 目标文件/目录可能还不存在：先规范化父目录，再拼回名字
    let canon_dest = if dest.exists() {
        std::fs::canonicalize(dest).unwrap_or_else(|_| dest.to_path_buf())
    } else {
        let parent = dest.parent().unwrap_or(dest);
        let base = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        base.join(dest.file_name().unwrap_or_default())
    };
    if canon_dest.starts_with(&canon_dir) {
        return Err(Error::Msg(format!(
            "不能导出到{what}里：明文会和密文放在一起，还可能被同步盘镜像出去，请换个目录"
        )));
    }
    Ok(())
}

fn ensure_outside_vault(root: &Path, meta: &Path, dest: &Path) -> Result<()> {
    ensure_outside_dir(root, dest, "库目录")?;
    if meta != root {
        ensure_outside_dir(meta, dest, "索引目录")?;
    }
    Ok(())
}

/// 导出单个文件到用户选定的路径。桌面拖出去、另存为都走这里。
pub fn export_file_to(
    state: &AppState,
    id: &str,
    dest: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(TaskProgress),
) -> Result<ExportOutcome> {
    let snap = state.read(|v| {
        let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
        if e.deleted_at.is_some() {
            return Err(Error::Msg("回收站里的文件不能导出，先恢复再导出".into()));
        }
        if e.kind != "file" {
            return Err(Error::Msg("这不是文件".into()));
        }
        let ver = e.current_version().ok_or(Error::NotFound)?;
        Ok((
            v.root.clone(),
            v.meta.clone(),
            v.dek.clone(),
            e.id.clone(),
            ver.blob.clone(),
            ver.size,
        ))
    })?;
    let (root, meta, dek, entry_id, blob, size) = snap;
    ensure_outside_vault(&root, &meta, dest)?;
    let mut out = ExportOutcome { dest: dest.to_path_buf(), ..Default::default() };
    progress(TaskProgress {
        total_items: 1,
        total_bytes: size,
        current: dest
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        ..Default::default()
    });
    let (bytes, cancelled) = export_blob(&dek[..], &root, &entry_id, &blob, size, dest, cancel)?;
    out.cancelled = cancelled;
    if !cancelled {
        out.files = 1;
        out.bytes = bytes;
    }
    progress(TaskProgress {
        total_items: 1,
        done_items: 1,
        total_bytes: size,
        done_bytes: bytes,
        current: String::new(),
        scanning: false,
    });
    Ok(out)
}

/// 目标目录里挑一个没被占用的名字：`名字`、`名字 (2)`、`名字 (3)` …
fn unique_dir(parent: &Path, name: &str) -> PathBuf {
    let mut cand = parent.join(name);
    if !cand.exists() {
        return cand;
    }
    for n in 2..5000 {
        cand = parent.join(format!("{name} ({n})"));
        if !cand.exists() {
            return cand;
        }
    }
    parent.join(format!("{name}-{}", now_ts()))
}

/// 把一个文件夹连同内部所有内容解密导出到 `dest_parent` 下。
///
/// 目录结构照搬，文件按 4 MiB 分块解密；单个文件失败只记一条，不打断整批。
/// 目标端在同名时自动让位成「名字 (2)」，绝不覆盖用户已有的目录。
pub fn export_folder_to(
    state: &AppState,
    id: &str,
    dest_parent: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(TaskProgress),
) -> Result<ExportOutcome> {
    use std::collections::VecDeque;

    struct Node {
        rel: PathBuf,
        is_dir: bool,
        entry_id: String,
        blob: String,
        size: u64,
    }

    // 1) 只读快照整棵树，之后全部在锁外解密
    let (root, meta, dek, top_name, nodes, total_bytes) = state.read(|v| {
        let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
        if e.deleted_at.is_some() {
            return Err(Error::Msg("回收站里的文件夹不能导出，先恢复再导出".into()));
        }
        if e.kind != "dir" {
            return Err(Error::Msg("这不是文件夹".into()));
        }
        let mut nodes: Vec<Node> = Vec::new();
        let mut total = 0u64;
        let mut queue: VecDeque<(String, PathBuf, usize)> =
            VecDeque::from([(e.id.clone(), PathBuf::new(), 0usize)]);
        while let Some((cur, rel, depth)) = queue.pop_front() {
            if depth > 64 {
                continue;
            }
            let mut kids: Vec<&Entry> = v
                .index
                .entries
                .values()
                .filter(|c| c.parent == cur && c.deleted_at.is_none())
                .collect();
            kids.sort_by(|a, b| a.name.cmp(&b.name));
            for c in kids {
                let child = rel.join(&c.name);
                if c.kind == "dir" {
                    nodes.push(Node {
                        rel: child.clone(),
                        is_dir: true,
                        entry_id: c.id.clone(),
                        blob: String::new(),
                        size: 0,
                    });
                    queue.push_back((c.id.clone(), child, depth + 1));
                } else if let Some(ver) = c.current_version() {
                    total += ver.size;
                    nodes.push(Node {
                        rel: child,
                        is_dir: false,
                        entry_id: c.id.clone(),
                        blob: ver.blob.clone(),
                        size: ver.size,
                    });
                }
            }
        }
        Ok((v.root.clone(), v.meta.clone(), v.dek.clone(), e.name.clone(), nodes, total))
    })?;

    // 2) 建总目录并逐项写盘
    ensure_outside_vault(&root, &meta, dest_parent)?;
    std::fs::create_dir_all(dest_parent)?;
    let dir = unique_dir(dest_parent, &top_name);
    std::fs::create_dir_all(&dir)?;

    let mut out = ExportOutcome {
        dest: dir.clone(),
        ..Default::default()
    };
    let mut p = TaskProgress {
        total_items: nodes.len(),
        total_bytes,
        current: top_name,
        ..Default::default()
    };
    progress(p.clone());

    for node in &nodes {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            out.cancelled = true;
            break;
        }
        let dst = dir.join(&node.rel);
        let label = node.rel.display().to_string();
        if node.is_dir {
            if let Err(e) = std::fs::create_dir_all(&dst) {
                out.errors.push(format!("{label}: {e}"));
            }
        } else {
            // 先报「正在解谁」：大文件要解好几秒，名字先换过去
            p.current = label.clone();
            progress(p.clone());
            match export_blob(
                &dek[..],
                &root,
                &node.entry_id,
                &node.blob,
                node.size,
                &dst,
                cancel,
            ) {
                Ok((bytes, cancelled)) => {
                    if cancelled {
                        out.cancelled = true;
                        break;
                    }
                    out.files += 1;
                    out.bytes += bytes;
                }
                Err(e) => out.errors.push(format!("{label}: {e}")),
            }
        }
        p.done_items += 1;
        p.done_bytes += node.size;
        p.current = label;
        progress(p.clone());
    }

    Ok(out)
}

pub fn delete_entry(state: &AppState, id: &str) -> Result<()> {
    state.write(|v| v.delete_entry(id))
}

pub fn restore_entry(state: &AppState, id: &str) -> Result<()> {
    state.write(|v| v.restore_entry(id))
}

pub fn purge_entry(state: &AppState, id: &str) -> Result<()> {
    state.write(|v| v.purge_entry(id))
}

/// 清空回收站，返回销毁的条目数。
pub fn purge_trash(state: &AppState) -> Result<usize> {
    state.write(|v| v.purge_trash())
}

// ─────────────────────────── 版本历史 ───────────────────────────

pub fn list_versions(state: &AppState, id: &str) -> Result<Vec<VersionView>> {
    state.require("versions")?;
    state.read(|v| {
        let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
        let mut list: Vec<VersionView> = e
            .versions
            .iter()
            .map(|ver| VersionView {
                id: ver.id.clone(),
                size: ver.size,
                created_at: ver.created_at,
                pinned: ver.pinned,
                current: e.current.as_deref() == Some(ver.id.as_str()),
            })
            .collect();
        list.sort_by_key(|x| std::cmp::Reverse(x.created_at));
        Ok(list)
    })
}

pub fn restore_version(state: &AppState, id: &str, version_id: &str) -> Result<EntryView> {
    state.require("versions")?;
    state.write(|v| {
        let e = v.restore_version(id, version_id)?;
        Ok(to_view(&e))
    })
}

pub fn pin_version(state: &AppState, id: &str, version_id: &str, pinned: bool) -> Result<()> {
    state.require("versions")?;
    state.write(|v| v.pin_version(id, version_id, pinned))
}

// ─────────────────────────── 设置与备份 ───────────────────────────

/// 当前库的索引布局（设置面板展示用）。
#[derive(Serialize, Clone)]
pub struct IndexLayout {
    /// 库目录：vault.json + blobs 在这里。
    pub root: String,
    /// 索引实际所在目录。
    pub meta: String,
    /// 是否已分离（索引不在库目录里）。
    pub separated: bool,
    /// 索引文件数。
    pub files: usize,
}

pub fn index_layout(state: &AppState) -> Result<IndexLayout> {
    state.read(|v| {
        let files = std::fs::read_dir(&v.meta)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        let n = e.file_name().to_string_lossy().to_string();
                        n.starts_with("index") && n.ends_with(".enc")
                    })
                    .count()
            })
            .unwrap_or(0);
        Ok(IndexLayout {
            root: v.root.display().to_string(),
            meta: v.meta.display().to_string(),
            separated: v.meta != v.root,
            files,
        })
    })
}

/// 把索引移到 `target`（`None`/空 = 搬回库目录，即取消分离）。
/// 只在解锁状态下可用：需要先把内存里的索引落盘，搬的才是最新一版。
pub fn set_index_dir(state: &AppState, target: Option<&str>) -> Result<String> {
    let target = target.map(str::trim).filter(|s| !s.is_empty());
    let mut guard = state.vault.lock().unwrap();
    let v = guard.as_mut().ok_or(Error::Locked)?;

    // 搬运前先落盘，保证移走的是内存里最新的索引
    v.save_index()?;
    let want = target.map(PathBuf::from);
    let (moved, dir) = vault::move_index(&v.root, want.as_deref())?;
    if dir != v.meta {
        v.meta = dir.clone();
        // 在新位置再写一次，确保写指针和索引是最新的一版
        v.save_index()?;
    }
    let out = if dir == v.root {
        format!("已取消分离：索引回到库目录（搬回 {moved} 个文件）")
    } else {
        format!("索引已移到 {}（搬了 {moved} 个索引文件）", dir.display())
    };
    Ok(out)
}

pub fn get_settings(state: &AppState) -> Result<Settings> {
    state.read(|v| Ok(v.index.settings.clone()))
}

pub fn update_settings(state: &AppState, settings: Settings) -> Result<Settings> {
    state.write(|v| {
        v.index.settings = settings;
        v.save_index()?;
        Ok(v.index.settings.clone())
    })
}

pub fn backup_now(state: &AppState) -> Result<BackupReport> {
    // 注意：手动备份**不设门控**。红线之一是「备份（手动单目标）永远免费」——
    // 用户必须永远有办法把自己的密文复制出去。门控只覆盖「定时 + 多目标」，
    // 那部分由调度器控制，不在这个入口里。
    let (root, meta, cfg) = state.read(|v| {
        Ok((v.root.clone(), v.meta.clone(), v.index.settings.backup.clone()))
    })?;
    let rep = backup::run(&root, &meta, &cfg)?;
    state.write(|v| {
        v.index.settings.backup.last_backup_at = rep.at;
        v.index.settings.backup.last_result = rep.message.clone();
        v.save_index()
    })?;
    Ok(rep)
}

/// 一个空间在界面上的视图：来自 `vault.json` 的口令槽（不需要解密）。
#[derive(Serialize, Clone)]
pub struct SpaceView {
    pub ordinal: usize,
    pub id: String,
    pub primary: bool,
    /// 已经写过自己的索引（用过）
    pub initialized: bool,
    /// 旧库为 0
    pub created_at: i64,
    /// 当前这次解锁打开的是不是它
    pub current: bool,
}

/// 列出这个保险库里的全部空间（共几个、哪个正在用）。
pub fn list_spaces(state: &AppState) -> Result<Vec<SpaceView>> {
    let (root, cur_file) = state.read(|v| Ok((v.root.clone(), v.index_file.clone())))?;
    let cur_id = vault::slot_id_from_index_file(&cur_file);
    let spaces = vault::spaces(&root)?;
    Ok(spaces
        .into_iter()
        .map(|s| SpaceView {
            ordinal: s.ordinal,
            current: if s.primary {
                cur_id.is_none()
            } else {
                cur_id.as_deref() == Some(s.id.as_str())
            },
            id: s.id,
            primary: s.primary,
            initialized: s.initialized,
            created_at: s.created_at,
        })
        .collect())
}

/// 在当前保险库里新建一个独立空间。`auth` 是当前空间的口令（确认是本人）。
pub fn add_space(state: &AppState, auth: &str, new_password: &str) -> Result<()> {
    if new_password.trim().is_empty() {
        return Err(Error::Msg("新空间口令不能为空".into()));
    }
    state
        .read(|v| Ok(v.root.clone()))
        .and_then(|root| vault::add_space(&root, auth, new_password))?;
    state.kick_sync_now();
    Ok(())
}

/// 删除一个额外空间。主空间、以及当前正在使用的空间不能删。
///
/// 已用过的空间必须提供它自己的口令（用来解开它的索引、清掉它名下的密文块）。
pub fn remove_space(
    state: &AppState,
    slot_id: &str,
    password: Option<&str>,
) -> Result<vault::RemoveSpaceReport> {
    let (root, cur_file) = state.read(|v| Ok((v.root.clone(), v.index_file.clone())))?;
    if vault::slot_id_from_index_file(&cur_file).as_deref() == Some(slot_id) {
        return Err(Error::Msg(
            "当前正在使用的空间不能删除：先锁定，用主口令进入后再删".into(),
        ));
    }
    let rep = vault::remove_space(&root, slot_id, password)?;
    state.kick_sync_now();
    Ok(rep)
}

/// 修改**当前所在空间**的口令（只重新封装它的 DEK，文件不动）。
pub fn change_password(state: &AppState, old: &str, new: &str) -> Result<()> {
    if new.trim().is_empty() {
        return Err(Error::Msg("新口令不能为空".into()));
    }
    let (root, cur_file) = state.read(|v| Ok((v.root.clone(), v.index_file.clone())))?;
    let slot_id = match vault::slot_id_from_index_file(&cur_file) {
        Some(id) => id,
        None => vault::read_header(&root)?
            .keyslots
            .iter()
            .find(|s| s.kind == "password")
            .map(|s| s.id.clone())
            .ok_or(Error::BadPassword)?,
    };
    vault::change_slot_password(&root, &slot_id, old, new)?;
    state.kick_sync_now();
    Ok(())
}

// ─────────────────────────── 授权 ───────────────────────────

fn config_dir(state: &AppState) -> PathBuf {
    state
        .config_path
        .lock()
        .unwrap()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default()
}

/// 把「反截屏」应用到主窗口。返回是否真的生效（旧系统上会失败）。
pub fn apply_capture_guard(hwnd: isize, on: bool) -> bool {
    #[cfg(windows)]
    {
        capture::set_excluded(hwnd, on)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, on);
        false
    }
}

#[allow(dead_code)] // 授权 UI 尚未开放，接口保留
pub fn license_state(state: &AppState) -> LicenseView {
    state.license.lock().unwrap().view()
}

/// 应用级偏好。与保险库设置分开：这些是「这台机器怎么跑」的开关，
/// 不需要解锁也能读。
pub fn app_prefs(state: &AppState) -> AppPrefs {
    AppPrefs {
        capture_guard: state.config.lock().unwrap().capture_guard,
    }
}

#[allow(dead_code)] // 授权 UI 尚未开放，接口保留（后端能力与 Tauri 版对齐）
pub fn activate_license(state: &AppState, raw: &str) -> Result<LicenseView> {
    let dir = config_dir(state);
    let text = raw.trim().to_string();
    if text.is_empty() {
        return Err(Error::Msg("请粘贴授权文件的内容".into()));
    }
    let view = {
        let mut lic = state.license.lock().unwrap();
        lic.activate(&text)?
    };
    license::save(&dir, &text)?;

    // 刚激活的授权如果含反截屏能力，且用户没关掉这个开关，立刻生效。
    let guard_on = state.config.lock().unwrap().capture_guard;
    let has_noscreen = state.license.lock().unwrap().has("noscreen");
    if guard_on && has_noscreen {
        state.capture_apply_requested.store(true, Ordering::SeqCst);
    }
    Ok(view)
}

#[allow(dead_code)] // 授权 UI 尚未开放，接口保留
pub fn start_trial(state: &AppState) -> Result<LicenseView> {
    let started = {
        let mut cfg = state.config.lock().unwrap();
        if cfg.trial_started == 0 {
            cfg.trial_started = now_ts();
        }
        cfg.trial_started
    };
    state.save_config()?;
    {
        let mut lic = state.license.lock().unwrap();
        lic.set_trial_started(started);
    }

    let guard_on = state.config.lock().unwrap().capture_guard;
    if guard_on {
        state.capture_apply_requested.store(true, Ordering::SeqCst);
    }
    Ok(state.license.lock().unwrap().view())
}

#[allow(dead_code)] // 授权 UI 尚未开放，接口保留
pub fn remove_license(state: &AppState) -> Result<LicenseView> {
    state.license.lock().unwrap().clear();
    let dir = config_dir(state);
    let _ = std::fs::remove_file(license::license_path(&dir));
    // 授权没了，反截屏也随之关闭，避免「功能已失效但窗口还是黑的」这种困惑。
    if !state.license.lock().unwrap().has("noscreen") {
        state.capture_apply_requested.store(true, Ordering::SeqCst);
    }
    Ok(state.license.lock().unwrap().view())
}

pub fn set_capture_guard(state: &AppState, hwnd: isize, enabled: bool) -> Result<bool> {
    if enabled {
        state.require("noscreen")?;
    }
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.capture_guard = enabled;
    }
    state.save_config()?;
    Ok(apply_capture_guard(hwnd, enabled))
}

// ─────────────────────────── 全文搜索 ───────────────────────────

fn search_report_of(idx: Option<&search::SearchIndex>) -> SearchReport {
    match idx {
        Some(i) => SearchReport {
            docs: i.docs,
            truncated: i.truncated,
            ms: 0,
            built: true,
            built_at: i.built_at,
        },
        None => SearchReport {
            docs: 0,
            truncated: false,
            ms: 0,
            built: false,
            built_at: 0,
        },
    }
}

pub fn search_status(state: &AppState) -> SearchReport {
    let guard = state.search.lock().unwrap();
    search_report_of(guard.as_ref())
}

/// 后台建索引：解密几十 MB 不能冻 UI。完成或失败都通过 repaint 通知 UI。
pub fn search_build(state: &Arc<AppState>, ctx: egui::Context) -> Result<()> {
    state.require("search")?;
    // 先确认库还开着，给同步的错误反馈
    state.read(|_| Ok(()))?;
    if state.search_building.swap(true, Ordering::SeqCst) {
        return Ok(()); // 已经在建了
    }
    let st = Arc::clone(state);
    std::thread::spawn(move || {
        let t0 = std::time::Instant::now();
        let built = st.read(|v| Ok(search::build(v)));
        match built {
            Ok(idx) => {
                let rep = SearchReport {
                    docs: idx.docs,
                    truncated: idx.truncated,
                    ms: t0.elapsed().as_millis(),
                    built: true,
                    built_at: idx.built_at,
                };
                *st.search.lock().unwrap() = Some(idx);
                *st.last_search_report.lock().unwrap() = Some(rep);
            }
            Err(e) => {
                *st.last_error.lock().unwrap() = Some(e.to_string());
            }
        }
        st.search_building.store(false, Ordering::SeqCst);
        ctx.request_repaint();
    });
    Ok(())
}

pub fn search_query(state: &AppState, q: &str, limit: Option<usize>) -> Result<Vec<search::Hit>> {
    state.require("search")?;
    if q.trim().is_empty() {
        return Ok(Vec::new());
    }
    let guard = state.search.lock().unwrap();
    let idx = guard
        .as_ref()
        .ok_or_else(|| Error::Msg("搜索索引还没建好，请先点「建立索引」".into()))?;
    Ok(idx.query(q, limit.unwrap_or(60).clamp(1, 200)))
}

// ─────────────────────────── 定位 ───────────────────────────

/// 按 id 定位一条记录，并返回它到根目录的完整路径。
/// 全文搜索的命中项可能在任何子目录里，UI 需要这个才能「跳过去并选中」。
pub fn locate_entry(state: &AppState, id: &str) -> Result<Locate> {
    state.read(|v| {
        let e = v.index.entries.get(id).ok_or(Error::NotFound)?;
        let mut trail: Vec<Crumb> = Vec::new();
        let mut cur = e.parent.clone();
        // 防御环形父子关系：最多向上走 64 层
        for _ in 0..64 {
            if cur == "root" || cur.is_empty() {
                break;
            }
            let p = match v.index.entries.get(&cur) {
                Some(p) => p,
                None => break,
            };
            trail.push(Crumb {
                id: p.id.clone(),
                name: p.name.clone(),
            });
            cur = p.parent.clone();
        }
        trail.reverse();
        Ok(Locate {
            entry: to_view(e),
            trail,
        })
    })
}

// ─────────────────────────── 内容查重 ───────────────────────────

/// 一处「内容相同」的副本（回收站里的不算）。
#[derive(Serialize, Clone, Debug)]
pub struct DuplicateHit {
    pub id: String,
    pub name: String,
    /// 所在文件夹 id（双击定位用）
    pub parent: String,
    /// 所在目录，根目录显示为「全部文件」（与面包屑一致）
    pub folder: String,
    pub size: u64,
    pub modified_at: i64,
    /// 类型（image/video/audio/text/other），列表里给图标上色
    pub preview: String,
}

/// 解密比对的窗口大小。密文按条目派生密钥、每条随机 nonce，
/// 同样内容的两份文件密文毫无相似之处，只能解密后比明文。
const HASH_WINDOW: u64 = 4 * 1024 * 1024;

/// 流式算一个版本明文的 SHA-256（十六进制），内存占用与文件大小无关。
/// 只给旧库补指纹用——新文件在加密时就算好了。
fn sha_of_entry(state: &AppState, entry_id: &str, blob: &str, size: u64) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut pos = 0u64;
    while pos < size {
        let end = (pos + HASH_WINDOW).min(size);
        // 每次只拿 4 MiB：把锁让出去，自动保存、视频播放不会被一次查重卡住
        let buf = state.read(|v| v.read_blob_range(entry_id, blob, pos, end))?;
        if buf.is_empty() {
            return Err(Error::Corrupt);
        }
        h.update(&buf[..]);
        pos = end;
    }
    Ok(crate::crypto::hex(&h.finalize()))
}

/// 目录全路径，只用来在提示里说「在哪里」。
fn folder_label(v: &Vault, parent: &str) -> String {
    let mut names: Vec<String> = Vec::new();
    let mut cur = parent.to_string();
    for _ in 0..64 {
        if cur == "root" || cur.is_empty() {
            break;
        }
        let Some(p) = v.index.entries.get(&cur) else { break };
        names.push(p.name.clone());
        cur = p.parent.clone();
    }
    names.reverse();
    if names.is_empty() {
        "全部文件".into()
    } else {
        format!("全部文件 / {}", names.join(" / "))
    }
}

/// 查重的一次结果。
#[derive(Serialize, Clone, Debug, Default)]
pub struct DupReport {
    pub hits: Vec<DuplicateHit>,
    /// 文件超过 `DUP_MAX_BYTES`，没有做内容比对（原值，用来说明为什么没查）
    pub skipped_size: Option<u64>,
    /// 没比成的同大小候选份数：旧库里没指纹的超大文件，或一次要现算的份数超限
    pub truncated: usize,
}

/// 现算指纹的大小上限。
///
/// 新入库的文件在加密时就把指纹算好了，多大都能查——几 GB 的视频也是瞬间。
/// 这个上限只约束**旧库**里没有指纹的文件：现算要把整份明文解出来再哈希，
/// 实测（release，本机 SSD）约 3.8 ms/MB，8 MB 的照片 30 ms 无感，
/// 2 GB 的视频却是十几秒起步。所以超限就不现算，角标上老实说「未查重」。
pub const DUP_MAX_BYTES: u64 = 16 << 20;

/// 一次查重里最多给几个旧文件现算指纹。
/// 旧库升级后第一次打开某个文件时最多补算这么多，其余的等下次。
pub const DUP_MAX_CANDIDATES: usize = 6;

/// 查重用的只读快照：一个文件的当前版本，不含明文。
struct DupCand {
    id: String,
    name: String,
    parent: String,
    size: u64,
    version_id: String,
    blob: String,
    hash: String,
    modified_at: i64,
    preview: String,
}

impl DupCand {
    fn of(e: &Entry) -> Option<DupCand> {
        let v = e.current_version()?;
        Some(DupCand {
            id: e.id.clone(),
            name: e.name.clone(),
            parent: e.parent.clone(),
            size: v.size,
            version_id: v.id.clone(),
            blob: v.blob.clone(),
            hash: v.hash.clone(),
            modified_at: e.modified_at,
            preview: classify(&e.mime, &e.name).to_string(),
        })
    }
}

/// 找出与 `id` 内容完全相同的其他文件。
///
/// 比的是入库时顺手算好的明文指纹，不再解密候选——库里有一万个文件、
/// 或者候选是几个 GB 的视频，都只是一次字符串比较。
/// 只有旧库（版本上没有指纹）才退回「解密 + 现算」，且限量、结果写回索引。
pub fn find_duplicates(state: &AppState, id: &str) -> Result<DupReport> {
    // 1) 只读快照：目标 + 所有未删除的同大小文件。只碰索引，不解密任何东西。
    let (target, cands) = state.read(|v| {
        let target = match v.index.entries.get(id) {
            Some(e) if e.kind == "file" && e.deleted_at.is_none() => DupCand::of(e),
            _ => None,
        };
        let Some(target) = target else {
            return Ok((None, Vec::new()));
        };
        let cands: Vec<DupCand> = v
            .index
            .entries
            .values()
            .filter(|c| c.kind == "file" && c.deleted_at.is_none() && c.id != target.id)
            .filter_map(DupCand::of)
            // 先按大小筛：指纹相同必然同大小，这一步只是让旧文件少算几次
            .filter(|c| c.size == target.size)
            .collect();
        Ok((Some(target), cands))
    })?;
    let Some(target) = target else {
        return Ok(DupReport::default());
    };

    // 2) 目标指纹：入库时算过就直接用，旧文件现算（太大就不查）
    let mut backfill: Vec<(String, String, String)> = Vec::new();
    let want = if !target.hash.is_empty() {
        target.hash.clone()
    } else {
        if target.size > DUP_MAX_BYTES {
            return Ok(DupReport { skipped_size: Some(target.size), ..Default::default() });
        }
        let h = sha_of_entry(state, &target.id, &target.blob, target.size)?;
        backfill.push((target.id.clone(), target.version_id.clone(), h.clone()));
        h
    };

    // 3) 逐个候选比指纹
    let mut same: Vec<DupCand> = Vec::new();
    let mut truncated = 0usize;
    let mut computed = 0usize;
    for c in cands {
        let h = if !c.hash.is_empty() {
            c.hash.clone()
        } else if c.size > DUP_MAX_BYTES || computed >= DUP_MAX_CANDIDATES {
            // 旧文件，又太大或已经补算够多：这次不比，如实报个数
            truncated += 1;
            continue;
        } else {
            computed += 1;
            match sha_of_entry(state, &c.id, &c.blob, c.size) {
                Ok(h) => {
                    backfill.push((c.id.clone(), c.version_id.clone(), h.clone()));
                    h
                }
                // 单个候选解不开（文件被外部动过）不该让整次查重失败
                Err(_) => {
                    truncated += 1;
                    continue;
                }
            }
        };
        if h == want {
            same.push(c);
        }
    }

    // 4) 补算出来的指纹写回索引：同一个文件下次查就只剩比较。
    //    一次最多补 7 条，写索引是一次性的；失败也不影响这次的结论。
    if !backfill.is_empty() {
        let _ = state.write(|v| {
            for (eid, vid, h) in &backfill {
                v.fill_version_hash(eid, vid, h);
            }
            v.save_index()
        });
    }

    if same.is_empty() {
        return Ok(DupReport { truncated, ..Default::default() });
    }

    // 5) 补上「在哪里」，按目录排一下，弹层里读起来顺
    let hits = state.read(|v| {
        let mut hits: Vec<DuplicateHit> = same
            .iter()
            .map(|c| DuplicateHit {
                id: c.id.clone(),
                name: c.name.clone(),
                parent: c.parent.clone(),
                folder: folder_label(v, &c.parent),
                size: c.size,
                modified_at: c.modified_at,
                preview: c.preview.clone(),
            })
            .collect();
        hits.sort_by(|a, b| a.folder.cmp(&b.folder).then_with(|| a.name.cmp(&b.name)));
        Ok(hits)
    })?;

    Ok(DupReport { hits, skipped_size: None, truncated })
}

// ─────────────────────────── 全库查重（重复文件页） ───────────────────────────

/// 一组内容完全相同的文件。
#[derive(Serialize, Clone, Debug, Default)]
pub struct DuplicateGroup {
    pub size: u64,
    pub hash: String,
    pub entries: Vec<DuplicateHit>,
    /// 删到只剩一份能省下的空间：size × (份数 − 1)
    pub wasted: u64,
}

/// 一次全库查重的结果。
#[derive(Serialize, Clone, Debug, Default)]
pub struct DuplicateGroups {
    /// 按「能省的空间」从大到小排；组太多时只保留前 `DUP_GROUPS_LIMIT` 组
    pub groups: Vec<DuplicateGroup>,
    pub group_count: usize,
    /// 参与重复的文件总数（每一份都算）
    pub files: usize,
    /// 所有组加起来能省的空间
    pub wasted: u64,
    /// 同大小、但旧库没有指纹也没补算的文件数：结论「没查全」
    pub unchecked: usize,
    /// 因太多没列出来的组数
    pub hidden_groups: usize,
}

/// 后台补算旧文件指纹的上限（全库一次）。旧库升级后第一次打开重复文件页
/// 会补一轮，之后指纹就留在索引里，再查是纯字符串比较。
const DUP_SCAN_MAX_FILES: usize = 128;
const DUP_SCAN_MAX_BYTES: u64 = 256 << 20;
/// 一次最多回多少组，避免几万组把界面拖死
const DUP_GROUPS_LIMIT: usize = 300;

/// 只读现有指纹的全库查重：不碰密文，进页面先立刻有一版结果。
pub fn duplicate_groups(state: &AppState) -> Result<DuplicateGroups> {
    collect_duplicate_groups(state, false)
}

/// 全库查重 + 限量补算旧文件指纹（后台线程跑，别在 UI 线程调用）。
pub fn duplicate_groups_deep(state: &AppState) -> Result<DuplicateGroups> {
    collect_duplicate_groups(state, true)
}

fn collect_duplicate_groups(state: &AppState, deep: bool) -> Result<DuplicateGroups> {
    // 1) 只读快照：先按大小分桶。大小不同绝不可能是同一份内容。
    let mut buckets: std::collections::HashMap<u64, Vec<DupCand>> = Default::default();
    state.read(|v| {
        for e in v.index.entries.values() {
            if e.kind != "file" || e.deleted_at.is_some() {
                continue;
            }
            if let Some(c) = DupCand::of(e) {
                buckets.entry(c.size).or_default().push(c);
            }
        }
        Ok(())
    })?;
    buckets.retain(|_, v| v.len() >= 2);

    // 2) 比指纹：有指纹的直接用；旧文件在 deep 模式下限量现算
    let mut unchecked = 0usize;
    let mut budget_files = DUP_SCAN_MAX_FILES;
    let mut budget_bytes = DUP_SCAN_MAX_BYTES;
    let mut backfill: Vec<(String, String, String)> = Vec::new();
    let mut by_hash: std::collections::HashMap<String, Vec<DupCand>> = Default::default();

    for cands in buckets.into_values() {
        for c in cands {
            let h = if !c.hash.is_empty() {
                c.hash.clone()
            } else if deep
                && c.size <= DUP_MAX_BYTES
                && budget_files > 0
                && budget_bytes >= c.size
            {
                match sha_of_entry(state, &c.id, &c.blob, c.size) {
                    Ok(h) => {
                        budget_files -= 1;
                        budget_bytes -= c.size;
                        backfill.push((c.id.clone(), c.version_id.clone(), h.clone()));
                        h
                    }
                    // 单个文件解不开不该让整次查重失败
                    Err(_) => {
                        unchecked += 1;
                        continue;
                    }
                }
            } else {
                unchecked += 1;
                continue;
            };
            by_hash.entry(h).or_default().push(c);
        }
    }

    // 3) 补算出来的指纹写回索引，下次就只剩比较
    if !backfill.is_empty() {
        let _ = state.write(|v| {
            for (eid, vid, h) in &backfill {
                v.fill_version_hash(eid, vid, h);
            }
            v.save_index()
        });
    }

    // 4) 补「在哪里」，并算清每组能省多少
    let mut all: Vec<DuplicateGroup> = state.read(|v| {
        let mut out: Vec<DuplicateGroup> = Vec::new();
        for (hash, cands) in &by_hash {
            if cands.len() < 2 {
                continue;
            }
            let mut entries: Vec<DuplicateHit> = cands
                .iter()
                .map(|c| DuplicateHit {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    parent: c.parent.clone(),
                    folder: folder_label(v, &c.parent),
                    size: c.size,
                    modified_at: c.modified_at,
                    preview: c.preview.clone(),
                })
                .collect();
            entries.sort_by(|a, b| {
                a.folder
                    .cmp(&b.folder)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let size = entries[0].size;
            out.push(DuplicateGroup {
                size,
                hash: hash.clone(),
                wasted: size.saturating_mul(entries.len().saturating_sub(1) as u64),
                entries,
            });
        }
        Ok(out)
    })?;

    // 能省得多的排前面；同空间时副本多的优先
    all.sort_by(|a, b| {
        b.wasted
            .cmp(&a.wasted)
            .then_with(|| b.entries.len().cmp(&a.entries.len()))
            .then_with(|| b.size.cmp(&a.size))
    });

    let group_count = all.len();
    let files: usize = all.iter().map(|g| g.entries.len()).sum();
    let wasted: u64 = all.iter().map(|g| g.wasted).sum();
    let hidden_groups = all.len().saturating_sub(DUP_GROUPS_LIMIT);
    all.truncate(DUP_GROUPS_LIMIT);

    Ok(DuplicateGroups {
        groups: all,
        group_count,
        files,
        wasted,
        unchecked,
        hidden_groups,
    })
}

/// 按 id 取单个未删除条目的视图（重复文件列表点进去时用）。
pub fn entry_view(state: &AppState, id: &str) -> Option<EntryView> {
    state
        .read(|v| {
            Ok(v.index
                .entries
                .get(id)
                .filter(|e| e.deleted_at.is_none())
                .map(to_view))
        })
        .ok()
        .flatten()
}

// ─────────────────────── 隐私输入的 IME 解绑 ───────────────────────

/// 进入隐私输入时解绑系统输入法，退出时恢复。
///
/// **失败不阻断**：UI 层（焦点不在可编辑控件上）本身就不触发输入法，
/// 这里只是加固。加固失败就让用户打不了字，那是本末倒置。
pub fn set_ime_isolated(hwnd: isize, on: bool) -> bool {
    if let Err(e) = crate::ime::set_isolated(hwnd, on) {
        eprintln!("[ime] 解绑系统输入法失败：{e}");
        return false;
    }
    true
}

/// 把系统输入法还回来（解绑过就重建、关闭着就打开）。
/// 给需要中文的系统输入框用，例如检查器里的改名框。
pub fn ensure_ime_available(hwnd: isize) -> bool {
    crate::ime::ensure_ime_available(hwnd)
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn data_folder_beside_program_enables_portable_mode() {
        let base = std::env::temp_dir().join("xv-portable-tests-base");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // 没有 data 目录：不算便携模式
        assert!(portable_dir_in(&base).is_none(), "没有 data 目录时应使用系统目录");
        // 有同名普通文件而不是文件夹：同样不算
        std::fs::write(base.join("data"), "not a dir").unwrap();
        assert!(portable_dir_in(&base).is_none(), "data 是文件时不能当便携目录");
        std::fs::remove_file(base.join("data")).unwrap();
        // 建出 data 文件夹：自动启用，解析结果就是 <base>/data
        std::fs::create_dir_all(base.join("data")).unwrap();
        assert_eq!(portable_dir_in(&base), Some(base.join("data")));
        let _ = std::fs::remove_dir_all(&base);
    }
}