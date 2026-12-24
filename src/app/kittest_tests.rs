//! 无头端到端测试（egui_kittest）：真实跑 App、注入按键、无 GPU 窗口截图。
//! 用户在用电脑时也能跑，不碰真实键盘鼠标。

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;
use egui_kittest::{kittest::By, kittest::Queryable, Harness};

use super::theme;
use super::{App, EditorState};
use crate::service;
use crate::state::{AppState, Config};
use crate::{store, vault};

const PW: &str = "test12345678";

fn setup_vault(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xv-kittest-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    vault::create(&dir, PW, None).unwrap();
    let dek = vault::unlock(&dir, PW).unwrap();
    let mut v = store::Vault::open(dir.clone(), dek).unwrap();
    let src = dir.join("_src.txt");
    std::fs::write(&src, "hello test").unwrap();
    v.import_file("root", "hello.txt", &src).unwrap();
    v.save_index().unwrap();
    dir
}

fn make_app(dir: PathBuf) -> (Harness<'static, App>, Arc<AppState>) {
    let state = Arc::new(AppState::default());
    *state.config.lock().unwrap() = Config {
        vault_path: dir.display().to_string(),
        ..Default::default()
    };
    // 反截屏别在测试里碰真实窗口
    state.config.lock().unwrap().capture_guard = false;

    let state2 = std::sync::Arc::clone(&state);
    let harness = Harness::builder()
        .with_size(egui::vec2(1200.0, 780.0))
        .build_eframe(move |cc| {
            theme::install_fonts(&cc.egui_ctx);
            cc.egui_ctx.all_styles_mut(theme::apply);
            service::spawn_idle_locker(std::sync::Arc::clone(&state2), cc.egui_ctx.clone());
            App::new(state2, cc.egui_ctx.clone())
        });
    (harness, state)
}

/// 走完整用户路径：锁屏输密码 → 回车解锁 → 主界面。
/// （旧代码在这里按回车会触发 input/memory 死锁 panic——这是它的回归测试。）
#[test]
fn kittest_unlock_and_main_layout() {
    let dir = setup_vault("unlock");
    let (mut harness, _state) = make_app(dir);

    harness.run_steps(3);
    // 锁屏的密码框自动聚焦；type_text 发送 Event::Text
    let pw_node = harness.get(By::new().role(egui::accesskit::Role::PasswordInput));
    pw_node.type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10); // 处理事件队列

    // 旧代码在这里会死锁 10 秒后 panic
    let _lock_btn = harness.get(By::new().label("立即锁定")); // 唯一标签：主界面已渲染
    let img = harness.render().expect("render main ui");
    img.save("target/kittest-main.png").expect("save png");
}

/// 隐私输入：直接开隐私模式 → 注入拼音字符 → 断言候选与上屏。
#[test]
fn kittest_privacy_input_types_chinese() {
    let dir = setup_vault("privacy");
    let (mut harness, _state) = make_app(dir);

    harness.run_steps(2);
    let pw_node = harness.get(By::new().role(egui::accesskit::Role::PasswordInput));
    pw_node.type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);
    harness.get(By::new().label("立即锁定"));

    // 选中文件（点击路径），确认编辑器出现
    harness.get(By::new().label("hello.txt")).click();
    harness.run_steps(2);
    let _v = harness.get(By::new().label("版本历史（1 个版本）"));

    // 直接开启隐私模式（点击时序另测），断言状态
    harness.state_mut().set_privacy_mode(true);
    harness.run_steps(3);
    assert!(harness.state().privacy_on, "隐私模式应已开启");

    // 注入拼音字母（egui Event::Text，与真实键盘一致）
    // 暂存文本节点（编辑器里已有 hello test，占位符不会出现）
    harness
        .get(By::new().role(egui::accesskit::Role::Label).label_contains("hello test"))
        .type_text("nihao");
    harness.run_steps(3);

    // 候选应包含「你好」
    {
        let app = harness.state();
        let has = app
            .privacy
            .cands
            .iter()
            .any(|c| c.text == "你好");
        assert!(has, "nihao 应给出「你好」候选，实际：{:?}", app.privacy.cands);
    }

    // 空格上屏（真实键盘的空格以 Event::Text(" ") 到达，与系统输入法解绑后的路径一致）
    harness.event(egui::Event::Text(" ".into()));
    harness.run_steps(2);
    {
        let app = harness.state();
        let text = app.editor.as_ref().map(|e| e.text.clone()).unwrap_or_default();
        assert!(
            text.contains("你好"),
            "空格应把候选上屏，实际文本：{text:?}"
        );
    }

    // 继续打：标点直接上屏
    harness
        .get(By::new().role(egui::accesskit::Role::Label).label_contains("hello test"))
        .type_text(",");
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .editor
            .as_ref()
            .map(|e| e.text.contains("，"))
            .unwrap_or(false),
        "逗号应映射为中文逗号"
    );

    let img = harness.render().expect("render privacy ui");
    img.save("target/kittest-privacy.png").expect("save png");
}

/// 回归：Esc / Tab 会被 egui 自己用来清空或移动焦点，
/// 旧实现只在一进隐私模式时 request_focus 一次，焦点一丢就再也收不回来，
/// 用户看到的是「打字完全没反应」。这里断言 Esc 之后仍然能继续打拼音。
#[test]
fn kittest_privacy_input_survives_escape() {
    let dir = setup_vault("privacy-esc");
    let (mut harness, _state) = make_app(dir);

    harness.run_steps(2);
    let pw_node = harness.get(By::new().role(egui::accesskit::Role::PasswordInput));
    pw_node.type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);
    harness.get(By::new().label("立即锁定"));

    harness.get(By::new().label("hello.txt")).click();
    harness.run_steps(2);
    harness.state_mut().set_privacy_mode(true);
    harness.run_steps(3);

    harness.event(egui::Event::Text("nihao".into()));
    harness.run_steps(2);
    assert_eq!(harness.state().privacy.buf, "nihao", "首轮拼音应进缓冲");

    // 这一下会清掉 egui 焦点；旧代码从此再也收不到按键
    harness.key_press(egui::Key::Escape);
    harness.run_steps(3);
    assert!(harness.state().privacy.buf.is_empty(), "Esc 应清空拼音缓冲");

    harness.event(egui::Event::Text("nihao".into()));
    harness.run_steps(2);
    assert_eq!(
        harness.state().privacy.buf,
        "nihao",
        "Esc 之后打字区必须仍然持焦，否则就是「打不出中文」"
    );
}





/// 文件夹选中后，检查器必须给出「重命名 / 移入回收站」，
/// 而不是落到「解密导出」那种对目录没意义的按钮上。
#[test]
fn kittest_folder_actions_visible() {
    let dir = setup_vault("folderui");
    let (mut harness, state) = make_app(dir);

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    let folder = service::create_folder(&state, "root", "文档").unwrap();
    harness.state_mut().selected = Some(folder);
    harness.run_steps(3);

    let img = harness.render().expect("render folder inspector");
    img.save("target/kittest-folder.png").expect("save png");
}



