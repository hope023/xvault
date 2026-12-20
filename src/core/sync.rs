//! 实时镜像同步：库内容一变就把密文文件同步到同步盘目录。
//!
//! 和 `backup` 的区别是语义而不是实现：
//! - `backup` 只增不减，用来留历史/回滚；
//! - `sync` 是镜像，目标端始终等于源端，删除也会跟着删（可关）。
//!
//! 触发方式是**事件驱动**，不是定时器：库的每次写操作（导入、保存、改名、
//! 移动、删除、恢复、彻底删除……）都会往后台线程发一个“有变化”的信号。
//! 后台线程按设置里的防抖秒数合并信号，再跑一次增量复制，避免编辑器
//! 800ms 自动保存把 2.7 MB 的索引反复上传。
//!
//! 复制顺序刻意做成：先 blob，再 vault.json，最后 index —— 这样即使中途
//! 超时/退出，目标端也停留在一个“索引所引用的块都已经存在”的旧一致状态，
//! 不会出现“索引指着还没传完的 blob”。

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;

use eframe::egui;

use crate::state::AppState;
use crate::store::SyncSettings;

/// 同步目标目录下固定使用的子目录名，避免误删目标根目录里的其它文件。
const SUBDIR: &str = "xvault";
/// 复制中的临时后缀。源目录不会出现，目标端残留由下一次运行清掉。
const PART_SUFFIX: &str = ".xvault-part";

#[derive(Clone, Debug, Serialize, Default)]
pub struct SyncReport {
    pub at: i64,
    pub ok: bool,
    pub copied: u64,
    pub deleted: u64,
    pub bytes: u64,
    pub target: String,
    pub message: String,
}

/// 后台线程拿到的一份任务快照。设置改了会再发一份新的，后到的覆盖先到的。
#[derive(Clone, Debug)]
pub struct SyncJob {
    pub enabled: bool,
    pub root: PathBuf,
    /// 索引目录。与 root 不同时说明用户把索引挪出去了，本模块不支持。
    pub meta: PathBuf,
    pub target: String,
    pub mirror_delete: bool,
    pub debounce_secs: u32,
}

impl SyncJob {
    pub fn new(root: PathBuf, meta: PathBuf, s: &SyncSettings) -> Self {
        Self {
            enabled: s.enabled,
            root,
            meta,
            target: s.target.trim().to_string(),
            mirror_delete: s.mirror_delete,
            debounce_secs: s.debounce_secs.clamp(1, 600),
        }
    }
}

fn is_part(name: &str) -> bool {
    name.ends_with(PART_SUFFIX)
}

fn is_index(name: &str) -> bool {
    name.starts_with("index") && name.ends_with(".enc")
}

fn mtime_secs(md: &fs::Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
        .max(0)
}

fn looks_like_vault(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        let n = e.file_name().to_string_lossy().to_string();
        n == "vault.json" || is_index(&n)
    })
}

/// 递归列出相对路径（文件与目录）。跳过符号链接，避免跑出库目录。
fn collect_rel(
    base: &Path,
    dir: &Path,
    files: &mut Vec<PathBuf>,
    dirs: &mut HashSet<PathBuf>,
) -> io::Result<()> {
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        let ft = ent.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let path = ent.path();
        let rel = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
        if ft.is_dir() {
            dirs.insert(rel.clone());
            collect_rel(base, &path, files, dirs)?;
        } else if ft.is_file() {
            let name = ent.file_name().to_string_lossy().to_string();
            if is_part(&name) || name.ends_with(".tmp") {
                continue;
            }
            files.push(rel);
        }
    }
    Ok(())
}

/// 目标端有、源端没有的文件和空目录。只在 `mirror_delete` 时执行。
fn prune_extra(
    base: &Path,
    dir: &Path,
    files: &HashSet<PathBuf>,
    dirs: &HashSet<PathBuf>,
    rep: &mut SyncReport,
) -> io::Result<bool> {
    let mut empty = true;
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        let ft = ent.file_type()?;
        let path = ent.path();
        let rel = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
        if ft.is_dir() {
            if prune_extra(base, &path, files, dirs, rep)? {
                // 源里没有这个目录，且删完子项后它空了，整个目录一起删
                if !dirs.contains(&rel) {
                    let _ = fs::remove_dir(&path);
                    continue;
                }
            }
            empty = false;
        } else if ft.is_file() {
            let name = ent.file_name().to_string_lossy().to_string();
            if is_part(&name) || name.ends_with(".tmp") {
                let _ = fs::remove_file(&path);
                continue;
            }
            if !files.contains(&rel) {
                fs::remove_file(&path)?;
                rep.deleted += 1;
            } else {
                empty = false;
            }
        }
    }
    Ok(empty)
}

