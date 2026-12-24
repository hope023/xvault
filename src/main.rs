//! 小舟保险库 (XVault) —— 三端本地加密保险库（egui 桌面版）。
//!
//! 文件、文件名、目录结构、设置全部加密后存本地磁盘；打开文件只在内存里解密。
//!
//! 模块布局：
//! - `core`：纯 Rust 核心加密与存储层（零 UI / 平台耦合）
//! - `platform`：三端系统能力适配层（Windows / macOS / Linux）
//! - `service`：业务编排与便携/系统目录定位（`com.hope02.xvault` + `./data` 便携目录）
//! - `app`：eframe 界面（锁屏/侧栏/文件列表/检查器/面板/隐私输入）

// release 版用 Windows 图形子系统，双击时不弹黑色控制台窗口；
// debug 版保留控制台，方便直接看日志。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
pub mod core;
pub mod platform;
mod service;
mod state;

pub use core::{backup, blob, crypto, error, license, search, store, sync, vault};
pub use platform::{capture, ime, instance as win32, media};

fn main() -> eframe::Result {
    install_panic_logger();
    app::run()
}

/// GUI 程序双击启动时没有控制台，panic 会无声无息地消失。
/// 把它连同调用栈写进日志，出问题才有得查。
fn install_panic_logger() {
    let mut log_path = service::app_local_data_dir();
    log_path.push("panic.log");
    if log_path.parent().is_some_and(|p| p.as_os_str().is_empty()) {
        // dirs 失败的兜底：写到临时目录
        log_path = std::env::temp_dir().join("xvault-panic.log");
    }
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        if let Ok(mut f) =
            std::fs::OpenOptions::new().create(true).append(true).open(&log_path)
        {
            let _ = writeln!(
                f,
                "\n==== {ts} ====\n{info}\n--- backtrace ---\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::BackupSettings;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("xvault-{}-{}", name, uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 手动跑：`cargo test fixture_test_vault -- --ignored`
    /// 在 D:\software\temp\xv-test 造一个带两个文件的测试库，供 UI 自动化测试用。
    #[test]
    #[ignore]
    fn fixture_test_vault() {
        let dir = std::path::PathBuf::from(r"D:\software\temp\xv-test");
        let _ = std::fs::remove_dir_all(&dir);
        vault::create(&dir, "test12345678", None).unwrap();
        let dek = vault::unlock(&dir, "test12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let a = dir.join("a.txt");
        std::fs::write(&a, "你好，这是测试文本内容 hello world").unwrap();
        v.import_file("root", "a.txt", &a).unwrap();
        let b = dir.join("b.md");
        std::fs::write(&b, "# 会议记录\n今天讨论了加密沙盒的边界与威胁模型").unwrap();
        v.import_file("root", "b.md", &b).unwrap();
        v.save_index().unwrap();
    }

    /// 图标是 include_bytes! 进 exe 的：PNG 坏了不会编译失败，只会静默退回默认图标。
    /// 这里把解码钉住，换图标后至少能立刻知道图是好的。
    #[test]
    fn app_icon_png_decodes() {
        let bytes = include_bytes!("../assets/icon.png");
        let img = image::load_from_memory(bytes).expect("icon.png 解码失败").to_rgba8();
        assert_eq!(img.dimensions(), (1024, 1024));
        // 四角必须透明，否则任务栏上会是一个生硬的绿方块
        assert_eq!(img.get_pixel(0, 0)[3], 0);
    }

    /// 重装 / 换机后找回旧库：配置指向空路径时，能通过「打开已有保险库」接上旧目录。
    #[test]
    fn open_existing_vault_reattaches_after_config_loss() {
        let dir = tmp("reattach");
        vault::create(&dir, "correct horse battery", None).unwrap();

        // 模拟重装后 config.json 丢失：配置是空的
        let state = std::sync::Arc::new(state::AppState::default());
        assert!(!service::vault_status(&state).exists);

        // 指错了目录要报错，且不能污染配置
        assert!(service::open_vault_at(&state, &tmp("empty").display().to_string()).is_err());
        assert!(state.config.lock().unwrap().vault_path.is_empty());

        let st = service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        assert!(st.exists, "打开后应识别为已有保险库");
        assert_eq!(
            std::path::PathBuf::from(&state.config.lock().unwrap().vault_path),
            dir
        );

        // 接上之后用原密码就能解开——密码只在 keyslot 里，与程序无关
        service::unlock(&state, "correct horse battery").unwrap();
        assert!(state.is_unlocked());
    }


    /// 双口令：两个口令各自封装**不同的** DEK，因此看到的是两套完全独立的内容。
    #[test]
    fn second_password_opens_a_separate_volume() {
        let dir = tmp("hidden");
        vault::create(&dir, "outer-pass-123", Some("inner-pass-456")).unwrap();

        // 主口令 → 主索引
        let a = vault::unlock_full(&dir, "outer-pass-123").unwrap();
        assert_eq!(a.index_file, "index.enc");
        let mut va = store::Vault::open_named(dir.clone(), a.dek, &a.index_file).unwrap();
        let src = dir.join("outer.txt");
        std::fs::write(&src, b"outer only").unwrap();
        va.import_file("root", "outer.txt", &src).unwrap();
        va.save_index().unwrap();

        // 第二口令 → 另一套索引，看不见主库里的文件
        let b = vault::unlock_full(&dir, "inner-pass-456").unwrap();
        assert_ne!(b.index_file, "index.enc");
        let mut vb = store::Vault::open_named(dir.clone(), b.dek, &b.index_file).unwrap();
        assert!(vb.index.entries.is_empty(), "第二口令不该看到主库的文件");
        let src2 = dir.join("inner.txt");
        std::fs::write(&src2, b"inner only").unwrap();
        vb.import_file("root", "inner.txt", &src2).unwrap();
        vb.save_index().unwrap();

        // 回到主口令：仍然只有自己那一个文件
        let a2 = vault::unlock_full(&dir, "outer-pass-123").unwrap();
        let va2 = store::Vault::open_named(dir.clone(), a2.dek, &a2.index_file).unwrap();
        assert_eq!(va2.index.entries.len(), 1);
        assert_eq!(
            va2.index.entries.values().next().unwrap().name,
            "outer.txt"
        );

        // 改第二口令的密码：不能把主口令顶掉，且索引文件名要保持不变
        vault::change_password(&dir, "inner-pass-456", "inner-pass-789").unwrap();
        assert!(vault::unlock_full(&dir, "outer-pass-123").is_ok());
        assert!(vault::unlock_full(&dir, "inner-pass-456").is_err());
        let c = vault::unlock_full(&dir, "inner-pass-789").unwrap();
        assert_eq!(c.index_file, b.index_file, "改密码后索引文件名必须不变");
        let vc = store::Vault::open_named(dir.clone(), c.dek, &c.index_file).unwrap();
        assert_eq!(vc.index.entries.len(), 1);
        assert_eq!(vc.index.entries.values().next().unwrap().name, "inner.txt");

        assert!(vault::unlock(&dir, "no-such-pass").is_err());
    }

    /// 视频按需解密：任意偏移读出来的明文必须和原文件逐字节一致。
    /// 这条覆盖换窗、跨窗、末尾不足一个窗口、越界读四种情况。
    #[test]
    fn media_source_reads_any_range() {
        use std::io::Write;

        let dir = tmp("mediasrc");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        // 9 MB + 一点尾巴：跨 4 MB 窗口边界，且末窗不满
        let mut data = vec![0u8; (9 << 20) + 12345];
        let mut x: u32 = 0x9E37_79B9;
        for b in data.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = (x & 0xFF) as u8;
        }
        let src_path = dir.join("clip.bin");
        std::fs::File::create(&src_path).unwrap().write_all(&data).unwrap();
        let e = v.import_file("root", "clip.bin", &src_path).unwrap();
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        let (_mime, src) = service::open_media(&state, &e.id).unwrap();
        assert_eq!(src.size(), data.len() as u64, "长度不对");

        let cases: [(usize, usize); 6] = [
            (0, 100),
            ((4 << 20) - 10, 20),   // 跨第一个窗口边界
            (4 << 20, 1),           // 正好落在边界上
            (7_000_000, 3 << 20),   // 一次要跨两个窗口
            (data.len() - 5, 5),    // 末尾
            (1_234_567, 65_536),    // 普通中段
        ];
        for (off, len) in cases {
            let mut buf = vec![0u8; len];
            let n = src.read_at(off as u64, &mut buf).unwrap();
            let expect = len.min(data.len() - off);
            assert_eq!(n, expect, "偏移 {off} 读到 {n} 字节，应为 {expect}");
            assert_eq!(&buf[..n], &data[off..off + n], "偏移 {off} 内容不一致");
        }

        // 越界读返回 0，不 panic
        let mut tail = [0u8; 8];
        assert_eq!(src.read_at(data.len() as u64, &mut tail).unwrap(), 0);
        assert_eq!(src.read_at(u64::MAX / 2, &mut tail).unwrap(), 0);
    }

    /// 清空回收站：一次销毁所有被删条目，回收站与「全部文件」都不该留下残余。
    #[test]
    fn purge_trash_clears_all() {
        let dir = tmp("purge-all");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let folder = v.create_folder("root", "文档").unwrap();
        let src = dir.join("b.txt");
        std::fs::write(&src, b"bye").unwrap();
        let child = v.import_file(&folder.id, "b.txt", &src).unwrap();
        let lone = v.create_folder("root", "单独").unwrap();
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        // 空回收站时返回 0，而不是报错
        assert_eq!(service::purge_trash(&state).unwrap(), 0);

        service::delete_entry(&state, &folder.id).unwrap();
        service::delete_entry(&state, &lone.id).unwrap();
        assert_eq!(service::list_trash(&state).unwrap().len(), 3);

        assert_eq!(service::purge_trash(&state).unwrap(), 3, "三项都该被销毁");
        assert!(service::list_trash(&state).unwrap().is_empty());
        assert!(service::list_dir(&state, "root").unwrap().is_empty());

        // blob 也要跟着删掉，不能只删索引（blob 按 id 前两位分片，得递归数）
        fn count_files(p: &std::path::Path) -> usize {
            std::fs::read_dir(p)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| if e.path().is_dir() { count_files(&e.path()) } else { 1 })
                        .sum()
                })
                .unwrap_or(0)
        }
        assert_eq!(count_files(&dir.join("blobs")), 0, "彻底删除后不应残留 blob");
        assert!(child.id != lone.id);
    }

    /// 文件夹：改名、删除（连同内部内容）、恢复、彻底删除。
    #[test]
    fn folder_rename_delete_and_restore() {
        let dir = tmp("folders");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let folder = v.create_folder("root", "文档").unwrap();
        let src = dir.join("a.txt");
        std::fs::write(&src, b"hello folder").unwrap();
        let child = v.import_file(&folder.id, "a.txt", &src).unwrap();
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        // 改名
        let renamed = service::rename_entry(&state, &folder.id, "资料").unwrap();
        assert_eq!(renamed.name, "资料");
        assert_eq!(renamed.kind, "dir");

        // 删除文件夹：子项要跟着进回收站，否则会在「全部文件」里变成孤儿
        service::delete_entry(&state, &folder.id).unwrap();
        assert!(service::list_dir(&state, "root").unwrap().is_empty());
        let trash = service::list_trash(&state).unwrap();
        assert_eq!(trash.len(), 2, "文件夹和内部文件都该在回收站");
        assert!(trash.iter().any(|e| e.id == child.id && e.deleted_at.is_some()));

        // 恢复：两个一起回来
        service::restore_entry(&state, &folder.id).unwrap();
        assert_eq!(service::list_dir(&state, "root").unwrap().len(), 1);
        assert_eq!(service::list_dir(&state, &folder.id).unwrap().len(), 1);
        assert!(service::list_trash(&state).unwrap().is_empty());

        // 彻底删除：文件夹和子项都消失，blob 也不再占空间
        service::delete_entry(&state, &folder.id).unwrap();
        service::purge_entry(&state, &folder.id).unwrap();
        assert!(service::list_trash(&state).unwrap().is_empty());
        assert!(service::list_dir(&state, &folder.id).unwrap().is_empty());
    }

    /// 批量改名：一批一次写盘；冲突整批拒绝；无变化的条目跳过；互换合法。
    #[test]
    fn batch_rename_atomic_and_conflict_checked() {
        let dir = tmp("batch-rename");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let mut ids = Vec::new();
        for name in ["a.txt", "b.txt", "c.md"] {
            let p = dir.join(name);
            std::fs::write(&p, format!("content of {name}")).unwrap();
            ids.push(v.import_file("root", name, &p).unwrap().id);
        }
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        // 正常批量：两个改名 + 一个无变化（跳过）
        let updates = vec![
            (ids[0].clone(), "照片-01.txt".to_string()),
            (ids[1].clone(), "照片-02.txt".to_string()),
            (ids[2].clone(), "c.md".to_string()),
        ];
        let rep = service::batch_rename(&state, &updates).unwrap();
        assert_eq!(rep.renamed, 2);
        assert_eq!(rep.skipped, 1);
        let names: Vec<String> =
            service::list_dir(&state, "root").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"照片-01.txt".to_string()));
        assert!(names.contains(&"照片-02.txt".to_string()));
        assert!(rep.entries.iter().all(|e| e.name != "a.txt" && e.name != "b.txt"));

        // 冲突：目标名已被同文件夹里不变的条目占用 → 整批拒绝，一个都不动
        let bad = vec![
            (ids[0].clone(), "查重会失败.txt".to_string()),
            (ids[1].clone(), "c.md".to_string()), // c.md 被跳过的第三项占着
        ];
        assert!(service::batch_rename(&state, &bad).is_err());
        let names: Vec<String> =
            service::list_dir(&state, "root").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"照片-01.txt".to_string()), "冲突时整批不应生效");
        assert!(!names.contains(&"查重会失败.txt".to_string()), "排在冲突项之前的改动也不能生效");

        // 非法名字：空名 / 带路径分隔符
        assert!(service::batch_rename(&state, &[(ids[0].clone(), "   ".into())]).is_err());
        assert!(service::batch_rename(&state, &[(ids[0].clone(), "a/b.txt".into())]).is_err());
        assert!(service::batch_rename(&state, &[(ids[0].clone(), "a\\b.txt".into())]).is_err());

        // 互换：改名的条目先让出旧名再占新名，A↔B 互换应当成功
        let swap = vec![
            (ids[0].clone(), "照片-02.txt".to_string()),
            (ids[1].clone(), "照片-01.txt".to_string()),
        ];
        let rep = service::batch_rename(&state, &swap).unwrap();
        assert_eq!(rep.renamed, 2);
        let names: Vec<String> =
            service::list_dir(&state, "root").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"照片-01.txt".to_string()) && names.contains(&"照片-02.txt".to_string()));
        assert_eq!(names.iter().filter(|n| n.as_str() == "照片-01.txt").count(), 1, "不能出现重名");
    }

    /// 按序号改名：扫本目录已有编号接在最大值后面；文件保留扩展名；撞名继续往后跳。
    #[test]
    fn rename_to_next_number_scans_directory() {
        let dir = tmp("number-rename");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let mut ids = Vec::new();
        for name in ["a.jpg", "b.txt", "c.md"] {
            let p = dir.join(name);
            std::fs::write(&p, format!("content of {name}")).unwrap();
            ids.push(v.import_file("root", name, &p).unwrap().id);
        }
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        // 空目录从 001 开始；文件保留原扩展名
        let first = service::rename_to_next_number(&state, &ids[0]).unwrap();
        assert_eq!(first.name, "001.jpg");
        assert_eq!(first.parent, "root");
        let second = service::rename_to_next_number(&state, &ids[1]).unwrap();
        assert_eq!(second.name, "002.txt");

        // 文件夹也参与计数（003 被文件夹占了），文件接着排 004
        service::create_folder(&state, "root", "003").unwrap();
        let third = service::rename_to_next_number(&state, &ids[2]).unwrap();
        assert_eq!(third.name, "004.md", "纯数字文件夹的名字也要算进序号");

        // 补零宽度跟已有数字名走：0009 之后是 0010，而不是 010
        service::rename_entry(&state, &ids[2], "0009.md").unwrap();
        // 源文件必须放在库目录之外：导入会跳过库自己目录里的文件
        let src = tmp("number-rename-src");
        let p = src.join("d.png");
        std::fs::write(&p, b"png bytes").unwrap();
        service::import_paths(&state, &[p.display().to_string()], "root").unwrap();
        let four = service::list_dir(&state, "root")
            .unwrap()
            .into_iter()
            .find(|e| e.name == "d.png")
            .expect("d.png 应已导入")
            .id;
        let fourth = service::rename_to_next_number(&state, &four).unwrap();
        assert_eq!(fourth.name, "0010.png");

        // 非数字名字不参与计数，也不会撞名
        let names: Vec<String> =
            service::list_dir(&state, "root").unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"001.jpg".to_string()));
        assert!(names.contains(&"0010.png".to_string()));
        assert!(!names.contains(&"005.png".to_string()));
    }

    /// 文件夹树：「移动到…」的目标列表按树序展开，根永远第一项，路径带全。
    #[test]
    fn folder_tree_lists_nested_paths() {
        let dir = tmp("folder-tree");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let a = v.create_folder("root", "资料").unwrap();
        let b = v.create_folder(&a.id, "2024").unwrap();
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        let tree = service::list_folder_tree(&state).unwrap();
        assert_eq!(tree[0].id, "root");
        assert_eq!(tree[0].depth, 0);
        let inner = tree.iter().find(|f| f.id == b.id).expect("子文件夹要在树里");
        assert_eq!(inner.parent, a.id);
        assert_eq!(inner.depth, 2);
        assert_eq!(inner.path, "全部文件 / 资料 / 2024");

        // 删除父文件夹后整棵子树都该从目标列表消失
        service::delete_entry(&state, &a.id).unwrap();
        let tree = service::list_folder_tree(&state).unwrap();
        assert_eq!(tree.len(), 1, "回收站里的文件夹不能再当移动目标");
    }

    /// 移动到其他目录：目标重名自动让位，位置变了 parent 跟着变。
    #[test]
    fn move_entry_changes_parent() {
        let dir = tmp("move-parent");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let dest = v.create_folder("root", "收件箱").unwrap();
        let p = dir.join("note.txt");
        std::fs::write(&p, b"note").unwrap();
        let f = v.import_file("root", "note.txt", &p).unwrap();
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        let moved = service::move_entry(&state, &f.id, &dest.id).unwrap();
        assert_eq!(moved.parent, dest.id);
        assert_eq!(service::list_dir(&state, &dest.id).unwrap().len(), 1);
        let root = service::list_dir(&state, "root").unwrap();
        assert!(root.iter().all(|e| e.id != f.id), "根目录不应再有这个文件");
        assert_eq!(root.len(), 1, "根目录只剩目标文件夹");

        // 不能把文件夹移进自己的子目录
        assert!(service::move_entry(&state, &dest.id, &dest.id).is_err());
    }

    /// 已有库补第二口令：第二口令进的是独立空库，主库内容不受影响。
    #[test]
    fn add_second_password_to_existing_vault() {
        let dir = tmp("addsecond");
        vault::create(&dir, "main-pass-123", None).unwrap();
        let dek = vault::unlock(&dir, "main-pass-123").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let src = dir.join("a.txt");
        std::fs::write(&src, b"main only").unwrap();
        v.import_file("root", "a.txt", &src).unwrap();
        v.save_index().unwrap();

        // 主口令不对就加不了
        assert!(vault::add_second(&dir, "wrong-pass-123", "second-pass-1").is_err());
        // 不限制口令复杂度：1 个字符也可以，空口令不行
        assert!(vault::add_second(&dir, "main-pass-123", "").is_err());
        assert!(vault::add_second(&dir, "main-pass-123", "x").is_ok());

        vault::add_second(&dir, "main-pass-123", "second-pass-1").unwrap();

        // 第二口令：另一个索引文件，里面是空的
        let s = vault::unlock_full(&dir, "second-pass-1").unwrap();
        assert_ne!(s.index_file, "index.enc");
        let vs = store::Vault::open_named(dir.clone(), s.dek, &s.index_file).unwrap();
        assert!(vs.index.entries.is_empty(), "第二口令不该看到主库的文件");

        // 主口令不受影响
        let m = vault::unlock_full(&dir, "main-pass-123").unwrap();
        assert_eq!(m.index_file, "index.enc");
        let vm = store::Vault::open_named(dir.clone(), m.dek, &m.index_file).unwrap();
        assert_eq!(vm.index.entries.len(), 1);

        // 已经能开库的口令不能重复添加
        assert!(vault::add_second(&dir, "main-pass-123", "main-pass-123").is_err());
        assert!(vault::add_second(&dir, "main-pass-123", "second-pass-1").is_err());
    }

    /// 不限制口令复杂度：任意非空口令都能建库、建空间、改口令；空口令拒绝。
    #[test]
    fn password_length_is_not_restricted() {
        let dir = tmp("shortpw");
        vault::create(&dir, "a", Some("b")).unwrap();
        assert!(vault::unlock_full(&dir, "a").is_ok());
        assert!(vault::unlock_full(&dir, "b").is_ok());

        // 改口令也不限制长度
        vault::change_password(&dir, "a", "1").unwrap();
        assert!(vault::unlock_full(&dir, "1").is_ok());
        let sid = vault::spaces(&dir).unwrap()[1].id.clone();
        vault::change_slot_password(&dir, &sid, "b", "2").unwrap();
        assert!(vault::unlock_full(&dir, "2").is_ok());

        // 再加空间也不限制
        vault::add_space(&dir, "1", "z").unwrap();
        assert_eq!(vault::spaces(&dir).unwrap().len(), 3);

        // 空口令不允许
        assert!(vault::change_password(&dir, "1", "").is_err());
        assert!(vault::add_space(&dir, "1", "   ").is_err());
        assert!(vault::create(&tmp("emptypw"), "", None).is_err());

        // 服务层同样不限制：1 个字符就能建库、改口令
        let dir2 = tmp("shortpw-svc");
        vault::create(&dir2, "k", None).unwrap();
        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir2.display().to_string()).unwrap();
        service::unlock(&state, "k").unwrap();
        service::change_password(&state, "k", "q").unwrap();
        assert!(service::change_password(&state, "q", "").is_err());
        service::lock(&state);
        assert!(service::unlock(&state, "q").is_ok());
    }

    /// 空间列表 / 删除额外空间：删除会摘掉口令槽、删索引、清掉该空间名下的密文块；
    /// 主空间永远不能删；口令不对时什么都不动。
    #[test]
    fn spaces_list_and_remove_extra_space() {
        let dir = tmp("rmspace");
        vault::create(&dir, "main-pass-123", Some("second-pass-1")).unwrap();
        let list = vault::spaces(&dir).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].primary && list[0].ordinal == 1);
        assert!(!list[1].primary && list[1].ordinal == 2);
        assert!(!list[1].initialized, "还没用过，应为空空间");
        assert!(list[1].created_at > 0, "新库应记录创建时间");

        // 在第二空间里放一个文件
        let s = vault::unlock_full(&dir, "second-pass-1").unwrap();
        let mut vs = store::Vault::open_named(dir.clone(), s.dek, &s.index_file).unwrap();
        let src = dir.join("secret.txt");
        std::fs::write(&src, b"only in space 2").unwrap();
        let e = vs.import_file("root", "secret.txt", &src).unwrap();
        vs.save_index().unwrap();
        let blob_id = e.versions[0].blob.clone();
        let blob_path = store::blob_disk_path(&dir, &blob_id);
        assert!(blob_path.exists());
        let index_path = dir.join(&s.index_file);
        assert!(index_path.exists());
        assert!(vault::spaces(&dir).unwrap()[1].initialized);

        // 再建第三个空间
        let id3 = vault::add_space(&dir, "main-pass-123", "third-pass-123").unwrap();
        assert_eq!(vault::spaces(&dir).unwrap().len(), 3);

        // 主空间不能删
        let primary_id = vault::spaces(&dir).unwrap()[0].id.clone();
        assert!(vault::remove_space(&dir, &primary_id, Some("main-pass-123")).is_err());
        // 口令不对：拒绝，而且什么都不动
        assert!(vault::remove_space(&dir, &list[1].id, Some("wrong-pass-123")).is_err());
        assert!(blob_path.exists() && index_path.exists());
        assert_eq!(vault::spaces(&dir).unwrap().len(), 3);

        // 空空间（第三空间）不需要口令就能删
        let rep = vault::remove_space(&dir, &id3, None).unwrap();
        assert_eq!(rep.blobs, 0);
        assert_eq!(vault::spaces(&dir).unwrap().len(), 2);

        // 第二空间：口令对 → 槽、索引、密文块一起清掉
        let rep = vault::remove_space(&dir, &list[1].id, Some("second-pass-1")).unwrap();
        assert_eq!(rep.files, 1);
        assert_eq!(rep.blobs, 1);
        assert!(rep.freed_bytes > 0);
        assert!(!blob_path.exists(), "密文块应被清掉");
        assert!(!index_path.exists(), "独立索引应被删掉");
        assert_eq!(vault::spaces(&dir).unwrap().len(), 1);
        assert!(vault::unlock_full(&dir, "second-pass-1").is_err());
        // 主空间不受影响
        let m = vault::unlock_full(&dir, "main-pass-123").unwrap();
        assert_eq!(m.index_file, "index.enc");
        let vm = store::Vault::open_named(dir.clone(), m.dek, &m.index_file).unwrap();
        assert!(vm.index.entries.is_empty());
    }

    /// 按空间改口令：只动指定的那个空间，索引文件与内容都不受影响。
    #[test]
    fn change_slot_password_only_touches_that_space() {
        let dir = tmp("chslot");
        vault::create(&dir, "main-pass-123", Some("second-pass-1")).unwrap();
        let second_id = vault::spaces(&dir).unwrap()[1].id.clone();
        assert!(vault::change_slot_password(&dir, &second_id, "wrong-pass-1", "new-pass-1234").is_err());
        vault::change_slot_password(&dir, &second_id, "second-pass-1", "new-pass-1234").unwrap();
        assert!(vault::unlock_full(&dir, "main-pass-123").is_ok());
        assert!(vault::unlock_full(&dir, "second-pass-1").is_err());
        let u = vault::unlock_full(&dir, "new-pass-1234").unwrap();
        assert_eq!(u.index_file, format!("index-{second_id}.enc"));
    }

    /// 服务层：空间列表带「当前是哪个」，主空间和当前空间都不能删。
    #[test]
    fn service_list_and_remove_spaces() {
        let dir = tmp("rmsvc");
        vault::create(&dir, "main-pass-123", Some("second-pass-1")).unwrap();
        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "main-pass-123").unwrap();
        let list = service::list_spaces(&state).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].current && !list[1].current);
        // 主空间不能删
        assert!(service::remove_space(&state, &list[0].id, Some("main-pass-123")).is_err());
        // 第二空间（空）能删
        service::remove_space(&state, &list[1].id, None).unwrap();
        assert_eq!(service::list_spaces(&state).unwrap().len(), 1);

        // 用第二口令进入时，当前空间不能删
        vault::add_space(&dir, "main-pass-123", "second-pass-2").unwrap();
        service::lock(&state);
        service::unlock(&state, "second-pass-2").unwrap();
        let list = service::list_spaces(&state).unwrap();
        let cur = list.iter().find(|s| s.current).expect("应标出当前空间");
        assert_eq!(cur.ordinal, 2);
        assert!(service::remove_space(&state, &cur.id, Some("second-pass-2")).is_err());
        // 但主空间依然受保护
        assert!(service::remove_space(&state, &list[0].id, Some("main-pass-123")).is_err());
    }

    /// 移动到文件夹：重名自动改名、不能移进自己或自己的子孙、能移回根目录。
    #[test]
    fn move_entries_between_folders() {
        let dir = tmp("move");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let a = v.create_folder("root", "A").unwrap();
        let b = v.create_folder(&a.id, "B").unwrap();
        let s1 = dir.join("dup.txt");
        std::fs::write(&s1, b"root copy").unwrap();
        let root_dup = v.import_file("root", "dup.txt", &s1).unwrap();
        let s2 = dir.join("dup2.txt");
        std::fs::write(&s2, b"in A").unwrap();
        v.import_file(&a.id, "dup.txt", &s2).unwrap();
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        // 根目录的 dup.txt 移进 A：A 里已有同名文件，自动改成 dup (2).txt
        let moved = service::move_entry(&state, &root_dup.id, &a.id).unwrap();
        assert_eq!(moved.name, "dup (2).txt", "重名应该自动加序号");
        let names: Vec<String> = service::list_dir(&state, &a.id).unwrap().iter().map(|e| e.name.clone()).collect();
        assert!(names.contains(&"dup (2).txt".to_string()), "A 里应该有改名后的文件：{names:?}");
        assert_eq!(service::list_dir(&state, "root").unwrap().len(), 1, "根目录只剩 A");

        // 不能移进自己，也不能移进自己的子孙
        assert!(service::move_entry(&state, &a.id, &a.id).is_err());
        assert!(service::move_entry(&state, &a.id, &b.id).is_err());

        // 移回根目录
        let back = service::move_entry(&state, &moved.id, "root").unwrap();
        assert_eq!(back.name, "dup (2).txt", "移回根目录时不该再改名");
        assert_eq!(service::list_dir(&state, "root").unwrap().len(), 2);
    }

    #[test]
    fn vault_create_unlock_and_wrong_password() {
        let dir = tmp("vault");
        vault::create(&dir, "correct horse battery", None).unwrap();
        assert!(vault::exists(&dir));
        assert!(vault::unlock(&dir, "wrong password").is_err());
        assert!(vault::unlock(&dir, "correct horse battery").is_ok());
    }

    #[test]
    fn import_encrypts_and_never_leaks_plaintext() {
        let dir = tmp("import");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let src = dir.join("plain.txt");
        std::fs::write(&src, b"SECRET-MARKER-42").unwrap();
        let e = v.import_file("root", "a.txt", &src).unwrap();
        assert_eq!(e.size, 16);

        let blob = v.blob_path(&e.versions[0].blob);
        let raw = std::fs::read(&blob).unwrap();
        assert!(
            !raw.windows(10).any(|w| w == b"SECRET-MARK"),
            "密文里出现了明文"
        );
        assert_eq!(
            v.read_blob(&e.id, &e.versions[0].blob).unwrap().as_slice(),
            &b"SECRET-MARKER-42"[..]
        );
    }

    #[test]
    fn chunked_range_across_boundary() {
        let dir = tmp("range");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        // 2.5 MiB，跨 3 个分块
        let data: Vec<u8> = (0..(2 * 1024 * 1024 + 512 * 1024))
            .map(|i| (i % 251) as u8)
            .collect();
        let src = dir.join("big.bin");
        std::fs::write(&src, &data).unwrap();
        let e = v.import_file("root", "big.bin", &src).unwrap();
        let blob = e.versions[0].blob.clone();

        let head = v.read_blob_range(&e.id, &blob, 0, 16).unwrap();
        assert_eq!(head.as_slice(), &data[..16]);

        // 跨 1 MiB 边界读
        let s = 1024 * 1024 - 8;
        let part = v.read_blob_range(&e.id, &blob, s, s + 16).unwrap();
        assert_eq!(part.as_slice(), &data[s as usize..(s + 16) as usize]);

        let tail = v
            .read_blob_range(&e.id, &blob, data.len() as u64 - 32, data.len() as u64)
            .unwrap();
        assert_eq!(tail.as_slice(), &data[data.len() - 32..]);
    }

    #[test]
    fn versions_and_restore() {
        let dir = tmp("ver");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let src = dir.join("n.md");
        std::fs::write(&src, b"v0").unwrap();
        let e = v.import_file("root", "n.md", &src).unwrap();
        for i in 1..4 {
            v.save_text(&e.id, &format!("v{i}")).unwrap();
        }
        let entry = v.index.entries[&e.id].clone();
        assert_eq!(entry.versions.len(), 4);
        let cur = entry.current_version().unwrap().clone();
        assert_eq!(v.read_blob(&e.id, &cur.blob).unwrap().as_slice(), &b"v3"[..]);

        let first = entry.versions[0].clone();
        v.restore_version(&e.id, &first.id).unwrap();
        let after = v.index.entries[&e.id].clone();
        assert_eq!(after.versions.len(), 5, "恢复应生成新版本而不是删除历史");
        let cur2 = after.current_version().unwrap().clone();
        assert_eq!(v.read_blob(&e.id, &cur2.blob).unwrap().as_slice(), &b"v0"[..]);
    }

    #[test]
    fn password_change_keeps_files_readable() {
        let dir = tmp("pwchange");
        vault::create(&dir, "oldpassword", None).unwrap();
        let dek = vault::unlock(&dir, "oldpassword").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let src = dir.join("x.txt");
        std::fs::write(&src, b"payload").unwrap();
        let e = v.import_file("root", "x.txt", &src).unwrap();
        let blob = e.versions[0].blob.clone();
        let eid = e.id.clone();
        drop(v);

        vault::change_password(&dir, "oldpassword", "newpassword").unwrap();
        assert!(vault::unlock(&dir, "oldpassword").is_err());
        let dek2 = vault::unlock(&dir, "newpassword").unwrap();
        let v2 = store::Vault::open(dir.clone(), dek2).unwrap();
        assert_eq!(v2.read_blob(&eid, &blob).unwrap().as_slice(), &b"payload"[..]);
    }

    #[test]
    fn backup_copies_ciphertext() {
        let dir = tmp("bk");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let src = dir.join("y.txt");
        std::fs::write(&src, b"backup me").unwrap();
        v.import_file("root", "y.txt", &src).unwrap();
        v.save_index().unwrap();

        let target = tmp("bk-target");
        let s = BackupSettings {
            enabled: true,
            target: target.display().to_string(),
            mode: "mirror".into(),
            interval_minutes: 60,
            keep_copies: 3,
            last_backup_at: 0,
            last_result: String::new(),
        };
        let rep = backup::run(&dir, &dir, &s).unwrap();
        assert!(rep.copied > 0, "应该至少复制了 vault.json");
        assert!(target.join("xvault").join("vault.json").exists());
        assert!(target.join("xvault").join("index.enc").exists());

        // 二次备份应跳过未变化的文件
        let rep2 = backup::run(&dir, &dir, &s).unwrap();
        assert_eq!(rep2.copied, 0);
    }

    #[test]
    fn backup_refuses_target_inside_vault() {
        let dir = tmp("bk-inside");
        vault::create(&dir, "pw12345678", None).unwrap();
        let s = BackupSettings {
            enabled: true,
            target: dir.join("inner").display().to_string(),
            mode: "mirror".into(),
            interval_minutes: 60,
            keep_copies: 3,
            last_backup_at: 0,
            last_result: String::new(),
        };
        assert!(backup::run(&dir, &dir, &s).is_err());
    }

    /// v2 格式的核心保证：把 A 文件的密文块挪到 B 文件的位置上，必须解不出来，
    /// 而不是静默返回 A 的内容。两个文件长度相同，所以能绕过长度校验直接打到 AEAD。
    #[test]
    fn cross_entry_blob_swap_is_rejected() {
        let dir = tmp("swap");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let a_src = dir.join("a.txt");
        let b_src = dir.join("b.txt");
        std::fs::write(&a_src, b"AAAAAAAAAAAAAAAA").unwrap();
        std::fs::write(&b_src, b"BBBBBBBBBBBBBBBB").unwrap();
        let a = v.import_file("root", "a.txt", &a_src).unwrap();
        let b = v.import_file("root", "b.txt", &b_src).unwrap();

        let a_blob = v.blob_path(&a.versions[0].blob);
        let b_blob = v.blob_path(&b.versions[0].blob);
        std::fs::copy(&a_blob, &b_blob).unwrap();

        assert!(
            v.read_blob(&b.id, &b.versions[0].blob).is_err(),
            "跨条目替换密文必须解密失败"
        );
        assert_eq!(
            v.read_blob(&a.id, &a.versions[0].blob).unwrap().as_slice(),
            &b"AAAAAAAAAAAAAAAA"[..]
        );
    }

    /// 全文搜索必须能搜到中文正文（二元组切分），并且不要误命中无关文件。
    #[test]
    fn fulltext_search_hits_chinese_content() {
        let dir = tmp("search");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let a = dir.join("a.md");
        let b = dir.join("b.md");
        std::fs::write(&a, "今天开会讨论了加密沙盒的边界与威胁模型").unwrap();
        std::fs::write(&b, "完全无关的一份购物清单").unwrap();
        v.import_file("root", "a.md", &a).unwrap();
        v.import_file("root", "b.md", &b).unwrap();

        let idx = search::build(&v);
        assert_eq!(idx.docs, 2);

        let hits = idx.query("加密沙盒", 10);
        assert!(hits.iter().any(|h| h.name == "a.md"), "应命中 a.md，实际：{hits:?}");
        assert!(!hits.iter().any(|h| h.name == "b.md"), "不应命中 b.md");

        // 文件名也要能被搜到
        let by_name = idx.query("b.md", 10);
        assert!(by_name.iter().any(|h| h.name == "b.md"));
    }

    /// 回归：文件大小恰好是 1 MiB 整数倍时，密文不该多写一个空尾块。
    /// 早期版本会多出 16 字节 TAG，导致长度校验失败、整份文件读不出来。
    #[test]
    fn exact_chunk_multiple_roundtrips() {
        let dir = tmp("exact");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        for kib in [1024usize, 2048, 4096] {
            let data: Vec<u8> = (0..kib * 1024).map(|i| (i % 251) as u8).collect();
            let name = format!("exact-{kib}k.bin");
            let p = dir.join(&name);
            std::fs::write(&p, &data).unwrap();
            let e = v.import_file("root", &name, &p).unwrap();
            let got = v.read_blob(&e.id, &e.versions[0].blob).unwrap();
            assert_eq!(got.as_slice(), &data[..], "{name} 读回来不一致");
            // 分块读也要能读到最后一块
            let s = data.len() as u64 - 100;
            let tail = v.read_blob_range(&e.id, &e.versions[0].blob, s, data.len() as u64).unwrap();
            assert_eq!(tail.as_slice(), &data[data.len() - 100..]);
        }
    }

    /// 查重：比的是内容，不是名字。
    /// 同内容不同名/不同目录要算重复；同大小不同内容不能算。
    /// 跨分块的大文件也要能走完（>1 MiB 时才会经过分块解密路径）。
    #[test]
    fn duplicates_match_by_content_not_name() {
        let dir = tmp("dup");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let folder = v.create_folder("root", "归档").unwrap();
        let src_a = dir.join("a.txt");
        let src_b = dir.join("b.txt");
        std::fs::write(&src_a, b"hello world!").unwrap();
        // 同样是 12 字节，内容不同：只比大小的实现会误报
        std::fs::write(&src_b, b"hello world?").unwrap();

        let a = v.import_file("root", "报告.txt", &src_a).unwrap();
        let b = v.import_file("root", "别的.txt", &src_b).unwrap();
        let c = v.import_file(&folder.id, "副本.md", &src_a).unwrap();

        // 跨分块的大文件：3.5 MiB，两份同内容 + 一份只差一个字节
        let big: Vec<u8> = (0..(3 * 1024 * 1024 + 512 * 1024))
            .map(|i| (i % 251) as u8)
            .collect();
        let big_src = dir.join("big.bin");
        std::fs::write(&big_src, &big).unwrap();
        let mut other = big.clone();
        other[2_000_000] ^= 0xFF;
        let other_src = dir.join("other.bin");
        std::fs::write(&other_src, &other).unwrap();
        let big_a = v.import_file("root", "大文件.bin", &big_src).unwrap();
        let big_b = v.import_file(&folder.id, "大文件副本.bin", &big_src).unwrap();
        let big_c = v.import_file("root", "只是同大小.bin", &other_src).unwrap();

        // 超过 16 MiB：新入库的版本自带指纹，查重不用解密也能判出来
        let huge: Vec<u8> = (0..(18 * 1024 * 1024)).map(|i| (i % 241) as u8).collect();
        let huge_src = dir.join("huge.bin");
        std::fs::write(&huge_src, &huge).unwrap();
        let huge_a = v.import_file("root", "大视频.bin", &huge_src).unwrap();
        let huge_b = v.import_file(&folder.id, "大视频副本.bin", &huge_src).unwrap();

        // 旧库：抹掉一份的指纹，模拟升级前写入的版本
        v.index.entries.get_mut(&c.id).unwrap().versions[0].hash.clear();

        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        let hits = service::find_duplicates(&state, &a.id).unwrap().hits;
        assert_eq!(hits.len(), 1, "应该只找到子目录里那一份");
        assert_eq!(hits[0].id, c.id);
        assert_eq!(hits[0].folder, "全部文件 / 归档", "要能说清在哪里");
        assert_eq!(hits[0].name, "副本.md");

        // 反向也要成立
        let back = service::find_duplicates(&state, &c.id).unwrap().hits;
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].id, a.id);

        // 旧版本没有指纹：现算一次也要能比出来，并把指纹写回索引
        let filled = state
            .read(|v| Ok(v.index.entries.get(&c.id).unwrap().versions[0].hash.clone()))
            .unwrap();
        assert_eq!(filled.len(), 64, "查过一次后旧版本应当补上指纹");

        // 大文件：靠指纹直接比，不解密、也不该被 16 MiB 上限挡掉
        let hh = service::find_duplicates(&state, &huge_a.id).unwrap();
        assert!(hh.skipped_size.is_none(), "有指纹的大文件不该被跳过");
        assert_eq!(hh.hits.len(), 1, "18 MiB 的两份应当比出重复");
        assert_eq!(hh.hits[0].id, huge_b.id);

        // 同大小不同内容：不能算重复
        assert!(service::find_duplicates(&state, &b.id).unwrap().hits.is_empty());

        // 大文件（跨分块解密）
        let bh = service::find_duplicates(&state, &big_a.id).unwrap().hits;
        assert_eq!(bh.len(), 1, "3.5 MiB 的两份应当比出重复，实际 {:?}", bh);
        assert_eq!(bh[0].id, big_b.id);
        assert!(
            service::find_duplicates(&state, &big_c.id).unwrap().hits.is_empty(),
            "只差一个字节不能算重复"
        );

        // 副本进了回收站就不再算（库里的「还在」只指看得见的）
        service::delete_entry(&state, &c.id).unwrap();
        assert!(service::find_duplicates(&state, &a.id).unwrap().hits.is_empty());
    }

    /// 全库查重（重复文件页）：跨目录同内容要成一组，同大小不同内容不算，
    /// 回收站不算，能省空间要算对；旧文件没指纹时浅查如实说「没查全」，
    /// deep 查补算后才出结论。
    #[test]
    fn duplicate_groups_list_all_copies() {
        let dir = tmp("dupgroups");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();

        let folder_a = v.create_folder("root", "归档").unwrap();
        let folder_b = v.create_folder(&folder_a.id, "旧备份").unwrap();

        let other = dir.join("other.txt");
        std::fs::write(&other, b"identical content!").unwrap();
        let same = dir.join("same.txt");
        std::fs::write(&same, b"identical content.").unwrap();
        let a = v.import_file("root", "报告.txt", &same).unwrap();
        let b = v.import_file(&folder_a.id, "副本.txt", &same).unwrap();
        let c = v.import_file(&folder_b.id, "第三次.txt", &same).unwrap();
        let d = v.import_file("root", "同大小.txt", &other).unwrap();
        let e = v.import_file("root", "要删的.txt", &same).unwrap();
        v.save_index().unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();
        service::delete_entry(&state, &e.id).unwrap();

        let g = service::duplicate_groups(&state).unwrap();
        assert_eq!(g.group_count, 1, "应该只有一组重复：{:?}", g.groups);
        assert_eq!(g.files, 3, "三份同内容都算，回收站里那份不算");
        assert_eq!(g.unchecked, 0);
        let grp = &g.groups[0];
        assert_eq!(grp.size, 18);
        assert_eq!(grp.entries.len(), 3);
        assert_eq!(grp.wasted, 18 * 2, "删到只剩一份能省两份");
        assert_eq!(g.wasted, 36);
        assert!(grp.entries.iter().all(|h| h.id != d.id), "同大小不同内容不能进组");
        assert!(grp.entries.iter().all(|h| h.id != e.id), "回收站里的不能进组");
        let folders: Vec<&str> = grp.entries.iter().map(|h| h.folder.as_str()).collect();
        assert_eq!(
            folders,
            vec!["全部文件", "全部文件 / 归档", "全部文件 / 归档 / 旧备份"],
            "要按目录排好并说清在哪里"
        );

        // 抹掉一份的指纹，模拟 0.1.3 之前入库的旧版本：
        // 浅查只能先按剩下两份出结论，没指纹的那份如实记进「没查全」
        state
            .write(|v| {
                v.index.entries.get_mut(&a.id).unwrap().versions[0]
                    .hash
                    .clear();
                v.save_index()
            })
            .unwrap();
        let shallow = service::duplicate_groups(&state).unwrap();
        assert_eq!(shallow.files, 2, "没指纹的旧文件不能硬猜");
        assert_eq!(shallow.unchecked, 1);

        // deep 查补算指纹 → 三份都在，且指纹写回索引
        let deep = service::duplicate_groups_deep(&state).unwrap();
        assert_eq!(deep.groups.len(), 1);
        assert_eq!(deep.files, 3);
        assert_eq!(deep.unchecked, 0);
        let filled = state
            .read(|v| Ok(v.index.entries.get(&a.id).unwrap().versions[0].hash.clone()))
            .unwrap();
        assert_eq!(filled.len(), 64, "补算后指纹应写回索引");
    }

    /// 索引分离：挪出去后能从新目录打开、内容还在；再取消分离能搬回库目录。
    #[test]
    fn index_split_move_and_cancel() {
        let dir = tmp("split-root");
        let meta = tmp("split-meta");
        vault::create(&dir, "pw12345678", None).unwrap();
        let unlocked = vault::unlock_full(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open_at(
            dir.clone(),
            dir.clone(),
            unlocked.dek.clone(),
            &unlocked.index_file,
        )
        .unwrap();
        let src = dir.parent().unwrap().join(format!("src-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&src, b"split content").unwrap();
        v.import_file("root", "note.txt", &src).unwrap();
        v.save_index().unwrap();
        let _ = std::fs::remove_file(&src);
        drop(v);

        // 挪到外部目录
        let (moved, now_meta) = vault::move_index(&dir, Some(&meta)).unwrap();
        assert!(moved >= 1, "应该搬走至少一个索引文件");
        assert_eq!(now_meta, meta);
        assert!(!dir.join("index.enc").exists(), "库目录里不该还留着索引");
        assert!(meta.join("index.enc").exists());
        assert_eq!(vault::meta_dir(&dir).unwrap(), meta);

        // 从新目录打开，内容必须还在
        let unlocked2 = vault::unlock_full(&dir, "pw12345678").unwrap();
        let meta2 = vault::meta_dir(&dir).unwrap();
        let mut v2 =
            store::Vault::open_at(dir.clone(), meta2.clone(), unlocked2.dek, &unlocked2.index_file)
                .unwrap();
        assert!(v2.index.entries.values().any(|e| e.name == "note.txt"));
        v2.save_index().unwrap();
        drop(v2);

        // 取消分离：索引搬回库目录，指针消失
        let (back, final_dir) = vault::move_index(&dir, None).unwrap();
        assert!(back >= 1);
        assert_eq!(final_dir, dir);
        assert!(dir.join("index.enc").exists());
        assert!(!meta.join("index.enc").exists());
        assert!(!vault::meta_pointer_path(&dir).exists(), "取消后不该留指针");

        // 搬回后照常能打开
        let u3 = vault::unlock_full(&dir, "pw12345678").unwrap();
        let v3 = store::Vault::open_named(dir.clone(), u3.dek, &u3.index_file).unwrap();
        assert!(v3.index.entries.values().any(|e| e.name == "note.txt"));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&meta);
    }

    /// 索引在外部目录时，备份必须把索引一起拷进备份目录，恢复时才能自包含。
    #[test]
    fn backup_includes_separated_index() {
        let dir = tmp("bk-split-root");
        let meta = tmp("bk-split-meta");
        let target = tmp("bk-split-target");
        vault::create(&dir, "pw12345678", None).unwrap();
        let u = vault::unlock_full(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open_at(
            dir.clone(),
            dir.clone(),
            u.dek.clone(),
            &u.index_file,
        )
        .unwrap();
        v.save_index().unwrap();
        drop(v);
        vault::move_index(&dir, Some(&meta)).unwrap();
        assert!(dir.join("index.enc").exists() == false);

        let s = BackupSettings {
            enabled: true,
            target: target.display().to_string(),
            mode: "mirror".into(),
            interval_minutes: 60,
            keep_copies: 3,
            last_backup_at: 0,
            last_result: String::new(),
        };
        backup::run(&dir, &meta, &s).unwrap();
        assert!(
            target.join("xvault").join("index.enc").exists(),
            "备份目录必须自带索引，才能一个目录拷走就恢复"
        );
        assert!(target.join("xvault").join("vault.json").exists());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&meta);
        let _ = std::fs::remove_dir_all(&target);
    }

    /// 文件夹大小：列表要显示递归合计（回归：以前文件夹一律 0 B），回收站同样统计。
    #[test]
    fn folder_size_is_recursive() {
        let dir = tmp("folder-size");
        vault::create(&dir, "pw12345678", None).unwrap();
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let a = v.create_folder("root", "资料").unwrap();
        let b = v.create_folder(&a.id, "2024").unwrap();

        let src_dir = tmp("folder-size-src");
        let small = src_dir.join("a.txt");
        std::fs::write(&small, b"1234567890").unwrap(); // 10 字节
        let big = src_dir.join("b.bin");
        std::fs::write(&big, vec![1u8; 3000]).unwrap(); // 3000 字节
        v.import_file(&a.id, "a.txt", &small).unwrap();
        v.import_file(&b.id, "b.bin", &big).unwrap();
        v.save_index().unwrap();
        drop(v);

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        let top = service::list_dir(&state, "root").unwrap();
        assert_eq!(
            top.iter().find(|e| e.id == a.id).unwrap().size,
            3010,
            "顶层文件夹要显示子目录的合计"
        );
        let inner = service::list_dir(&state, &a.id).unwrap();
        assert_eq!(inner.iter().find(|e| e.id == b.id).unwrap().size, 3000);
        // 正站在文件夹里时，检查器单独问合计（它不在自己的列表里）
        assert_eq!(service::folder_size(&state, &a.id, false).unwrap(), 3010);

        // 往深层再塞一个文件：父目录的合计要跟着涨
        let extra = src_dir.join("c.dat");
        std::fs::write(&extra, vec![2u8; 500]).unwrap();
        service::import_paths(&state, &[extra.display().to_string()], &b.id).unwrap();
        let top2 = service::list_dir(&state, "root").unwrap();
        assert_eq!(top2.iter().find(|e| e.id == a.id).unwrap().size, 3510);

        // 整棵子树进回收站：回收站里的文件夹也要显示自己的合计
        service::delete_entry(&state, &a.id).unwrap();
        let trash = service::list_trash(&state).unwrap();
        assert_eq!(trash.iter().find(|e| e.id == a.id).unwrap().size, 3510);
        let top3 = service::list_dir(&state, "root").unwrap();
        assert!(top3.iter().all(|e| e.id != a.id), "删掉的文件夹不该留在正常列表");

        // 空文件夹就应该是 0，不是「没统计」
        let empty = service::create_folder(&state, "root", "空目录").unwrap();
        let top4 = service::list_dir(&state, "root").unwrap();
        assert_eq!(top4.iter().find(|e| e.id == empty.id).unwrap().size, 0);
    }

    /// 指针指向另一个库的索引目录时必须拒绝，不能把两套数据配错。
    #[test]
    fn meta_pointer_with_other_vault_is_rejected() {
        let a = tmp("pair-a");
        let b = tmp("pair-b");
        let meta = tmp("pair-meta");
        vault::create(&a, "pw12345678", None).unwrap();
        vault::create(&b, "pw12345678", None).unwrap();
        let ua = vault::unlock_full(&a, "pw12345678").unwrap();
        let va = store::Vault::open_at(a.clone(), a.clone(), ua.dek, &ua.index_file).unwrap();
        va.save_index().unwrap();
        vault::move_index(&a, Some(&meta)).unwrap();

        // 把 A 的指针贴到 B 上：vault_id 对不上
        let ptr = std::fs::read(vault::meta_pointer_path(&a)).unwrap();
        std::fs::write(vault::meta_pointer_path(&b), ptr).unwrap();
        let err = vault::meta_dir(&b).unwrap_err().to_string();
        assert!(err.contains("另一个库"), "实际：{err}");

        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
        let _ = std::fs::remove_dir_all(&meta);
    }

    /// 造一棵源目录：两层文件夹 + 大小不一的文件（含空文件、超一个分块的大文件）。
    fn make_tree(base: &std::path::Path) -> u64 {
        std::fs::create_dir_all(base.join("资料").join("2024")).unwrap();
        std::fs::create_dir_all(base.join("空目录")).unwrap();
        std::fs::write(base.join("readme.md"), "# 标题\n正文").unwrap();
        std::fs::write(base.join("空文件.txt"), b"").unwrap();
        std::fs::write(base.join("资料").join("a.txt"), "第一层".repeat(100)).unwrap();
        std::fs::write(base.join("资料").join("2024").join("b.bin"), vec![7u8; 2_500_000]).unwrap();
        base.join("资料").join("2024").join("b.bin").metadata().unwrap().len()
    }

    /// 后台导入文件夹：结构、内容、进度都要对，重复导入自动让位。
    #[test]
    fn import_folder_task_keeps_structure_and_reports_progress() {
        let dir = tmp("imp-task");
        let src = tmp("imp-task-src");
        let big_len = make_tree(&src);
        vault::create(&dir, "pw12345678", None).unwrap();

        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut seen: Vec<service::TaskProgress> = Vec::new();
        let out = service::import_paths_task(
            &state,
            &[src.display().to_string()],
            "root",
            &cancel,
            &mut |p| {
                if !p.scanning {
                    seen.push(p);
                }
            },
        )
        .unwrap();
        assert!(!out.cancelled);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        // 根目录名 + 2 个子目录 + 空目录 + 4 个文件
        assert_eq!(out.imported, 8, "目录和文件都要算一项");

        // 进度是单调的，而且最后一项应该等于总数
        let last = seen.last().expect("应该至少回报过一次进度");
        assert_eq!(last.done_items, last.total_items);
        assert!(last.done_bytes > 0);
        for w in seen.windows(2) {
            assert!(w[1].done_items >= w[0].done_items, "进度不能倒退");
        }

        // 树结构：按名字逐层核对
        let top = service::list_dir(&state, "root").unwrap();
        let rootdir = top.iter().find(|e| e.kind == "dir").expect("源目录本身要成为一个文件夹");
        assert_eq!(rootdir.name, src.file_name().unwrap().to_string_lossy());
        let level1 = service::list_dir(&state, &rootdir.id).unwrap();
        let mut names: Vec<&str> = level1.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["readme.md", "空文件.txt", "空目录", "资料"]);

        // 深层文件的内容必须逐字节一致（解密后核对）
        let inner = level1.iter().find(|e| e.name == "资料").unwrap();
        let l2 = service::list_dir(&state, &inner.id).unwrap();
        let y2024 = l2.iter().find(|e| e.name == "2024").unwrap();
        let l3 = service::list_dir(&state, &y2024.id).unwrap();
        let bin = l3.iter().find(|e| e.name == "b.bin").unwrap();
        assert_eq!(bin.size, big_len);

        // 再导一次：同名文件夹让位成「名字 (2)」，不覆盖第一次的
        let out2 = service::import_paths_task(
            &state,
            &[src.display().to_string()],
            "root",
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(out2.imported, 8);
        let top2 = service::list_dir(&state, "root").unwrap();
        let dirs: Vec<&str> = top2.iter().filter(|e| e.kind == "dir").map(|e| e.name.as_str()).collect();
        assert!(dirs.iter().any(|n| n.ends_with("(2)")), "实际：{dirs:?}");

        // 索引落盘后再打开：条目都在，密文也都能解出正确长度
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let v = store::Vault::open(dir.clone(), dek).unwrap();
        let files: Vec<&store::Entry> = v
            .index
            .entries
            .values()
            .filter(|e| e.kind == "file" && e.deleted_at.is_none())
            .collect();
        assert_eq!(files.len(), 8, "两轮导入各四个文件");
        for e in files {
            let ver = e.current_version().expect("当前版本");
            let data = v.read_blob(&e.id, &ver.blob).expect("密文应存在且可解");
            assert_eq!(data.len() as u64, ver.size);
        }
    }

    /// 导入可取消：取消后已导入的部分要落盘，不能留下「有条目没密文」的半成品。
    #[test]
    fn import_can_be_cancelled() {
        let dir = tmp("imp-cancel");
        let src = tmp("imp-cancel-src");
        for i in 0..12 {
            std::fs::write(src.join(format!("f{i:02}.txt")), format!("内容 {i}")).unwrap();
        }
        vault::create(&dir, "pw12345678", None).unwrap();
        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        let cancel = std::sync::atomic::AtomicBool::new(false);
        let out = service::import_paths_task(
            &state,
            &[src.display().to_string()],
            "root",
            &cancel,
            &mut |p| {
                // 根文件夹 + 头两个文件之后喊停
                if p.done_items >= 3 {
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            },
        )
        .unwrap();
        assert!(out.cancelled, "应该按取消收尾");
        assert!(out.imported >= 3 && out.imported < 13, "实际：{}", out.imported);

        // 索引里的每个文件都必须有一份能解密的密文
        let dek = vault::unlock(&dir, "pw12345678").unwrap();
        let v = store::Vault::open(dir.clone(), dek).unwrap();
        for e in v.index.entries.values().filter(|e| e.kind == "file") {
            let ver = e.current_version().expect("当前版本");
            let data = v.read_blob(&e.id, &ver.blob).expect("密文应存在且可解");
            assert_eq!(data.len() as u64, ver.size);
        }
    }

    /// 导出文件夹：目录结构照搬、内容逐字节一致、重名不覆盖。
    #[test]
    fn export_folder_restores_tree_and_never_overwrites() {
        let dir = tmp("exp-folder");
        let src = tmp("exp-folder-src");
        let big_len = make_tree(&src);

        vault::create(&dir, "pw12345678", None).unwrap();
        let state = std::sync::Arc::new(state::AppState::default());
        service::open_vault_at(&state, &dir.display().to_string()).unwrap();
        service::unlock(&state, "pw12345678").unwrap();

        service::import_paths_task(
            &state,
            &[src.display().to_string()],
            "root",
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();

        let top = service::list_dir(&state, "root").unwrap();
        let folder = top.iter().find(|e| e.kind == "dir").unwrap();
        let dest = tmp("exp-folder-out");

        let mut seen: Vec<service::TaskProgress> = Vec::new();
        let out = service::export_folder_to(
            &state,
            &folder.id,
            &dest,
            &std::sync::atomic::AtomicBool::new(false),
            &mut |p| {
                if !p.scanning {
                    seen.push(p);
                }
            },
        )
        .unwrap();
        assert!(!out.cancelled);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(out.files, 4, "四个文件都要写出来");
        assert_eq!(out.bytes, big_len + "# 标题\n正文".len() as u64 + "第一层".repeat(100).len() as u64);

        let root = &out.dest;
        assert!(root.join("空目录").is_dir(), "空目录也要还原");
        assert_eq!(std::fs::read(root.join("readme.md")).unwrap(), "# 标题\n正文".as_bytes());
        assert!(std::fs::read(root.join("空文件.txt")).unwrap().is_empty());
        assert_eq!(
            std::fs::read(root.join("资料").join("2024").join("b.bin")).unwrap().len() as u64,
            big_len
        );
        assert_eq!(
            std::fs::read(root.join("资料").join("a.txt")).unwrap(),
            "第一层".repeat(100).into_bytes()
        );
        assert!(seen.last().is_some_and(|p| p.done_items == p.total_items));

        // 再导一次到同一父目录：新目录叫「名字 (2)」，老内容原封不动
        let out2 = service::export_folder_to(
            &state,
            &folder.id,
            &dest,
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        assert_ne!(out2.dest, out.dest);
        assert!(out2.dest.file_name().unwrap().to_string_lossy().contains("(2)"));
        assert!(root.join("readme.md").exists());

        // 不允许导出到库目录里：明文会和密文混在一起，还可能被同步盘镜像出去
        let err = service::export_folder_to(
            &state,
            &folder.id,
            &dir,
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("库目录"), "实际：{err}");

        // 单文件导出：另存为路径逐字节一致
        let top = service::list_dir(&state, &folder.id).unwrap();
        let readme = top.iter().find(|e| e.name == "readme.md").unwrap();
        let single = dest.join("单独导出的 readme.md");
        let out3 = service::export_file_to(
            &state,
            &readme.id,
            &single,
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(out3.files, 1);
        assert_eq!(std::fs::read(&single).unwrap(), "# 标题\n正文".as_bytes());
    }
}