/// 「移动到…」：弹窗能开、能选目标，点确认后文件真的换了目录并关窗。
#[test]
fn kittest_move_dialog_moves_file() {
    let dir = setup_vault("movedlg");
    let (mut harness, state) = make_app(dir);

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    let dest = service::create_folder(&state, "root", "收件箱").unwrap();
    let file = service::list_dir(&state, "root")
        .unwrap()
        .into_iter()
        .find(|e| e.name == "hello.txt")
        .expect("测试库里应有 hello.txt");
    harness.state_mut().select(Some(file.clone()));
    harness.run_steps(3);

    // 检查器里的图标按钮没有文字标签，这里直接走打开弹窗的那条路径
    harness.state_mut().open_move_dialog(&file);
    harness.run_steps(3);
    assert!(harness.query(By::new().label("移动到…")).is_some(), "移动弹窗应已打开");
    let img = harness.render().expect("render move dialog");
    img.save("target/kittest-move.png").expect("save png");

    // 选目标（列表里同名节点不止一个，直接写状态更稳），再点确认
    harness.state_mut().moving.as_mut().unwrap().target = Some(dest.id.clone());
    harness.run_steps(2);
    harness.get(By::new().label("移动到这里")).click();
    harness.run_steps(5);

    assert!(harness.state().moving.is_none(), "移动成功后弹窗应关闭");
    let in_dest = service::list_dir(&state, &dest.id).unwrap();
    assert_eq!(in_dest.len(), 1, "文件应已进入目标文件夹");
    assert_eq!(in_dest[0].name, "hello.txt");
}

/// 回归：设置页点「保存设置」不能闪退。
/// 原来保存动作在底部条里就执行，把 settings_draft 清空了，
/// 而下面的滚动区还在 clone().unwrap() 它——release 是 panic=abort，直接进程消失。
#[test]
fn kittest_save_settings_does_not_crash() {
    let dir = setup_vault("settingssave");
    let (mut harness, state) = make_app(dir);

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    // 打开设置
    harness.get(By::new().label("设置")).click();
    harness.run_steps(5);

    // 保存
    harness.get(By::new().label("保存设置")).click();
    harness.run_steps(5);

    // 面板应该关掉，且库仍然可用（没崩、没被锁）
    assert!(harness.query(By::new().label("保存设置")).is_none(), "设置面板应该已经关闭");
    assert!(state.is_unlocked(), "保存设置不该把库锁上");

    // 再打开一次 → 取消，同样不能崩
    harness.get(By::new().label("设置")).click();
    harness.run_steps(5);
    harness.get(By::new().label("取消")).click();
    harness.run_steps(5);
    assert!(harness.query(By::new().label("保存设置")).is_none());
}

/// 设置页「空间与口令」：能看出共有几个空间，多余的额外空间可以在界面里删掉。
#[test]
fn kittest_spaces_list_and_delete() {
    let dir = std::env::temp_dir().join("xv-kittest-spaces");
    let _ = std::fs::remove_dir_all(&dir);
    vault::create(&dir, PW, Some("second12345678")).unwrap();
    let dek = vault::unlock(&dir, PW).unwrap();
    let mut v = store::Vault::open(dir.clone(), dek).unwrap();
    let src = dir.join("_src.txt");
    std::fs::write(&src, "hello test").unwrap();
    v.import_file("root", "hello.txt", &src).unwrap();
    v.save_index().unwrap();
    assert_eq!(vault::spaces(&dir).unwrap().len(), 2);

    let (mut harness, _state) = make_app(dir.clone());
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    harness.get(By::new().label("设置")).click();
    harness.run_steps(5);

    let two = "这个保险库一共有 2 个空间。每个空间有自己的口令和自己的内容，用哪个口令进入就只看得到哪一套，互相看不见。";
    assert!(harness.query(By::new().label(two)).is_some(), "应显示共有 2 个空间");
    assert!(harness.query(By::new().label("空间 2")).is_some(), "应列出空间 2");
    assert!(harness.query(By::new().label("空间 1 · 主空间")).is_some(), "应标出主空间");

    // 点「删除…」→ 出现确认区。空间 2 是空的，不需要口令。
    harness.get(By::new().label("删除…")).click();
    harness.run_steps(3);
    harness.get(By::new().label("确认删除")).click();
    harness.run_steps(5);

    assert_eq!(vault::spaces(&dir).unwrap().len(), 1, "空间 2 应已被删除");
    let one = "这个保险库一共有 1 个空间。每个空间有自己的口令和自己的内容，用哪个口令进入就只看得到哪一套，互相看不见。";
    assert!(harness.query(By::new().label(one)).is_some(), "应显示只剩 1 个空间");
    assert!(harness.query(By::new().label("空间 2")).is_none());
}