fn copy_one(src: &Path, dst: &Path, force: bool) -> io::Result<u64> {
    let src_md = fs::metadata(src)?;
    if !force {
        if let Ok(dst_md) = fs::metadata(dst) {
            if dst_md.len() == src_md.len() && mtime_secs(&src_md) <= mtime_secs(&dst_md) {
                return Ok(0);
            }
        }
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let pid = std::process::id();
    let part = dst.with_file_name(format!(
        ".{}{}-{}",
        dst.file_name().unwrap_or_default().to_string_lossy(),
        pid,
        PART_SUFFIX
    ));
    let _ = fs::remove_file(&part);
    fs::copy(src, &part)?;
    // Windows 上 rename 会替换已存在的目标；part 与目标同目录，所以是原子的。
    fs::rename(&part, dst)?;
    Ok(src_md.len())
}

fn cleanup_parts(dir: &Path) -> io::Result<()> {
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        let ft = ent.file_type()?;
        let path = ent.path();
        if ft.is_dir() {
            cleanup_parts(&path)?;
        } else if ft.is_file() {
            let name = ent.file_name().to_string_lossy().to_string();
            if is_part(&name) {
                let _ = fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

/// 扫描库目录，拆成 (非索引文件, 索引文件, 目录集合)。
fn scan(root: &Path) -> io::Result<(Vec<PathBuf>, Vec<PathBuf>, HashSet<PathBuf>)> {
    let mut files = Vec::new();
    let mut dirs = HashSet::new();
    collect_rel(root, root, &mut files, &mut dirs)?;
    let mut payload = Vec::new();
    let mut indexes = Vec::new();
    for rel in files {
        let name = rel.file_name().unwrap_or_default().to_string_lossy().to_string();
        if is_index(&name) {
            indexes.push(rel);
        } else {
            payload.push(rel);
        }
    }
    // 先 index-<slot>，最后 index.enc：主索引永远最后落盘。
    indexes.sort_by_key(|p| p.file_name().unwrap_or_default().to_string_lossy() == "index.enc");
    Ok((payload, indexes, dirs))
}

/// 执行一次增量镜像。不会返回 Err：失败写进报告，便于 UI 展示。
pub fn run(job: &SyncJob, deadline: Option<Instant>) -> SyncReport {
    let mut rep = SyncReport {
        at: crate::store::now_ts(),
        ..Default::default()
    };

    if !job.enabled {
        rep.message = "实时同步未启用".into();
        return rep;
    }
    if job.target.is_empty() {
        rep.ok = true;
        rep.message = "还没有设置同步位置".into();
        return rep;
    }

    // 索引被挪到独立目录后，库目录里只剩不可变的 blob，镜像单侧的 root
    // 会缺索引、拼出打不开的库。这种布局请直接用网盘客户端备份库目录。
    if job.meta != job.root {
        rep.message =
            "索引目录已分离：本程序内的实时同步不支持这种布局，请用网盘客户端直接备份库目录".into();
        return rep;
    }

    let root = &job.root;
    if !root.is_dir() {
        rep.message = "库目录不存在".into();
        return rep;
    }
    let target_root = PathBuf::from(&job.target);
    let dest = target_root.join(SUBDIR);
    rep.target = dest.display().to_string();

    // 防止把库同步进它自己，或者把目标指到库的上级导致递归复制。
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
    let canon_dest = fs::canonicalize(&dest).unwrap_or_else(|_| dest.clone());
    if canon_dest.starts_with(&canon_root) || canon_root.starts_with(&canon_dest) {
        rep.message = "同步位置不能是库目录本身或它的子目录/上级目录".into();
        return rep;
    }

    // 目标目录非空但不像保险库镜像时拒绝动手，避免误删用户自己的文件。
    if dest.exists() {
        let non_empty = fs::read_dir(&dest).map(|mut rd| rd.next().is_some()).unwrap_or(false);
        if non_empty && !looks_like_vault(&dest) {
            rep.message = "目标 xvault 目录非空且不像保险库镜像，已拒绝同步".into();
            return rep;
        }
    }

    if let Err(e) = fs::create_dir_all(&dest) {
        rep.message = format!("创建同步目录失败：{e}");
        return rep;
    }

    let mut timeout = false;
    let check = |deadline: Option<Instant>| -> bool {
        deadline.is_some_and(|d| Instant::now() >= d)
    };

    // 阶段 1：先传所有非索引文件（blob + vault.json），多扫几遍直到这一遍
    // 没有新内容，避免“复制过程中又导入了文件”被漏掉。
    let mut payload: Vec<PathBuf> = Vec::new();
    let mut indexes: Vec<PathBuf> = Vec::new();
    let mut dirs: HashSet<PathBuf> = HashSet::new();
    let mut passes = 0u32;
    loop {
        passes += 1;
        let parts = match scan(root) {
            Ok(v) => v,
            Err(e) => {
                rep.message = format!("读取库目录失败：{e}");
                return rep;
            }
        };
        payload = parts.0;
        indexes = parts.1;
        dirs = parts.2;
        let mut pass_bytes = 0u64;
        for rel in &payload {
            if check(deadline) {
                timeout = true;
                break;
            }
            let src = root.join(rel);
            let dst = dest.join(rel);
            match copy_one(&src, &dst, false) {
                Ok(0) => {}
                Ok(n) => {
                    rep.copied += 1;
                    rep.bytes += n;
                    pass_bytes += n;
                }
                Err(e) => {
                    rep.message = format!("复制 {} 失败：{e}", rel.display());
                    return rep;
                }
            }
        }
        if timeout || pass_bytes == 0 || passes >= 3 {
            break;
        }
    }

    if timeout {
        rep.message = "本次到超时上限，索引留到下次再传（目标端保持上一版一致状态）".into();
        return rep;
    }

    // 阶段 2：索引最后复制。此时索引引用的 blob 都已在目标端。
    for rel in &indexes {
        let src = root.join(rel);
        let dst = dest.join(rel);
        // 索引每次保存都重写，大小可能不变；这里不做 mtime 跳过，直接覆盖。
        match copy_one(&src, &dst, true) {
            Ok(0) => {}
            Ok(n) => {
                rep.copied += 1;
                rep.bytes += n;
            }
            Err(e) => {
                rep.message = format!("复制 {} 失败：{e}", rel.display());
                return rep;
            }
        }
    }

    // 阶段 3：索引复制完再补一遍非索引文件。索引快照之后才落盘的新块
    // 不会被这版索引引用，但多传一份也只是多占空间，不会破坏一致性。
    let parts = match scan(root) {
        Ok(v) => v,
        Err(e) => {
            rep.message = format!("读取库目录失败：{e}");
            return rep;
        }
    };
    payload = parts.0;
    dirs = parts.2;
    for rel in &payload {
        let src = root.join(rel);
        let dst = dest.join(rel);
        match copy_one(&src, &dst, false) {
            Ok(0) => {}
            Ok(n) => {
                rep.copied += 1;
                rep.bytes += n;
            }
            Err(e) => {
                rep.message = format!("复制 {} 失败：{e}", rel.display());
                return rep;
            }
        }
    }

    // 阶段 4：镜像删除。没开镜像就只清掉上次中断留下的半成品。
    if job.mirror_delete {
        let mut file_set: HashSet<PathBuf> = payload.iter().cloned().collect();
        file_set.extend(parts.1.iter().cloned());
        if let Err(e) = prune_extra(&dest, &dest, &file_set, &dirs, &mut rep) {
            rep.message = format!("清理目标端多余文件失败：{e}");
            return rep;
        }
    } else {
        let _ = cleanup_parts(&dest);
    }

    rep.ok = true;
    rep.message = format!(
        "已同步 {} 个文件（{}），删除 {} 个",
        rep.copied,
        humans(rep.bytes),
        rep.deleted
    );
    rep
}

fn humans(bytes: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{:.1} {}", v, U[i])
}

/// 启动后台线程。所有触发都走 `AppState::kick_sync`，这里只负责消费。
pub fn spawn(state: Arc<AppState>, ctx: egui::Context) {
    let (tx, rx) = mpsc::channel::<SyncJob>();
    *state.sync_tx.lock().unwrap() = Some(tx);

    std::thread::Builder::new()
        .name("xvault-sync".into())
        .spawn(move || loop {
            let mut job = match rx.recv() {
                Ok(j) => j,
                Err(_) => return,
            };
            // 防抖：在等待窗口内继续收新任务，用最后一份设置干活。
            loop {
                match rx.recv_timeout(Duration::from_secs(job.debounce_secs as u64)) {
                    Ok(next) => job = next,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }

            state.sync_busy.store(true, Ordering::SeqCst);
            let rep = run(&job, None);
            state.sync_busy.store(false, Ordering::SeqCst);
            *state.sync_report.lock().unwrap() = Some(rep);
            ctx.request_repaint();
        })
        .ok();
}

/// 退出前尽力刷一次：最多等到 `limit`，没传完的下次启动继续。
pub fn flush_on_exit(state: &AppState, limit: Duration) {
    state.kick_sync_now();
    // 给后台线程一点时间把任务捡起来；否则“发完立刻退出”可能一次都没跑到。
    std::thread::sleep(Duration::from_millis(250));
    let deadline = Instant::now() + limit;
    while state.sync_busy.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "xvault-sync-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn job(root: &Path, target: &Path, mirror: bool) -> SyncJob {
        SyncJob {
            enabled: true,
            root: root.to_path_buf(),
            meta: root.to_path_buf(),
            target: target.display().to_string(),
            mirror_delete: mirror,
            debounce_secs: 1,
        }
    }

    #[test]
    fn copies_then_mirrors_deletions() {
        let root = tmpdir("root");
        let target = tmpdir("target");
        fs::write(root.join("vault.json"), b"v").unwrap();
        fs::write(root.join("index.enc"), b"i1").unwrap();
        fs::create_dir_all(root.join("blobs/aa")).unwrap();
        fs::write(root.join("blobs/aa/a.bin"), b"aaaa").unwrap();

        let rep = run(&job(&root, &target, true), None);
        assert!(rep.ok, "{}", rep.message);
        let dest = target.join(SUBDIR);
        assert_eq!(fs::read(dest.join("index.enc")).unwrap(), b"i1");
        assert_eq!(fs::read(dest.join("blobs/aa/a.bin")).unwrap(), b"aaaa");

        // 修改索引
        fs::write(root.join("index.enc"), b"i2-longer").unwrap();
        let rep = run(&job(&root, &target, true), None);
        assert!(rep.ok, "{}", rep.message);
        assert_eq!(fs::read(dest.join("index.enc")).unwrap(), b"i2-longer");

        // 删除 blob：镜像模式应跟着删
        fs::remove_file(root.join("blobs/aa/a.bin")).unwrap();
        let rep = run(&job(&root, &target, true), None);
        assert!(rep.ok, "{}", rep.message);
        assert!(!dest.join("blobs/aa/a.bin").exists());
        assert_eq!(rep.deleted, 1);

        // 非镜像模式不删
        fs::write(root.join("blobs/aa/b.bin"), b"bb").unwrap();
        let _ = run(&job(&root, &target, false), None);
        fs::remove_file(root.join("blobs/aa/b.bin")).unwrap();
        let _ = run(&job(&root, &target, false), None);
        assert!(dest.join("blobs/aa/b.bin").exists());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&target);
    }

    #[test]
    fn refuses_unrelated_target() {
        let root = tmpdir("root2");
        let target = tmpdir("target2");
        fs::write(root.join("index.enc"), b"i").unwrap();
        fs::create_dir_all(target.join(SUBDIR)).unwrap();
        fs::write(target.join(SUBDIR).join("my-notes.txt"), b"keep").unwrap();

        let rep = run(&job(&root, &target, true), None);
        assert!(!rep.ok);
        assert!(target.join(SUBDIR).join("my-notes.txt").exists());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&target);
    }
}