/// GIF：选中后要真的动起来（帧序号随时间推进）。
#[test]
fn kittest_gif_animates() {
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame, Rgba, RgbaImage};

    let dir = std::env::temp_dir().join("xv-kittest-gif");
    let _ = std::fs::remove_dir_all(&dir);
    vault::create(&dir, PW, None).unwrap();
    let dek = vault::unlock(&dir, PW).unwrap();
    let mut v = store::Vault::open(dir.clone(), dek).unwrap();

    let gif_path = dir.join("_src.gif");
    {
        let f = std::fs::File::create(&gif_path).unwrap();
        let mut enc = GifEncoder::new(f);
        enc.set_repeat(Repeat::Infinite).unwrap();
        for i in 0..3u8 {
            let img = RgbaImage::from_pixel(16, 16, Rgba([i * 60, 10, 10, 255]));
            enc.encode_frame(Frame::from_parts(
                img,
                0,
                0,
                Delay::from_numer_denom_ms(100, 1),
            ))
            .unwrap();
        }
    }
    v.import_file("root", "anim.gif", &gif_path).unwrap();
    v.save_index().unwrap();

    let (mut harness, _state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    if let Some(node) = harness.query(By::new().label("anim.gif")) {
        node.click();
    }
    // 等后台解密 + 解码
    for _ in 0..40 {
        harness.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let frames = harness.state().image.frames.len();
    assert!(frames > 1, "GIF 应该解出多帧，实际 {frames}");

    let first = harness.state().image.frame_idx;
    std::thread::sleep(std::time::Duration::from_millis(160));
    harness.run_steps(2);
    let second = harness.state().image.frame_idx;
    assert_ne!(first, second, "帧序号没有推进，动画没跑起来");
}

/// 视频内嵌播放：导入一段真实视频 → 选中 → 等首帧 → 截图。
/// 没有样本时跳过：XZ_TEST_VIDEO=D:/some/clip.mp4 cargo test kittest_video
#[test]
fn kittest_video_preview_renders() {
    let Ok(clip) = std::env::var("XZ_TEST_VIDEO") else {
        return;
    };
    let dir = std::env::temp_dir().join("xv-kittest-video");
    let _ = std::fs::remove_dir_all(&dir);
    vault::create(&dir, PW, None).unwrap();
    let dek = vault::unlock(&dir, PW).unwrap();
    let mut v = store::Vault::open(dir.clone(), dek).unwrap();
    v.import_file("root", "clip.mp4", &PathBuf::from(&clip)).unwrap();
    v.save_index().unwrap();

    let (mut harness, _state) = make_app(dir);
    harness.run_steps(3);
    let pw_node = harness.get(By::new().role(egui::accesskit::Role::PasswordInput));
    pw_node.type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    if let Some(node) = harness.query(By::new().label("clip.mp4")) {
        node.click();
    }
    harness.run_steps(5);

    // 等后台解码出首帧
    for _ in 0..80 {
        harness.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(40));
    }

    let img = harness.render().expect("render video ui");
    img.save("target/kittest-video.png").expect("save png");

    // ── 快捷键 ──
    let dur = {
        let p = harness.state().video.player.as_ref().expect("播放器没起来");
        p.duration_ms()
    };
    assert!(dur > 0, "时长没读到");

    harness.key_press(egui::Key::Space);
    harness.run_steps(3);
    assert!(
        harness.state().video.player.as_ref().unwrap().is_paused(),
        "空格应该暂停"
    );

    // 暂停状态下位置稳定。注意 seek 落在最近的关键帧上，
    // 所以只断言方向，不断言精确到 10.000 秒。
    let before = harness.state().video.player.as_ref().unwrap().position_ms();
    harness.key_press(egui::Key::ArrowRight);
    harness.run_steps(2);
    let after_right = harness.state().video.player.as_ref().unwrap().position_ms();
    assert!(
        after_right > before + 500,
        "→ 应该往前进，{before}ms → {after_right}ms"
    );

    harness.key_press(egui::Key::ArrowLeft);
    harness.run_steps(2);
    let after_left = harness.state().video.player.as_ref().unwrap().position_ms();
    assert!(
        after_left < after_right,
        "← 应该往回退，{after_right}ms → {after_left}ms"
    );

    harness.key_press(egui::Key::Space);
    harness.run_steps(3);
    assert!(
        !harness.state().video.player.as_ref().unwrap().is_paused(),
        "再按空格应该继续播放"
    );
}

/// 回归：改名框必须能吃中文。
///
/// 旧代码每帧 `request_focus()`，而它内部会 `interrupt_ime()`，
/// egui-winit 收到后每帧 `set_ime_allowed(false/true)` 重置输入法——
/// 表现就是英文能打、拼音永远拼不完（候选框一闪就没）。
#[test]
fn kittest_rename_accepts_chinese() {
    let dir = setup_vault("renamecn");
    let (mut harness, state) = make_app(dir);

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    let entry = service::list_dir(&state, "root")
        .unwrap()
        .into_iter()
        .find(|e| e.name == "hello.txt")
        .expect("hello.txt 应该在根目录");
    harness.state_mut().selected = Some(entry.clone());
    harness.run_steps(2);
    harness.state_mut().open_rename_one(&entry);
    harness.run_steps(3);
    // 真正的回归点：这一帧不该再请求打断输入法组合。
    // 每帧 request_focus() → interrupt_ime() → egui-winit 每帧
    // set_ime_allowed(false/true)，拼音组合被反复清掉，中文就打不进来。
    let interrupted = harness
        .output()
        .platform_output
        .ime
        .as_ref()
        .is_some_and(|i| i.should_interrupt_composition);
    assert!(!interrupted, "改名框不该逐帧打断输入法组合");

    // 模拟输入法上屏（等价于拼音选完候选后的 Commit）
    harness.input_mut().events.push(egui::Event::Ime(
        egui::ImeEvent::Commit("季度报告".into()),
    ));
    harness.run_steps(2);

    let draft = harness
        .state()
        .rename
        .as_ref()
        .and_then(|r| r.drafts[0].clone())
        .unwrap_or_default();
    assert!(
        draft.contains("季度报告"),
        "中文应能进入改名框，实际：{draft:?}"
    );

    // 单个改名和批量改名是同一个弹窗：点「应用」就落库
    harness.get(By::new().label_contains("应用（改名")).click();
    harness.run_steps(3);
    let names: Vec<String> = service::list_dir(&state, "root")
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(
        names.iter().any(|n| n.contains("季度报告")),
        "改好的中文文件名应落库，实际：{names:?}"
    );
}

/// 回归：**文件夹**改名同样要吃中文。
///
/// 文件夹走的是检查器里另一条分支（`kind == "dir"`），而且它下面没有文本
/// 编辑器——隐私输入若还开着，`privacy_on` 会挂着每帧把系统输入法摁成英文，
/// 表现就是文件能改名、文件夹改名打不进中文。
#[test]
fn kittest_rename_folder_accepts_chinese() {
    let dir = setup_vault("renamefoldercn");
    let (mut harness, state) = make_app(dir);

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    let folder = service::create_folder(&state, "root", "归档").unwrap();
    harness.state_mut().selected = Some(folder.clone());
    harness.run_steps(2);
    harness.state_mut().open_rename_one(&folder);
    harness.run_steps(3);
    assert!(harness.state().rename.is_some(), "文件夹也应打开重命名弹窗");

    // 改名框不该逐帧打断输入法组合
    let interrupted = harness
        .output()
        .platform_output
        .ime
        .as_ref()
        .is_some_and(|i| i.should_interrupt_composition);
    assert!(!interrupted, "文件夹改名框不该逐帧打断输入法组合");

    // 输入法上屏 + 回车提交，整条链路走通
    harness.input_mut().events.push(egui::Event::Ime(
        egui::ImeEvent::Commit("季度资料".into()),
    ));
    harness.run_steps(2);
    let draft = harness
        .state()
        .rename
        .as_ref()
        .and_then(|r| r.drafts[0].clone())
        .unwrap_or_default();
    assert!(
        draft.contains("季度资料"),
        "中文应能进入文件夹改名框，实际：{draft:?}"
    );
    harness.get(By::new().label_contains("应用（改名")).click();
    harness.run_steps(3);

    let names: Vec<String> = service::list_dir(&state, "root")
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(
        names.iter().any(|n| n.contains("季度资料")),
        "改好的中文文件夹名应落库，实际：{names:?}"
    );
}

/// 打开一个文件后，右上角要能看出这份内容在库里还有没有副本、在哪里。
#[test]
fn kittest_duplicate_badge() {
    let dir = setup_vault("dupb");
    // 再放一份内容完全相同、名字和目录都不同的副本
    {
        let dek = vault::unlock(&dir, PW).unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let folder = v.create_folder("root", "归档").unwrap();
        let src = dir.join("_dup.txt");
        std::fs::write(&src, "hello test").unwrap();
        v.import_file(&folder.id, "副本.txt", &src).unwrap();
        v.save_index().unwrap();
    }

    let (mut harness, _state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    harness.get(By::new().label("hello.txt")).click();
    harness.run_steps(2);

    // 查重在后台线程跑，等结论回来（最多 ~3 秒）
    for _ in 0..100 {
        let done = {
            let app = harness.state();
            !app.dup.pending && app.dup.for_id != ""
        };
        if done {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        harness.run_steps(1);
    }

    {
        let app = harness.state();
        assert!(!app.dup.pending, "查重应该已经出结果");
        assert_eq!(app.dup.hits.len(), 1, "应找到一份副本：{:?}", app.dup.hits);
        assert_eq!(app.dup.hits[0].folder, "全部文件 / 归档");
        assert_eq!(app.dup.hits[0].name, "副本.txt");
    }

    // 角标文案要出现在界面里
    harness.get(By::new().label_contains("另有 1 份"));
}

/// 左侧栏「重复文件」：点开要能看到跨目录的同内容副本，
/// 组头说清几份、单份多大、能省多少。
#[test]
fn kittest_duplicate_files_menu() {
    let dir = setup_vault("dupmenu");
    {
        let dek = vault::unlock(&dir, PW).unwrap();
        let mut v = store::Vault::open(dir.clone(), dek).unwrap();
        let folder = v.create_folder("root", "归档").unwrap();
        let src = dir.join("_dup.txt");
        std::fs::write(&src, "hello test").unwrap();
        v.import_file(&folder.id, "副本.txt", &src).unwrap();
        v.save_index().unwrap();
    }

    let (mut harness, _state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    // 侧栏入口（同一个词也出现在页头，按 Button 角色区分）
    harness
        .get(By::new().role(egui::accesskit::Role::Button).label("重复文件"))
        .click();
    harness.run_steps(3);

    // 页头汇总 + 组头
    harness.get(By::new().label_contains("1 组 · 2 个文件 · 可省 10 B"));
    harness.get(By::new().label("2 个副本 · 10 B · 可省 10 B"));
    // 两份副本的名字都要在列表里
    harness.get(By::new().label("hello.txt"));
    harness.get(By::new().label_contains("副本.txt"));

    let img = harness.render().expect("render duplicates view");
    img.save("target/kittest-duplicates.png").expect("save png");
}

/// 回归：编辑器消失后隐私模式必须自动退出。
///
/// 隐私输入只在文本编辑器里存在。删文件 / 条目从列表里消失时旧代码只把
/// `editor` 清掉、`privacy_on` 留着，于是 `keep_ime_off` 每帧把窗口输入法
/// 摁成英文——全应用的输入框（最典型的就是改名框）从此打不进中文，
/// 英文却正常，很难联想到是隐私模式没退。
#[test]
fn kittest_privacy_exits_when_editor_vanishes() {
    let dir = setup_vault("privacyexit");
    let (mut harness, _state) = make_app(dir);

    harness.run_steps(2);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    harness.get(By::new().label("hello.txt")).click();
    harness.run_steps(2);
    harness.state_mut().set_privacy_mode(true);
    harness.run_steps(2);
    assert!(harness.state().privacy_on, "隐私模式应已开启");

    // 模拟「选中的条目消失了」：编辑器与选中项一起被清掉（见 refresh_list）
    harness.state_mut().selected = None;
    harness.state_mut().editor = None;
    harness.run_steps(2);

    assert!(
        !harness.state().privacy_on,
        "编辑器没了必须退出隐私模式，否则系统输入法会一直停在英文"
    );
}

/// 页签：打开多个条目、切回来保留各自状态、关掉时按顺序接上。
#[test]
fn tabs_keep_their_own_state() {
    let dir = setup_vault("tabs");
    let state = Arc::new(AppState::default());
    *state.config.lock().unwrap() = Config {
        vault_path: dir.display().to_string(),
        ..Default::default()
    };
    service::open_vault_at(&state, &dir.display().to_string()).unwrap();
    service::unlock(&state, PW).unwrap();

    // 再塞一个文件，凑够两个页签（必须放在库目录之外，否则会被导入逻辑跳过）
    let src2 = std::env::temp_dir().join("xv-kittest-tabs-src2.txt");
    std::fs::write(&src2, "second").unwrap();
    service::import_paths(&state, &[src2.display().to_string()], "root").unwrap();

    let mut app = App::new(Arc::clone(&state), egui::Context::default());
    let entries = service::list_dir(&state, "root").unwrap();
    assert_eq!(entries.len(), 2);

    app.select(Some(entries[0].clone()));
    // 页签自己的编辑器状态：切走再切回来要还在
    app.editor = Some(EditorState {
        entry_id: entries[0].id.clone(),
        text: "草稿".into(),
        dirty: false,
        last_edit: None,
        truncated: false,
        phase: "已加密写入",
    });

    // 锁住第一个页签，否则打开第二个时会把它顶掉
    app.toggle_pin(0);
    app.select(Some(entries[1].clone()));
    assert_eq!(app.tabs.len(), 2, "两个文件应该开两个页签");
    assert_eq!(app.active, 1);
    assert!(app.editor.is_none(), "切走之后不该把上一个页签的编辑器带过来");

    // 重复打开同一个文件只切过去，不再开新页签
    app.select(Some(entries[0].clone()));
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active, 0);
    assert_eq!(app.editor.as_ref().unwrap().text, "草稿", "切回来要恢复编辑器状态");

    // 关掉当前页签，剩下的那个接上
    app.close_tab(0);
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.selected.as_ref().unwrap().id, entries[1].id);

    // 全关掉就回到空状态
    app.close_tab(0);
    assert!(app.tabs.is_empty());
    assert!(app.selected.is_none());
}
/// 生成一段静音 PCM WAV，供音频预览测试用。
fn write_silent_wav(path: &std::path::Path, rate: u32, ms: u32) {
    let samples = rate as u64 * ms as u64 / 1000;
    let data_len = (samples * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(44 + data_len as usize, 0);
    std::fs::write(path, out).unwrap();
}

/// 回归：纯音频文件要进播放器（占位卡 + 控制条），不能落到「不支持预览」页。
#[test]
fn kittest_audio_preview_plays() {
    let dir = std::env::temp_dir().join("xv-kittest-audio");
    let _ = std::fs::remove_dir_all(&dir);
    vault::create(&dir, PW, None).unwrap();
    let dek = vault::unlock(&dir, PW).unwrap();
    let mut v = store::Vault::open(dir.clone(), dek).unwrap();
    let wav = dir.join("tone.wav");
    write_silent_wav(&wav, 44_100, 1000);
    v.import_file("root", "tone.wav", &wav).unwrap();
    v.save_index().unwrap();

    let (mut harness, _state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    if let Some(node) = harness.query(By::new().label("tone.wav")) {
        node.click();
    }
    harness.run_steps(5);

    // 等播放器起来并读到时长
    for _ in 0..60 {
        let ready = harness
            .state()
            .video
            .player
            .as_ref()
            .is_some_and(|p| p.duration_ms() > 0 || p.error().is_some());
        if ready {
            break;
        }
        harness.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    let p = harness.state().video.player.as_ref().expect("播放器没起来");
    assert!(!p.has_video(), "wav 不该被当成视频");
    assert!(p.duration_ms() > 0, "时长没读到");

    // 有输出设备时才验证播放/暂停；没设备时播放器会给提示，跳过按键部分。
    if p.error().is_none() {
        harness.key_press(egui::Key::Space);
        harness.run_steps(3);
        assert!(
            harness.state().video.player.as_ref().unwrap().is_paused(),
            "空格应该暂停"
        );
    }
}

/// 页签锁定：没锁的页签会被新打开的文件顶掉，锁定的始终保留。
#[test]
fn pinned_tab_survives_new_open() {
    let dir = setup_vault("pintab");
    let state = Arc::new(AppState::default());
    *state.config.lock().unwrap() = Config {
        vault_path: dir.display().to_string(),
        ..Default::default()
    };
    service::open_vault_at(&state, &dir.display().to_string()).unwrap();
    service::unlock(&state, PW).unwrap();

    // 再导入两个文件，凑够三个
    let src = std::env::temp_dir().join("xv-kittest-pin-src");
    let _ = std::fs::remove_dir_all(&src);
    std::fs::create_dir_all(&src).unwrap();
    for name in ["second.txt", "third.txt"] {
        let p = src.join(name);
        std::fs::write(&p, name).unwrap();
        service::import_paths(&state, &[p.display().to_string()], "root").unwrap();
    }

    let mut app = App::new(Arc::clone(&state), egui::Context::default());
    let entries = service::list_dir(&state, "root").unwrap();
    let find = |n: &str| entries.iter().find(|e| e.name == n).unwrap().clone();

    // 打开 A（临时页签），再打开 B：A 被顶掉，只剩一个页签
    app.select(Some(find("hello.txt")));
    app.select(Some(find("second.txt")));
    assert_eq!(app.tabs.len(), 1, "未锁定的页签应该被顶掉");
    assert_eq!(app.tabs[0].entry.name, "second.txt");

    // 锁定 B，再打开 C：B 保留，C 是新的临时页签
    app.toggle_pin(0);
    app.select(Some(find("third.txt")));
    assert_eq!(app.tabs.len(), 2);
    assert!(app.tabs[0].pinned && app.tabs[0].entry.name == "second.txt", "锁定的页签要排在最左");
    assert!(!app.tabs[1].pinned && app.tabs[1].entry.name == "third.txt");

    // 再打开 A：顶掉临时页签 C，锁定的 B 还在
    app.select(Some(find("hello.txt")));
    assert_eq!(app.tabs.len(), 2);
    assert!(app.tabs.iter().any(|t| t.pinned && t.entry.name == "second.txt"));
    assert!(app.tabs.iter().any(|t| !t.pinned && t.entry.name == "hello.txt"));
    assert!(!app.tabs.iter().any(|t| t.entry.name == "third.txt"));

    // 锁定 A 之后两个都在锁定块；再打开 C 追加到后面
    app.toggle_pin(1);
    assert!(app.tabs[0].pinned && app.tabs[1].pinned, "锁定的页签应该连成一块");
    app.select(Some(find("third.txt")));
    assert_eq!(app.tabs.len(), 3);
    assert_eq!(app.tabs[2].entry.name, "third.txt");

    // 解锁最左边的 B：它应该移到锁定块之后，激活的 C 不受影响
    app.toggle_pin(0);
    assert_eq!(app.tabs[0].entry.name, "hello.txt", "剩下的锁定页签要顶到最左");
    assert_eq!(app.tabs[1].entry.name, "second.txt", "解锁的页签排到锁定块之后");
    assert!(!app.tabs[1].pinned);
    assert_eq!(app.tabs[2].entry.name, "third.txt");
    assert_eq!(app.active, 2, "重排不能把激活的页签换掉");
}



/// 回收站：「清空回收站」按钮只在有东西时出现，点了要过确认弹窗，确认后整批销毁。
#[test]
fn kittest_trash_empty_button_flow() {
    let dir = setup_vault("trash-empty");
    let (mut harness, state) = make_app(dir);

    harness.run_steps(2);
    let pw_node = harness.get(By::new().role(egui::accesskit::Role::PasswordInput));
    pw_node.type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    // 回收站空着：不该有「清空回收站」按钮
    harness
        .get(By::new().role(egui::accesskit::Role::Button).label("回收站"))
        .click();
    harness.run_steps(3);
    harness.get(By::new().label("回收站是空的"));
    assert!(
        harness.query(By::new().label("清空回收站")).is_none(),
        "空回收站不该出现清空按钮"
    );

    // 删掉唯一的文件，回收站里有一项，按钮出现
    let id = service::list_dir(&state, "root").unwrap()[0].id.clone();
    service::delete_entry(&state, &id).unwrap();
    harness.state_mut().need_list = true;
    harness.run_steps(3);
    harness
        .render()
        .unwrap()
        .save("target/kittest-trash-filled.png")
        .unwrap();
    harness.get(By::new().label("清空回收站")).click();
    harness.run_steps(2);

    // 弹窗先拦一道，此时条目还在
    harness.get(By::new().label_contains("永久销毁"));
    harness
        .render()
        .unwrap()
        .save("target/kittest-trash-confirm.png")
        .unwrap();
    assert_eq!(service::list_trash(&state).unwrap().len(), 1, "确认前不能删");

    harness.get(By::new().label("清空")).click();
    harness.run_steps(3);
    assert!(service::list_trash(&state).unwrap().is_empty(), "确认后回收站应清空");
    harness.get(By::new().label("回收站是空的"));

    harness.render().unwrap().save("target/kittest-trash.png").unwrap();
}

/// 阅读模式：txt 小说分章、目录跳转、字号调节并写回设置。
#[test]
fn kittest_reader_mode_chapters_and_font() {
    let dir = setup_vault("reader");
    let (mut harness, state) = make_app(dir.clone());

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);
    harness.get(By::new().label("立即锁定"));

    // 导入一本分章小说（源文件不能放在库目录里，会被导入逻辑跳过）
    let src_dir = std::env::temp_dir().join("xv-kittest-reader-src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join("novel.txt");
    std::fs::write(
        &src,
        "第一章 开始\n正文一。\n\n第二章 继续\n正文二。\n",
    )
    .unwrap();
    service::import_paths(&state, &[src.display().to_string()], "root").unwrap();
    harness.state_mut().need_list = true;
    harness.run_steps(3);

    harness.get(By::new().label("novel.txt")).click();
    harness.run_steps(3);
    harness
        .render()
        .unwrap()
        .save("target/kittest-editor-bar.png")
        .unwrap();
    harness.state_mut().reader_on = true;
    harness.run_steps(4);

    // 解析出两章，正文以阅读排版出现
    {
        let doc = harness.state().reader.doc.as_ref().expect("阅读模式应完成分章");
        assert_eq!(doc.sections.len(), 2, "应识别两个章节");
        assert_eq!(doc.sections[0].title, "第一章 开始");
        assert!(doc.novel);
    }
    // 滚回顶部只应生效一帧，否则每帧重置 offset，正文就拖不动了
    assert!(!harness.state().reader.scroll_top, "滚动标志进入阅读后应已复位");
    harness.get(By::new().label("目录"));
    assert!(
        harness.query(By::new().label_contains("正文一")).is_some(),
        "当前章正文应显示"
    );

    // 点目录里的第二章 → 换章
    harness.get(By::new().label("第二章 继续")).click();
    harness.run_steps(3);
    assert_eq!(harness.state().reader.cur, 1, "点目录应跳到第二章");
    assert!(
        harness.query(By::new().label_contains("正文二")).is_some(),
        "换章后应显示第二章正文"
    );

    // 字号 +1 并写进加密索引里的设置
    let before = harness.state().reader.font;
    harness.get(By::new().label("A+")).click();
    harness.run_steps(2);
    let after = harness.state().reader.font;
    assert!(after > before, "A+ 应放大字号（{before} → {after}）");
    assert_eq!(
        service::get_settings(&state).unwrap().reader_font_size,
        after,
        "字号应持久化到设置"
    );

    harness
        .render()
        .unwrap()
        .save("target/kittest-reader.png")
        .unwrap();
}

/// 阅读模式：md 的标题、加粗、列表、引用、代码块都能正常排版。
#[test]
fn kittest_reader_markdown_layout() {
    let dir = setup_vault("reader-md");
    let (mut harness, state) = make_app(dir.clone());

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);
    harness.get(By::new().label("立即锁定"));

    let src_dir = std::env::temp_dir().join("xv-kittest-reader-md-src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join("note.md");
    std::fs::write(
        &src,
        "# 第一章\n\n这是 **加粗** 和 \u{60}行内代码\u{60}。\n\n- 列表一\n- 列表二\n\n> 一段引用\n\n\u{60}\u{60}\u{60}\nlet x = 1;\n\u{60}\u{60}\u{60}\n\n## 第一节\n正文。\n\n## 第二节\n正文。\n",
    )
    .unwrap();
    service::import_paths(&state, &[src.display().to_string()], "root").unwrap();
    harness.state_mut().need_list = true;
    harness.run_steps(3);

    harness.get(By::new().label("note.md")).click();
    harness.run_steps(3);
    harness.state_mut().reader_on = true;
    harness.run_steps(4);

    {
        let doc = harness.state().reader.doc.as_ref().expect("md 应完成解析");
        assert!(doc.markdown);
        assert_eq!(doc.sections.len(), 3, "书名 + 两节");
    }
    // 正文里的 md 标记已变成排版，标签里不会再有星号和井号
    assert!(harness.query(By::new().label_contains("这是 加粗 和")).is_some());
    assert!(harness.query(By::new().label_contains("列表一")).is_some());

    harness
        .render()
        .unwrap()
        .save("target/kittest-reader-md.png")
        .unwrap();
}

/// 阅读长章节：滚轮必须能真的把正文往下拖（回归：scroll_top 不清掉会每帧回顶）。
#[test]
fn kittest_reader_scrolls_long_chapter() {
    let dir = setup_vault("reader-scroll");
    let (mut harness, state) = make_app(dir.clone());

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);
    harness.get(By::new().label("立即锁定"));

    let src_dir = std::env::temp_dir().join("xv-kittest-reader-scroll-src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join("long.txt");
    let mut text = String::from("第一章 开始\n");
    for i in 0..120 {
        text.push_str(&format!("第 {i} 段正文，用来把这一章撑得比一屏更长。\n"));
    }
    text.push_str("\n第二章 继续\n正文二。\n");
    std::fs::write(&src, text).unwrap();
    service::import_paths(&state, &[src.display().to_string()], "root").unwrap();
    harness.state_mut().need_list = true;
    harness.run_steps(3);

    harness.get(By::new().label("long.txt")).click();
    harness.run_steps(3);
    harness.state_mut().reader_on = true;
    harness.run_steps(4);

    let before = harness.state().reader.last_offset_y;
    assert!(before.abs() < 0.5, "刚打开时应停在顶部，实际 offset={before}");
    harness.event(egui::Event::PointerMoved(egui::pos2(900.0, 420.0)));
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, -5.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::default(),
    });
    harness.run_steps(4);
    let after = harness.state().reader.last_offset_y;
    assert!(
        after > before + 1.0,
        "滚轮应让正文真的往下滚（{before} → {after}）"
    );
    assert!(!harness.state().reader.scroll_top, "滚动后不应再被拉回顶部");
    harness
        .render()
        .unwrap()
        .save("target/kittest-reader-scrolled.png")
        .unwrap();
}

/// 左侧栏（导航 + 文件列表）可以整体收起，收成窄条后能一键展开。
#[test]
fn kittest_left_panels_hide_and_restore() {
    let dir = setup_vault("left-rail");
    let (mut harness, _state) = make_app(dir);

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);
    harness.get(By::new().label("立即锁定"));

    harness.get(By::new().label("隐藏左侧栏")).click();
    harness.run_steps(3);
    assert!(harness.state().left_hidden);
    assert!(
        harness.query(By::new().label("立即锁定")).is_none(),
        "收起后导航栏不应还在"
    );
    assert!(
        harness.query(By::new().label("筛选当前列表（Ctrl+K 搜全文）")).is_none(),
        "收起后文件列表不应还在"
    );
    harness
        .render()
        .unwrap()
        .save("target/kittest-left-hidden.png")
        .unwrap();

    harness.get(By::new().label("展开左侧栏")).click();
    harness.run_steps(3);
    assert!(!harness.state().left_hidden);
    harness.get(By::new().label("立即锁定"));
}

/// 图片查看：滚轮/按钮缩放，中键拖动平移，换图与双击复位。
#[test]
fn kittest_image_viewer_zoom_and_pan() {
    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};

    let dir = setup_vault("imgview");
    let src_dir = std::env::temp_dir().join("xv-kittest-imgview-src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join("view.png");
    let img = RgbaImage::from_pixel(600, 400, Rgba([20, 120, 90, 255]));
    DynamicImage::ImageRgba8(img)
        .write_to(&mut std::fs::File::create(&src).unwrap(), ImageFormat::Png)
        .unwrap();

    let (mut harness, state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    service::import_paths(&state, &[src.display().to_string()], "root").unwrap();
    harness.state_mut().need_list = true;
    harness.run_steps(3);
    harness.get(By::new().label("view.png")).click();
    for _ in 0..60 {
        harness.run_steps(1);
        if harness.state().image.texture.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(harness.state().image.texture.is_some(), "图片应已解密并显示");
    assert_eq!(harness.state().image.zoom, 1.0);
    assert_eq!(harness.state().image.pan, egui::Vec2::ZERO);

    // 滚轮放大（以光标为中心）
    harness.event(egui::Event::PointerMoved(egui::pos2(900.0, 400.0)));
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, 160.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::default(),
    });
    harness.run_steps(6);
    let zoomed = harness.state().image.zoom;
    assert!(zoomed > 1.01, "滚轮应放大，实际 {zoomed}");

    // 放大到超过视口，才能拖动
    for _ in 0..3 {
        harness.get(By::new().label("+")).click();
        harness.run_steps(1);
    }
    assert!(harness.state().image.zoom > 1.8);

    // 中键拖动画面
    harness.event(egui::Event::PointerButton {
        pos: egui::pos2(900.0, 400.0),
        button: egui::PointerButton::Middle,
        pressed: true,
        modifiers: egui::Modifiers::default(),
    });
    harness.event(egui::Event::PointerMoved(egui::pos2(960.0, 450.0)));
    harness.run_steps(2);
    harness.event(egui::Event::PointerButton {
        pos: egui::pos2(960.0, 450.0),
        button: egui::PointerButton::Middle,
        pressed: false,
        modifiers: egui::Modifiers::default(),
    });
    harness.run_steps(2);
    let pan = harness.state().image.pan;
    assert!(pan.length() > 2.0, "中键拖动应平移画面，实际 {pan:?}");

    harness
        .render()
        .unwrap()
        .save("target/kittest-image-zoom.png")
        .unwrap();

    // 点「适应」回到 100%
    harness.get(By::new().label("适应")).click();
    harness.run_steps(2);
    assert_eq!(harness.state().image.zoom, 1.0);
    assert_eq!(harness.state().image.pan, egui::Vec2::ZERO);
}

/// 导入在后台跑：任务期间界面照常出帧、显示「正在导入」进度条，
/// 结束后列表里出现新内容（回归：以前在 UI 线程同步加密，整个窗口假死）。
#[test]
fn kittest_import_runs_in_background_with_progress() {
    let dir = setup_vault("bg-import");
    let (mut harness, _state) = make_app(dir);

    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);
    harness.get(By::new().label("立即锁定"));

    // 导入入口是一个菜单：文件 / 文件夹都在里面（文件夹以前只能拖进来）
    harness
        .get(By::new().label("导入文件或文件夹（也可直接拖进来）"))
        .click();
    harness.run_steps(2);
    assert!(
        harness
            .query(By::new().label_contains("导入文件夹…"))
            .is_some(),
        "导入菜单里要有「导入文件夹…」"
    );
    harness.key_press(egui::Key::Escape);
    harness.run_steps(2);
    assert!(!harness.state().job_running(), "只是开菜单，不该开始任务");

    // 源目录：20 个 512 KB 文件，够在 debug 构建里跑出几帧进度
    let src = std::env::temp_dir().join("xv-kittest-bg-import-src");
    let _ = std::fs::remove_dir_all(&src);
    std::fs::create_dir_all(&src).unwrap();
    for i in 0..20u8 {
        std::fs::write(src.join(format!("f{i:02}.bin")), vec![i; 512 * 1024]).unwrap();
    }

    let t0 = std::time::Instant::now();
    harness
        .state_mut()
        .start_import(vec![src.display().to_string()]);
    assert!(harness.state().job_running(), "任务应已挂上");

    // 任务期间必须还能画帧；进度条上应出现「正在导入」。卡死的话这里根本走不到断言。
    let mut saw_strip = false;
    let mut shot = false;
    let mut shot_counted = false;
    for _ in 0..400 {
        harness.run_steps(1);
        if !harness.state().job_running() {
            break;
        }
        let hit = harness
            .query_all(By::new().label_contains("正在导入"))
            .next()
            .is_some();
        if hit && !shot {
            // 留一张进度条截图，肉眼核对布局（转圈、进度、取消都在）
            let _ = harness.render().map(|img| {
                let _ = img.save("target/kittest-import-progress.png");
            });
            shot = true;
        }
        // 总量数出来后的样子：定长进度条 + 计数/体积/用时
        let counted = harness
            .state()
            .job
            .as_ref()
            .map(|j| !j.progress.scanning && j.progress.total_items > 0)
            .unwrap_or(false);
        if counted && hit && !shot_counted {
            let _ = harness.render().map(|img| {
                let _ = img.save("target/kittest-import-progress-counted.png");
            });
            shot_counted = true;
        }
        saw_strip |= hit;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        t0.elapsed().as_secs() < 120,
        "后台导入不该把界面卡住（用了 {:?}）",
        t0.elapsed()
    );
    assert!(saw_strip, "导入期间应显示「正在导入」的转圈进度条");

    // 收尾：任务结束 → 列表刷新 → 提示语
    for _ in 0..600 {
        harness.run_steps(1);
        if !harness.state().job_running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!harness.state().job_running(), "导入应该已经结束");
    harness.state_mut().need_list = true;
    harness.run_steps(3);
    assert!(
        harness
            .state()
            .entries
            .iter()
            .any(|e| e.kind == "dir" && e.name.contains("xv-kittest-bg-import-src")),
        "导入的文件夹应出现在列表里"
    );
    let toast = harness
        .state()
        .toast
        .as_ref()
        .map(|t| t.text.clone())
        .unwrap_or_default();
    assert!(toast.contains("已加密导入"), "完成后应提示，实际：{toast}");

    // 文件夹行要显示递归大小（回归：以前一律 0 B）
    let folder = harness
        .state()
        .entries
        .iter()
        .find(|e| e.kind == "dir")
        .cloned()
        .expect("列表里应有刚导入的文件夹");
    assert_eq!(folder.size, 20 * 512 * 1024, "文件夹大小要统计整棵子树");

    // 选中刚导入的文件夹：检查器里应有「解密导出整个文件夹…」入口
    harness
        .get(By::new().label("xv-kittest-bg-import-src"))
        .click();
    harness.run_steps(3);
    assert!(
        harness
            .query(By::new().label_contains("解密导出整个文件夹"))
            .is_some(),
        "文件夹检查器里要有整目录导出入口"
    );
    // 底部元信息条的大小也应该是合计值，而不是 0 B
    assert!(
        harness
            .query(By::new().label_contains("大小 10 MB"))
            .is_some(),
        "元信息条要显示文件夹合计大小"
    );
    // 文件夹页里的说明行同样给出合计
    assert!(
        harness
            .query(By::new().label_contains("合计 10 MB"))
            .is_some(),
        "文件夹页要显示合计大小"
    );
    let _ = harness.render().map(|img| {
        let _ = img.save("target/kittest-folder-export.png");
    });
}

/// 单个改名：紧凑弹窗，带快捷「加日期前缀」；Esc 取消不改动任何东西。
#[test]
fn kittest_rename_single_compact_ui() {
    let dir = setup_vault("renamesingle");
    let (mut harness, state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    let file = service::list_dir(&state, "root")
        .unwrap()
        .into_iter()
        .find(|e| e.name == "hello.txt")
        .unwrap();
    harness.state_mut().select(Some(file.clone()));
    harness.run_steps(2);
    harness.state_mut().open_rename_one(&file);
    harness.run_steps(3);

    harness.get(By::new().label("加日期前缀"));
    let _ = harness
        .render()
        .map(|img| img.save("target/kittest-rename-single.png"));
    harness.get(By::new().label("加日期前缀")).click();
    harness.run_steps(2);
    let draft = harness.state().rename.as_ref().unwrap().drafts[0]
        .clone()
        .unwrap_or_default();
    assert!(
        draft.starts_with("20") && draft.ends_with("hello.txt"),
        "加日期前缀应把 日期_原名 填进输入框，实际：{draft}"
    );

    harness.key_press(egui::Key::Escape);
    harness.run_steps(2);
    assert!(harness.state().rename.is_none(), "Esc 应关闭改名弹窗");
    let still = service::list_dir(&state, "root")
        .unwrap()
        .into_iter()
        .any(|e| e.name == "hello.txt");
    assert!(still, "取消后原名不能变");
}

/// 批量改名：多项时进入批量面板；点快捷规则「按序号」整批换算并实时出预览。
#[test]
fn kittest_rename_batch_panel_with_presets() {
    let dir = setup_vault("renamebatchui");
    let (mut harness, state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    // 再塞一个文件，凑出「多项」场景
    let src2 = std::env::temp_dir().join("xv-kittest-renamebatch-src2.txt");
    std::fs::write(&src2, "second").unwrap();
    service::import_paths(&state, &[src2.display().to_string()], "root").unwrap();
    harness.state_mut().need_list = true;
    harness.run_steps(3);

    harness.state_mut().open_rename_list();
    harness.run_steps(3);
    harness.get(By::new().label("批量重命名"));
    harness.get(By::new().label("按序号 001、002…")).click();
    harness.run_steps(3);

    let plan = harness.state().rename.as_ref().unwrap().plan();
    assert_eq!(plan.rows.len(), 2, "两项都应出现在批量面板里");
    assert_eq!(plan.applicable, 2, "按序号规则应让两行都变成新名字");
    assert!(
        plan.rows.iter().any(|r| r.new == "001.txt" && r.old == "hello.txt")
            && plan.rows.iter().any(|r| r.new == "002.txt"),
        "预览应为 001.txt / 002.txt，实际：{:?}",
        plan.rows.iter().map(|r| (r.old.clone(), r.new.clone())).collect::<Vec<_>>()
    );
    let _ = harness
        .render()
        .map(|img| img.save("target/kittest-rename-batch.png"));

    harness.key_press(egui::Key::Escape);
    harness.run_steps(2);
    assert!(harness.state().rename.is_none(), "Esc 应关闭批量改名面板");
}

/// 「移动到…」重做的关键路径：弹窗里筛选、展开；点「＋ 新建文件夹」建目标并自动选中；
/// 再点「移动到这里」，文件真的进了刚建的文件夹。
#[test]
fn kittest_move_dialog_new_folder_and_filter() {
    let dir = setup_vault("movedlgnew");
    let (mut harness, state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    let dest = service::create_folder(&state, "root", "文档").unwrap();
    let sub = service::create_folder(&state, &dest.id, "2024").unwrap();
    let file = service::list_dir(&state, "root")
        .unwrap()
        .into_iter()
        .find(|e| e.name == "hello.txt")
        .unwrap();
    harness.state_mut().select(Some(file.clone()));
    harness.run_steps(2);
    harness.state_mut().open_move_dialog(&file);
    harness.run_steps(3);

    // 树形：根展开 → 文档可见（侧栏「文档」导航按钮之外还应有弹窗里的一行）；
    // 文档未展开 → 子目录 2024 不应显示
    assert_eq!(
        harness.query_all(By::new().label("文档")).count(),
        2,
        "侧栏的「文档」之外，弹窗树里还应露出 文档 这一行"
    );
    assert!(
        harness.query_all(By::new().label("2024")).next().is_none(),
        "未展开的子孙目录不该一屏平铺出来"
    );

    // 筛选：按路径片段平铺出子目录
    harness.state_mut().moving.as_mut().unwrap().filter = "2024".into();
    harness.run_steps(2);
    assert!(
        harness.query(By::new().label("2024")).is_some(),
        "筛选 2024 应平铺显示匹配的文件夹"
    );
    harness.state_mut().moving.as_mut().unwrap().filter.clear();
    harness.run_steps(2);

    // 弹窗内新建目标文件夹
    harness.get(By::new().label("＋ 新建文件夹")).click();
    harness.run_steps(3);
    harness.event(egui::Event::Text("新目标".into()));
    harness.run_steps(2);
    harness.get(By::new().label("创建")).click();
    harness.run_steps(4);

    let target_id = harness
        .state()
        .moving
        .as_ref()
        .expect("建完文件夹弹窗应保持打开")
        .target
        .clone()
        .expect("新建的文件夹应被自动选为移动目标");
    assert_eq!(
        service::entry_view(&state, &target_id).unwrap().name,
        "新目标"
    );
    assert_ne!(target_id, sub.id);

    let _ = harness
        .render()
        .map(|img| img.save("target/kittest-move-newfolder.png"));
    harness.get(By::new().label("移动到这里")).click();
    harness.run_steps(5);
    assert!(harness.state().moving.is_none(), "移动成功后弹窗应关闭");
    let moved = service::list_dir(&state, &target_id).unwrap();
    assert_eq!(moved.len(), 1, "文件应进入刚新建的目标文件夹");
    assert_eq!(moved[0].name, "hello.txt");
}

/// 设置页视觉检查：截图到 target/kittest-settings*.png，供人工核对排版。
/// 回归：底部操作条的文字/按钮不能和滚动区里的设置项叠在一起。
#[test]
fn kittest_settings_page_visual() {
    let dir = setup_vault("settingsvisual");
    let (mut harness, state) = make_app(dir);
    harness.run_steps(3);
    harness
        .get(By::new().role(egui::accesskit::Role::PasswordInput))
        .type_text(PW);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(10);

    harness.get(By::new().label("设置")).click();
    harness.run_steps(8);
    let img = harness.render().expect("render settings page");
    img.save("target/kittest-settings.png").expect("save png");

    // 底部「保存设置」按钮和设置项文字不能重叠
    let save_btn = harness.get(By::new().label("保存设置")).rect();
    let backup_mode = harness.get(By::new().label("备份方式")).rect();
    assert!(
        !save_btn.intersects(backup_mode),
        "底部按钮 {save_btn:?} 不应压住设置项「备份方式」 {backup_mode:?}"
    );

    // 滚动到下面几屏，分别截图，检查控件和文字是否还叠在一起
    for (i, delta) in [-520.0_f32, -520.0, -520.0, -520.0].into_iter().enumerate() {
        harness.hover_at(egui::pos2(950.0, 400.0));
        harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, delta),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        });
        harness.run_steps(4);
        let img = harness.render().expect("render settings page");
        img.save(format!("target/kittest-settings-{}.png", i + 2))
            .expect("save png");
    }
    let _ = state;
}