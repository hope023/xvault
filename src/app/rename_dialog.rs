//! 重命名：单个改名和批量改名合并成一个弹窗。
//!
//! 两个入口共用同一份状态：文件列表工具栏（当前文件夹里筛选命中的项）和
//! 检查器（只有选中的那一项）。弹窗里每一行都能单独勾选、单独改名字；
//! 「规则」只是给没手动改过的行批量填新名字的辅助，不会覆盖手改的内容。
//!
//! 规则管线：查找替换（作用于全名，含扩展名）→ 拆扩展名 → 清理乱码长串（可选）
//! → 前缀/后缀/序号（都插在扩展名前）；模板模式则用 {name}/{n} 生成整个主干。
//!
//! 预览与 service::batch_rename 的校验一一对应：同一文件夹内查重，要改名的行
//! 统一先让出旧名再按顺序占新名（A↔B 互换因此合法）。预览全绿时应用一定成功；
//! 只要有一行标红，整批都不动。

use std::collections::HashSet;

use eframe::egui::{self, Align, Align2, Color32, CornerRadius, Label, Layout, Stroke, TextEdit, Vec2};

use super::theme;
use super::widgets::{self, Icon};
use super::{App, Nav};

/// 打开弹窗时的一份条目快照（id + 父目录 + 名字），改名过程不受列表刷新影响。
pub struct RenameItem {
    pub id: String,
    pub parent: String,
    pub name: String,
}

pub struct RenameState {
    pub items: Vec<RenameItem>,
    /// 每一行是否参与这次改名。默认全选。
    pub checked: Vec<bool>,
    /// 手动改过的行：Some(名字) 后不再被规则覆盖；None = 跟着规则走。
    pub drafts: Vec<Option<String>>,
    /// 涉及到的每个文件夹里的全部名字（含没被纳入的兄弟项），用于重名检查。
    pub siblings: Vec<(String, String)>,
    /// 弹窗内的行筛选（按原名字/新名字匹配）
    pub filter: String,
    /// 打开后把焦点交给哪一行的输入框（单个改名时自动聚焦）。
    pub focus_row: Option<usize>,

    // 规则
    pub find: String,
    pub replace: String,
    pub prefix: String,
    pub suffix: String,
    /// 清理乱码长串：去掉看起来像机器生成的名字段，合并重复分隔符
    pub clean: bool,
    pub numbering: bool,
    pub num_start: i64,
    pub num_digits: usize,
    pub num_sep: String,

    // 模板模式
    pub template_on: bool,
    pub template: String,
}

impl RenameState {
    pub fn open(items: Vec<RenameItem>, siblings: Vec<(String, String)>) -> Self {
        let focus_row = (items.len() == 1).then_some(0);
        Self {
            checked: vec![true; items.len()],
            drafts: vec![None; items.len()],
            items,
            siblings,
            filter: String::new(),
            focus_row,
            find: String::new(),
            replace: String::new(),
            prefix: String::new(),
            suffix: String::new(),
            clean: false,
            numbering: false,
            num_start: 1,
            num_digits: 2,
            num_sep: "_".into(),
            template_on: false,
            template: "{name}-{n}".into(),
        }
    }

    fn rules(&self) -> Rules {
        Rules {
            find: self.find.clone(),
            replace: self.replace.clone(),
            prefix: self.prefix.clone(),
            suffix: self.suffix.clone(),
            clean: self.clean,
            template: self.template_on.then(|| self.template.clone()),
            numbering: self.numbering,
            num_start: self.num_start,
            num_digits: self.num_digits,
            num_sep: self.num_sep.clone(),
        }
    }

    /// 预演一次：逐行算新名，再做同文件夹查重。
    ///
    /// 与 service::batch_rename 同一套占用规则：未勾选（以及不属于本次改名）的
    /// 名字照常占位；要改名的行统一先让出旧名，再按顺序占新名；同批不变的
    /// 条目名字始终占着。手动改过的行按手写的名字校验。
    pub fn plan(&self) -> Plan {
        let rules = self.rules();
        let mut taken: HashSet<(String, String)> = self.siblings.iter().cloned().collect();
        // 兄弟项快照可能缺项，条目自己的旧名一定要占上
        for it in &self.items {
            taken.insert((it.parent.clone(), it.name.clone()));
        }

        // (新名字, 有没有变, 为什么不能改)
        struct Draft {
            new: String,
            changed: bool,
            problem: Option<String>,
        }

        // 第一遍：算出每行（仅勾选行）的新名，序号按勾选顺序连续
        let mut drafts: Vec<Option<Draft>> = (0..self.items.len()).map(|_| None).collect();
        let mut seq = rules.num_start;
        for (idx, it) in self.items.iter().enumerate() {
            if !self.checked.get(idx).copied().unwrap_or(false) {
                continue;
            }
            let cur_seq = seq;
            seq += 1;
            let res = match self.drafts.get(idx).and_then(|d| d.as_ref()) {
                Some(manual) => validate_name(manual),
                None => plan_name(&rules, &it.name, cur_seq),
            };
            drafts[idx] = Some(match res {
                Ok(new) => {
                    let changed = new != it.name;
                    Draft { new, changed, problem: None }
                }
                Err(problem) => Draft { new: String::new(), changed: false, problem: Some(problem) },
            });
        }

        // 第二遍：统一让出旧名，再按顺序占新名
        for idx in 0..self.items.len() {
            if let Some(d) = &drafts[idx] {
                if d.changed {
                    taken.remove(&(self.items[idx].parent.clone(), self.items[idx].name.clone()));
                }
            }
        }
        for idx in 0..self.items.len() {
            if let Some(d) = &mut drafts[idx] {
                if d.problem.is_none() && d.changed {
                    let key = (self.items[idx].parent.clone(), d.new.clone());
                    if taken.contains(&key) {
                        d.problem = Some("这个名字在文件夹里已被占用".into());
                    } else {
                        taken.insert(key);
                    }
                }
            }
        }

        let mut rows = Vec::with_capacity(self.items.len());
        let mut applicable = 0usize;
        let mut problems = 0usize;
        let mut checked_count = 0usize;
        for (idx, it) in self.items.iter().enumerate() {
            match drafts[idx].take() {
                Some(d) => {
                    checked_count += 1;
                    if d.problem.is_some() {
                        problems += 1;
                    } else if d.changed {
                        applicable += 1;
                    }
                    rows.push(PlannedRow {
                        idx,
                        old: it.name.clone(),
                        new: d.new,
                        problem: d.problem,
                        changed: d.changed,
                        checked: true,
                    });
                }
                None => rows.push(PlannedRow {
                    idx,
                    old: it.name.clone(),
                    new: String::new(),
                    problem: None,
                    changed: false,
                    checked: false,
                }),
            }
        }
        Plan { rows, applicable, problems, checked_count }
    }
}

pub struct Plan {
    pub rows: Vec<PlannedRow>,
    /// 预览没有问题、名字确实变了、可以应用的行数
    pub applicable: usize,
    pub problems: usize,
    pub checked_count: usize,
}

pub struct PlannedRow {
    /// 对应 items 的下标，应用时用它换回条目 id
    pub idx: usize,
    pub old: String,
    pub new: String,
    /// 该行为什么不能改。None = 可以改。
    pub problem: Option<String>,
    pub changed: bool,
    pub checked: bool,
}

/// 一套改名规则（从弹窗状态收敛而来）。
#[derive(Clone)]
pub struct Rules {
    pub find: String,
    pub replace: String,
    pub prefix: String,
    pub suffix: String,
    pub clean: bool,
    /// Some = 模板模式：整个名字由模板生成
    pub template: Option<String>,
    pub numbering: bool,
    pub num_start: i64,
    pub num_digits: usize,
    pub num_sep: String,
}

/// 拆扩展名：最后一个「.」且不在开头才算（.gitignore 没有扩展名），
/// 与 store::unique_child_name 的约定一致。
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

fn padded(n: i64, digits: usize) -> String {
    format!("{:0width$}", n, width = digits)
}

/// 名字本身合法吗。手动改的行和规则算出来的行都过这一关。
fn validate_name(name: &str) -> Result<String, String> {
    let new = name.trim();
    if new.is_empty() {
        return Err("新名字是空的".into());
    }
    if new.contains('\\') || new.contains('/') {
        return Err("新名字不能包含 \\ 或 /".into());
    }
    if new == "." || new == ".." {
        return Err("新名字不能是 . 或 ..".into());
    }
    Ok(new.to_string())
}

/// 按规则算一个条目的新名字。Err(原因) 表示这一行不合法，预览里标红。
pub fn plan_name(rules: &Rules, old: &str, seq: i64) -> Result<String, String> {
    let (stem, ext) = split_ext(old);
    let new = if let Some(t) = &rules.template {
        if !t.contains("{n}") {
            return Err("模板里缺少 {n}，所有条目会改成同一个名字".into());
        }
        let stem = if rules.clean { clean_stem(stem) } else { stem.to_string() };
        let body = t.replace("{name}", &stem).replace("{n}", &padded(seq, rules.num_digits));
        // 模板里已经写了相同扩展名就不重复追加
        if !ext.is_empty() && body.to_lowercase().ends_with(&ext.to_lowercase()) {
            body
        } else {
            format!("{}{}", body, ext)
        }
    } else {
        // 查找替换作用于全名（含扩展名），与常见批量改名工具一致
        let mut s = old.to_string();
        if !rules.find.is_empty() {
            s = s.replace(&rules.find, &rules.replace);
        }
        let (st, ex) = split_ext(&s);
        let st = if rules.clean { clean_stem(st) } else { st.to_string() };
        let mut core = format!("{}{}", rules.prefix, st);
        core.push_str(&rules.suffix);
        if rules.numbering {
            // 主干为空时（整名都是乱码被清掉）不要留下开头的分隔符
            if !core.is_empty() {
                core.push_str(&rules.num_sep);
            }
            core.push_str(&padded(seq, rules.num_digits));
        }
        format!("{}{}", core, ex)
    };
    match validate_name(&new) {
        Ok(v) => Ok(v),
        Err(e) => {
            if new.trim().is_empty() {
                Err("新名字是空的：清理后没剩下内容，试试模板、前缀或序号".into())
            } else {
                Err(e)
            }
        }
    }
}

/// 清理「乱码长串」：把看起来是机器生成的名字段去掉，并把重复的连接符并成一个。
///
/// 规则克制、可预期：只动纯 ASCII 的段——
/// - 10 位以上纯数字（时间戳、长编号）；
/// - 12 位以上十六进制串（md5 / uuid 片段）；
/// - 20 位以上、数字占比 ≥ 25% 的字母数字混排（随机 id）。
///
/// 被去掉的段连同它左边的连接符（_ - 空格）一起删，右边保留，
/// 所以「微信截图_20240901123045_终稿」→「微信截图_终稿」；
/// 中文、普通单词、IMG_1234 这类短编号都不动。整名都是乱码时返回空串，
/// 交给模板/序号起名（此时不填规则会标红提醒）。
pub fn clean_stem(stem: &str) -> String {
    let joined: String = stem.chars().filter(|c| c.is_alphanumeric()).collect();
    if !joined.is_empty() && is_noise(&joined) {
        return String::new();
    }

    let chars: Vec<char> = stem.chars().collect();
    let mut keep = vec![true; chars.len()];
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_alphanumeric() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if is_noise(&word) {
                for slot in keep.iter_mut().take(i).skip(start) {
                    *slot = false;
                }
                // 吃掉左边紧挨着的连接符，别留下两个分隔符
                let mut k = start;
                while k > 0 && is_connector(chars[k - 1]) {
                    keep[k - 1] = false;
                    k -= 1;
                }
            }
        } else {
            i += 1;
        }
    }

    let mut out = String::new();
    let mut prev_sep = false;
    for (k, ch) in chars.iter().enumerate() {
        if !keep[k] {
            continue;
        }
        if ch.is_alphanumeric() {
            out.push(*ch);
            prev_sep = false;
        } else if is_connector(*ch) {
            if !prev_sep {
                out.push(*ch);
            }
            prev_sep = true;
        } else {
            out.push(*ch);
            prev_sep = true;
        }
    }
    out.trim_matches(is_connector).to_string()
}

fn is_connector(c: char) -> bool {
    matches!(c, '_' | '-' | ' ' | '\t' | '·' | '、')
}

fn is_noise(word: &str) -> bool {
    if !word.is_ascii() || word.len() < 10 {
        return false;
    }
    let digits = word.bytes().filter(|b| b.is_ascii_digit()).count();
    if digits == word.len() {
        return true; // 10 位以上纯数字
    }
    if word.bytes().all(|b| b.is_ascii_hexdigit()) {
        return word.len() >= 12; // md5 / uuid / 长十六进制
    }
    word.len() >= 20 && digits * 4 >= word.len()
}

impl App {
    /// 从文件列表工具栏进入：带上当前筛选命中的条目（没筛选就是整个文件夹）。
    pub fn open_rename_list(&mut self) {
        if !self.unlocked() || self.nav != Nav::Dir {
            return;
        }
        let filter = self.filter.to_lowercase();
        let items: Vec<RenameItem> = self
            .entries
            .iter()
            .filter(|e| filter.is_empty() || e.name.to_lowercase().contains(&filter))
            .map(|e| RenameItem { id: e.id.clone(), parent: e.parent.clone(), name: e.name.clone() })
            .collect();
        if items.is_empty() {
            self.notify("这里没有可改名的项");
            return;
        }
        self.open_rename(items);
    }

    /// 从检查器进入：只带选中的这一项，输入框自动聚焦，等价于「单个改名」。
    pub fn open_rename_one(&mut self, e: &crate::service::EntryView) {
        if e.deleted_at.is_some() {
            return;
        }
        let items = vec![RenameItem { id: e.id.clone(), parent: e.parent.clone(), name: e.name.clone() }];
        self.open_rename(items);
    }

    fn open_rename(&mut self, items: Vec<RenameItem>) {
        // 弹窗里全是系统输入法的输入框：隐私输入开着就先退出，
        // 否则 keep_ime_off 会把拼音摁成英文（与旧的改名框同一处理）。
        if self.privacy_on {
            self.exit_privacy_mode();
        }
        if let Some(h) = self.hwnd {
            crate::service::ensure_ime_available(h);
        }
        self.ctx.send_viewport_cmd(egui::ViewportCommand::IMEAllowed(true));

        // 查重需要每个涉及文件夹里的全部名字（不止弹窗里这几项）
        let mut parents: Vec<String> = items.iter().map(|i| i.parent.clone()).collect();
        parents.sort();
        parents.dedup();
        let mut siblings = Vec::new();
        for p in parents {
            if let Ok(list) = crate::service::list_dir(&self.state, &p) {
                siblings.extend(list.into_iter().map(|e| (p.clone(), e.name)));
            }
        }
        self.rename = Some(RenameState::open(items, siblings));
    }

    /// 应用：把预演通过的行交给 service 一次写盘。
    fn apply_rename(&mut self) {
        let Some(b) = self.rename.as_ref() else { return };
        let plan = b.plan();
        if plan.applicable == 0 || plan.problems > 0 {
            return;
        }
        let updates: Vec<(String, String)> = plan
            .rows
            .iter()
            .filter(|r| r.checked && r.problem.is_none() && r.changed)
            .map(|r| (b.items[r.idx].id.clone(), r.new.clone()))
            .collect();
        if updates.is_empty() {
            return;
        }
        let single = updates.len() == 1;
        let result = if single {
            crate::service::rename_entry(&self.state, &updates[0].0, &updates[0].1).map(|v| vec![v])
        } else {
            crate::service::batch_rename(&self.state, &updates).map(|rep| rep.entries)
        };
        match result {
            Ok(entries) => {
                // 页签和选中项里的名字要跟着改，否则页签栏一直显示旧名
                for v in &entries {
                    if let Some(s) = self.selected.as_mut() {
                        if s.id == v.id {
                            *s = v.clone();
                        }
                    }
                    for t in self.tabs.iter_mut() {
                        if t.entry.id == v.id {
                            t.entry.name = v.name.clone();
                            t.entry.modified_at = v.modified_at;
                        }
                    }
                }
                let msg = if single {
                    format!("已改名为「{}」", entries[0].name)
                } else {
                    format!("已重命名 {} 项", entries.len())
                };
                self.notify(msg);
                self.need_list = true;
                self.invalidate_duplicates();
                self.rename = None;
            }
            Err(e) => self.notify(format!("重命名失败：{e}")),
        }
    }

/// 居中弹窗：单个改名用紧凑表单；多项走批量面板（快捷规则 + 可编辑预览）。
    /// 每帧重算预览。
    pub fn show_rename_dialog(&mut self, ctx: &egui::Context) {
        if self.rename.is_none() {
            return;
        }
        if !self.unlocked() {
            self.rename = None;
            return;
        }

        let plan = self.rename.as_ref().unwrap().plan();
        let total = plan.rows.len();
        let single = total == 1;
        // 单个改名会自动聚焦输入框；焦点真正落下去的这一帧再确认一次输入法
        // 可用（打开弹窗时 hwnd 可能还没拿到），否则会出现「点开了却打不了字」。
        if self.rename.as_ref().is_some_and(|r| r.focus_row.is_some()) {
            if let Some(h) = self.hwnd {
                crate::service::ensure_ime_available(h);
            }
        }
        let list_h = (ctx
            .input(|i| i.raw.screen_rect.map(|r| r.height()).unwrap_or(800.0))
            * 0.30)
            .clamp(170.0, 320.0);

        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut apply = false;
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let typing = ctx.egui_wants_keyboard_input();
        // 全局 Enter：没有输入框占着键盘时才直接应用（编辑名字时由输入框自己处理）
        if enter && !typing && plan.applicable > 0 && plan.problems == 0 {
            apply = true;
        }
        // 遮罩（与确认弹窗一致）
        egui::Area::new(egui::Id::new("rename-mask"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::Pos2::ZERO)
            .show(ctx, |ui| {
                let screen = ctx.input(|i| i.raw.screen_rect).unwrap_or(egui::Rect::EVERYTHING);
                ui.painter().rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(27, 27, 25, 56));
            });

        egui::Area::new(egui::Id::new("rename-dialog"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let Some(b) = self.rename.as_mut() else { return };
                let dialog_w = if single { 440.0 } else { 760.0 };
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .corner_radius(CornerRadius::same(12))
                    .stroke(Stroke::new(1.0, theme::LINE))
                    .inner_margin(egui::Margin::same(18))
                    .show(ui, |ui| {
                        ui.set_width(dialog_w);

                        if single {
                            single_rename_ui(ui, b, &plan, &mut close, &mut apply);
                        } else {
                            batch_rename_ui(ui, b, &plan, total, list_h, &mut close, &mut apply);
                        }
                    });
            });

        if close {
            self.rename = None;
        }
        if apply && !close {
            self.apply_rename();
        }
    }
}

/// 单个条目改名的紧凑表单：大输入框 + 自动选中主干 + 常用小工具 + 回车确认。
fn single_rename_ui(
    ui: &mut egui::Ui,
    b: &mut RenameState,
    plan: &Plan,
    close: &mut bool,
    apply: &mut bool,
) {
    let row = &plan.rows[0];
    let old = row.old.clone();

    // ── 标题行 ──
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("重命名")
                .text_style(egui::TextStyle::Name("H2".into()))
                .color(theme::TEXT),
        );
        ui.label(
            egui::RichText::new("Enter 确认 · Esc 取消")
                .size(11.5)
                .color(theme::FAINT),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::icon_button(ui, Icon::X, "关闭（Esc）").clicked() {
                *close = true;
            }
        });
    });
    ui.add_space(2.0);

    // 原名称（长名截断，悬停看全名）
    ui.add(
        Label::new(egui::RichText::new(format!("当前名称：{old}")).size(12.0).color(theme::MUTED))
            .truncate(),
    )
    .on_hover_text(&old);

    ui.add_space(8.0);

    // ── 新名称输入框 ──
    let mut text = row.new.clone();
    let resp = ui.add(
        TextEdit::singleline(&mut text)
            .id_salt("rename-single-input")
            .font(egui::FontId::proportional(15.0))
            .margin(egui::Margin::symmetric(10, 8))
            .desired_width(f32::INFINITY)
            .hint_text("输入新名字"),
    );
    if resp.changed() {
        b.drafts[0] = Some(text);
    }
    if b.focus_row == Some(0) {
        resp.request_focus();
        b.focus_row = None;
        // 打开就选中「主干」而不是全选：直接打字只换名字，扩展名保留
        let stem_len = split_ext(&old).0.chars().count();
        if let Some(mut st) = egui::text_edit::TextEditState::load(ui.ctx(), resp.id) {
            let range = egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(stem_len),
            );
            st.cursor.set_char_range(Some(range));
            st.store(ui.ctx(), resp.id);
        }
    }
    // 在输入框里按 Enter：失焦并提交
    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        *apply = plan.applicable > 0 && plan.problems == 0;
    }

    // ── 校验提示 ──
    ui.add_space(4.0);
    if let Some(p) = &row.problem {
        ui.label(egui::RichText::new(p.as_str()).size(12.0).color(theme::DANGER));
    } else if row.changed {
        ui.label(
            egui::RichText::new(format!("{old}  →  {}", row.new))
                .size(11.5)
                .color(theme::ACCENT),
        );
    } else {
        ui.label(
            egui::RichText::new("名字还没改动")
                .size(11.5)
                .color(theme::FAINT),
        );
    }

    ui.add_space(6.0);

    // ── 常用小工具（点一下把结果填进输入框，仍可继续手改） ──
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("快捷").size(11.5).color(theme::FAINT));
        if ui
            .small_button("加日期前缀")
            .on_hover_text("在原名前加上今天的日期，例如 2026-12-19_原名")
            .clicked()
        {
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            b.drafts[0] = Some(format!("{today}_{old}"));
            b.focus_row = Some(0);
        }
        if b.drafts[0].is_some()
            && ui
                .small_button("填回原名")
                .on_hover_text("放弃手改，恢复成原来的名字")
                .clicked()
        {
            b.drafts[0] = None;
            b.focus_row = Some(0);
        }
    });

    ui.add_space(12.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if widgets::ghost_button(ui, "取消").clicked() {
            *close = true;
        }
        let enabled = plan.applicable > 0 && plan.problems == 0;
        let btn = egui::Button::new(
            egui::RichText::new(format!("应用（改名 {} 项）", plan.applicable)).color(theme::WHITE),
        )
        .fill(theme::ACCENT)
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, 34.0));
        if ui.add_enabled(enabled, btn).clicked() {
            *apply = true;
        }
    });
}

/// 批量重命名面板：快捷规则 + 规则区 + 可编辑预览 + 汇总。
fn batch_rename_ui(
    ui: &mut egui::Ui,
    b: &mut RenameState,
    plan: &Plan,
    total: usize,
    list_h: f32,
    close: &mut bool,
    apply: &mut bool,
) {
    // ── 标题行 ──
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("批量重命名")
                .text_style(egui::TextStyle::Name("H2".into()))
                .color(theme::TEXT),
        );
        ui.label(
            egui::RichText::new(format!(
                "{total} 项 · 已勾选 {} 项 · 将改名 {} 项",
                plan.checked_count, plan.applicable
            ))
            .size(11.5)
            .color(theme::FAINT),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::icon_button(ui, Icon::X, "关闭（Esc）").clicked() {
                *close = true;
            }
        });
    });
    ui.label(
        egui::RichText::new("每行都能单独改名字；下面的规则只填充没有手动改过的行。Enter 应用 · Esc 取消。")
            .size(11.5)
            .color(theme::FAINT),
    );

    ui.add_space(8.0);

    // ── 快捷规则 ──
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("快捷规则").size(11.5).color(theme::FAINT));
        if ui
            .small_button("按序号 001、002…")
            .on_hover_text("整批改成三位序号，扩展名保留")
            .clicked()
        {
            reset_rules(b);
            b.template_on = true;
            b.template = "{n}".into();
            b.num_digits = 3;
        }
        if ui
            .small_button("清理乱码长串")
            .on_hover_text("去掉时间戳 / md5 串 / 随机长 id，并合并重复分隔符")
            .clicked()
        {
            reset_rules(b);
            b.clean = true;
        }
        if ui
            .small_button(format!("加日期前缀 {today}_"))
            .on_hover_text("在扩展名前加今天的日期前缀")
            .clicked()
        {
            reset_rules(b);
            b.prefix = format!("{today}_");
        }
        if ui
            .small_button("清空全部规则")
            .on_hover_text("规则和手动改过的名字一起恢复成原样")
            .clicked()
        {
            reset_rules(b);
            for d in b.drafts.iter_mut() {
                *d = None;
            }
        }
    });

    ui.add_space(6.0);

    // ── 行筛选 + 勾选 ──
    ui.horizontal(|ui| {
        ui.add(
            TextEdit::singleline(&mut b.filter)
                .hint_text("筛选要改的行")
                .desired_width(180.0),
        );
        if ui.small_button("全选").clicked() {
            let f = b.filter.to_lowercase();
            for i in 0..b.items.len() {
                if f.is_empty() || b.items[i].name.to_lowercase().contains(&f) {
                    b.checked[i] = true;
                }
            }
        }
        if ui.small_button("全不选").clicked() {
            let f = b.filter.to_lowercase();
            for i in 0..b.items.len() {
                if f.is_empty() || b.items[i].name.to_lowercase().contains(&f) {
                    b.checked[i] = false;
                }
            }
        }
        if b.drafts.iter().any(|d| d.is_some())
            && ui
                .small_button("全部按规则重算")
                .on_hover_text("清掉所有手动改过的名字，让规则重新填充")
                .clicked()
        {
            for d in b.drafts.iter_mut() {
                *d = None;
            }
        }
    });

    ui.add_space(4.0);

    // ── 规则 ──
    egui::CollapsingHeader::new("批量规则（可选）")
        .default_open(true)
        .show(ui, |ui| {
            rules_ui(ui, b);
        });

    // ── 预览 ──
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("预览").size(11.5).color(theme::FAINT));
        ui.label(
            egui::RichText::new("点名字可以直接改；行尾「重置」恢复成规则算出的名字")
                .size(11.0)
                .color(theme::FAINT),
        );
    });
    egui::ScrollArea::vertical()
        .id_salt("rename-rows")
        .max_height(list_h)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let f = b.filter.to_lowercase();
            let mut any = false;
            for row in &plan.rows {
                if !f.is_empty() {
                    let new = row.new.to_lowercase();
                    if !row.old.to_lowercase().contains(&f) && !new.contains(&f) {
                        continue;
                    }
                }
                any = true;
                row_ui(ui, b, row, apply);
            }
            if !any {
                ui.label(
                    egui::RichText::new("没有匹配的行").size(12.5).color(theme::FAINT),
                );
            }
        });

    // ── 汇总 + 按钮 ──
    ui.add_space(8.0);
    if plan.problems > 0 {
        ui.label(
            egui::RichText::new(format!(
                "有 {} 行标红，处理好才能应用（整批要么全成、要么不动）",
                plan.problems
            ))
            .size(12.0)
            .color(theme::DANGER),
        );
    } else if plan.applicable == 0 {
        ui.label(
            egui::RichText::new("还没有要改的名字：勾选行后直接改，或点上面的快捷规则 / 展开规则")
                .size(12.0)
                .color(theme::FAINT),
        );
    }
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if widgets::ghost_button(ui, "取消").clicked() {
            *close = true;
        }
        let enabled = plan.applicable > 0 && plan.problems == 0;
        let btn = egui::Button::new(
            egui::RichText::new(format!("应用（改名 {} 项）", plan.applicable)).color(theme::WHITE),
        )
        .fill(theme::ACCENT)
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, 34.0));
        if ui.add_enabled(enabled, btn).clicked() {
            *apply = true;
        }
    });
}

/// 把规则清回默认（不动手动改过的 drafts）。
fn reset_rules(b: &mut RenameState) {
    b.find.clear();
    b.replace.clear();
    b.prefix.clear();
    b.suffix.clear();
    b.clean = false;
    b.numbering = false;
    b.num_start = 1;
    b.num_digits = 2;
    b.num_sep = "_".into();
    b.template_on = false;
    b.template = "{name}-{n}".into();
}

/// 规则区：查找替换、前后缀、序号、清理、模板。
fn rules_ui(ui: &mut egui::Ui, b: &mut RenameState) {
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("查找").size(12.5).color(theme::MUTED));
        ui.add(TextEdit::singleline(&mut b.find).desired_width(120.0).hint_text("要替换的内容"));
        ui.label(egui::RichText::new("替换为").size(12.5).color(theme::MUTED));
        ui.add(TextEdit::singleline(&mut b.replace).desired_width(120.0).hint_text("留空＝删掉这段"));
        ui.checkbox(&mut b.template_on, "模板模式");
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("前缀").size(12.5).color(theme::MUTED));
        ui.add(TextEdit::singleline(&mut b.prefix).desired_width(100.0));
        ui.label(egui::RichText::new("后缀").size(12.5).color(theme::MUTED));
        ui.add(
            TextEdit::singleline(&mut b.suffix)
                .desired_width(100.0)
                .hint_text("加在扩展名前"),
        );
        let can_number = !b.template_on;
        ui.add_enabled(can_number, egui::Checkbox::new(&mut b.numbering, "加序号"));
        if b.numbering && can_number {
            ui.label(egui::RichText::new("起始").size(12.5).color(theme::MUTED));
            ui.add(egui::DragValue::new(&mut b.num_start).range(0..=999_999));
            ui.label(egui::RichText::new("位数").size(12.5).color(theme::MUTED));
            ui.add(egui::DragValue::new(&mut b.num_digits).range(1..=6));
            ui.label(egui::RichText::new("分隔符").size(12.5).color(theme::MUTED));
            ui.add(TextEdit::singleline(&mut b.num_sep).desired_width(32.0));
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut b.clean, "清理乱码长串").on_hover_text(
            "去掉 10 位以上纯数字（时间戳）、12 位以上十六进制（md5/uuid 片段）、\n\
             20 位以上随机字母数字串；并合并重复的 _ - 空格。\n\
             中文、普通单词、IMG_1234 这类短编号不受影响。",
        );
        if !b.template_on
            && ui
                .small_button("按序号起名 001、002…")
                .on_hover_text("模板设为 {n}，用三位序号做整批名字；扩展名保留")
                .clicked()
        {
            b.template_on = true;
            b.template = "{n}".into();
            b.num_digits = 3;
        }
    });
    if b.template_on {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("模板").size(12.5).color(theme::MUTED));
            ui.add(TextEdit::singleline(&mut b.template).desired_width(240.0));
            ui.label(
                egui::RichText::new("{name}＝原名主干，{n}＝序号；扩展名自动保留")
                    .size(11.5)
                    .color(theme::FAINT),
            );
        });
        if !b.template.contains("{n}") {
            ui.label(
                egui::RichText::new("模板里要有 {n}，否则所有条目会改成同一个名字")
                    .size(11.5)
                    .color(theme::DANGER),
            );
        }
    }
}

/// 一行预览：勾选 + 旧名 + 可编辑的新名字（+ 恢复按钮 / 标红原因）。
fn row_ui(ui: &mut egui::Ui, b: &mut RenameState, row: &PlannedRow, apply: &mut bool) {
    let idx = row.idx;
    ui.horizontal(|ui| {
        let mut checked = b.checked[idx];
        if ui.checkbox(&mut checked, "").on_hover_text("参与这次改名").changed() {
            b.checked[idx] = checked;
        }
        // 固定 200px 的旧名列：左对齐，名字太长就截断，悬停看全名
        ui.allocate_ui_with_layout(
            Vec2::new(200.0, 20.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(200.0);
                ui.add(
                    Label::new(egui::RichText::new(row.old.as_str()).size(12.5).color(theme::MUTED))
                        .truncate(),
                )
                .on_hover_text(&row.old);
            },
        );

        if !b.checked[idx] {
            ui.label(egui::RichText::new("不参与").size(11.5).color(theme::FAINT));
            return;
        }

        ui.label(egui::RichText::new("→").size(12.0).color(theme::FAINT));
        let mut text = row.new.clone();
        let tint = if row.problem.is_some() {
            theme::DANGER
        } else if row.changed {
            theme::ACCENT_DARK
        } else {
            theme::MUTED
        };
        let resp = ui.add(
            TextEdit::singleline(&mut text)
                .desired_width(320.0)
                .text_color(tint)
                .hint_text("新名字"),
        );
        let chars = text.chars().count();
        if resp.changed() {
            b.drafts[idx] = Some(text);
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            *apply = true;
        }
        if b.focus_row == Some(idx) {
            resp.request_focus();
            b.focus_row = None;
            // 单个改名：打开就全选，直接输入即可整名替换
            if let Some(mut st) = egui::text_edit::TextEditState::load(ui.ctx(), resp.id) {
                let range = egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(chars),
                );
                st.cursor.set_char_range(Some(range));
                st.store(ui.ctx(), resp.id);
            }
        }
        if b.drafts[idx].is_some()
            && ui.small_button("重置").on_hover_text("按规则重算这一行").clicked()
        {
            b.drafts[idx] = None;
        }
    });
    if let Some(p) = &row.problem {
        ui.label(egui::RichText::new(p.as_str()).size(11.5).color(theme::DANGER));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_rules() -> Rules {
        Rules {
            find: String::new(),
            replace: String::new(),
            prefix: String::new(),
            suffix: String::new(),
            clean: false,
            template: None,
            numbering: false,
            num_start: 1,
            num_digits: 2,
            num_sep: "_".into(),
        }
    }

    fn st(names: &[&str]) -> RenameState {
        let items = names
            .iter()
            .map(|n| RenameItem { id: (*n).to_string(), parent: "root".into(), name: (*n).to_string() })
            .collect();
        let siblings = names.iter().map(|n| ("root".to_string(), (*n).to_string())).collect();
        RenameState::open(items, siblings)
    }

    #[test]
    fn find_replace_and_suffix_goes_before_ext() {
        let mut r = base_rules();
        r.find = "IMG".into();
        r.replace = "照片".into();
        r.suffix = "-备注".into();
        assert_eq!(plan_name(&r, "IMG_0001.jpg", 1).unwrap(), "照片_0001-备注.jpg");
        // 查找替换也作用于扩展名（与常见工具一致）
        let mut r2 = base_rules();
        r2.find = "txt".into();
        r2.replace = "md".into();
        assert_eq!(plan_name(&r2, "a.txt", 1).unwrap(), "a.md");
    }

    #[test]
    fn affixes_on_extensionless_names_and_hidden_files() {
        let mut r = base_rules();
        r.prefix = "2024-".into();
        r.suffix = "-月份".into();
        // 文件夹没有扩展名：前后缀直接拼接
        assert_eq!(plan_name(&r, "归档", 1).unwrap(), "2024-归档-月份");
        // 点在开头不是扩展名
        let mut r2 = base_rules();
        r2.numbering = true;
        assert_eq!(plan_name(&r2, ".gitignore", 1).unwrap(), ".gitignore_01");
    }

    #[test]
    fn numbering_pads_and_advances() {
        let mut r = base_rules();
        r.numbering = true;
        r.num_start = 7;
        r.num_digits = 3;
        r.num_sep = "-".into();
        assert_eq!(plan_name(&r, "a.jpg", 7).unwrap(), "a-007.jpg");
        assert_eq!(plan_name(&r, "归档", 8).unwrap(), "归档-008");
        // 序号超过位数就自然变长，不截断
        assert_eq!(plan_name(&r, "a.jpg", 1234).unwrap(), "a-1234.jpg");
    }

    #[test]
    fn template_mode_replaces_whole_name_keeps_ext() {
        let mut r = base_rules();
        r.template = Some("{name}-{n}".into());
        assert_eq!(plan_name(&r, "IMG_0001.jpg", 1).unwrap(), "IMG_0001-01.jpg");
        // 不含 {name}＝整批按序号重命名
        r.template = Some("旅行-{n}".into());
        r.num_digits = 3;
        assert_eq!(plan_name(&r, "a.jpg", 2).unwrap(), "旅行-002.jpg");
        // 模板里自带相同扩展名时不重复追加
        r.template = Some("{name}-{n}.jpg".into());
        r.num_digits = 2;
        assert_eq!(plan_name(&r, "a.jpg", 1).unwrap(), "a-01.jpg");
    }

    #[test]
    fn template_without_n_and_illegal_names_are_rejected() {
        let mut r = base_rules();
        r.template = Some("固定名字".into());
        assert!(plan_name(&r, "a.jpg", 1).is_err(), "模板缺 {{n}} 必须报错");
        // 替换结果为空
        let mut r2 = base_rules();
        r2.find = "a".into();
        r2.replace = "".into();
        assert!(plan_name(&r2, "a", 1).is_err());
        // 名字里带路径分隔符
        let mut r3 = base_rules();
        r3.find = "a".into();
        r3.replace = "b/c".into();
        assert!(plan_name(&r3, "a.txt", 1).is_err());
    }

    #[test]
    fn clean_strips_machine_noise_only() {
        // md5 前缀 + 中文：乱码段和它的左连接符一起删
        assert_eq!(clean_stem("f8d3a2b1c4e59670a8b9c0d1e2f3a4b5_报告"), "报告");
        // 时间戳夹在中间：保留下划线
        assert_eq!(clean_stem("微信截图_20240901123045_终稿"), "微信截图_终稿");
        // 短编号、日期、普通单词都不动
        assert_eq!(clean_stem("IMG_1234"), "IMG_1234");
        assert_eq!(clean_stem("2024-09-01"), "2024-09-01");
        assert_eq!(clean_stem("季度汇报(终稿)"), "季度汇报(终稿)");
        // 重复连接符并成一个
        assert_eq!(clean_stem("a__b--c"), "a_b-c");
        // 首尾连接符去掉
        assert_eq!(clean_stem("_a_b_"), "a_b");
        // 整名都是乱码：清空，交给序号/模板
        assert_eq!(clean_stem("3f2504e0-4f89-11d3-9a0c-0305e82c3301"), "");
        assert_eq!(clean_stem("20240901123045"), "");
        // 点开头的隐藏文件不能被吃掉名字
        assert_eq!(clean_stem(".gitignore"), ".gitignore");
    }

    #[test]
    fn clean_works_with_template_and_rules() {
        let mut r = base_rules();
        r.clean = true;
        r.template = Some("合同-{n}".into());
        r.num_digits = 2;
        assert_eq!(
            plan_name(&r, "d41d8cd98f00b204e9800998ecf8427e_扫描件.pdf", 1).unwrap(),
            "合同-01.pdf"
        );
        // 整名乱码 + 序号：扩展名保留，开头不留分隔符
        r.template = None;
        r.numbering = true;
        assert_eq!(plan_name(&r, "20240901123045.pdf", 1).unwrap(), "01.pdf");
    }

    #[test]
    fn plan_flags_collision_with_unchanged_sibling() {
        // b.txt 要改成 a.txt，而 a.txt 在同批里不变（名字被占着）→ 标红
        let mut s = st(&["a.txt", "b.txt"]);
        s.find = "b".into();
        s.replace = "a".into();
        let plan = s.plan();
        assert_eq!(plan.rows.len(), 2);
        assert!(plan.rows[0].problem.is_none() && !plan.rows[0].changed);
        assert!(plan.rows[1].problem.is_some());
        assert_eq!(plan.applicable, 0);
        assert_eq!(plan.problems, 1);
    }

    #[test]
    fn plan_respects_checked_rows_and_numbering_sequence() {
        let mut s = st(&["a.jpg", "b.png", "c.jpg"]);
        s.checked[1] = false;
        s.numbering = true;
        s.num_digits = 2;
        let plan = s.plan();
        // 未勾选的 b.png 不参与，序号按勾选顺序连续（插在扩展名前）
        assert_eq!(plan.applicable, 2);
        assert_eq!(plan.problems, 0);
        assert_eq!(plan.checked_count, 2);
        assert_eq!(plan.rows[0].new, "a_01.jpg");
        assert_eq!(plan.rows[1].new, "");
        assert_eq!(plan.rows[2].new, "c_02.jpg");
    }

    #[test]
    fn plan_manual_draft_overrides_rules() {
        let mut s = st(&["a.txt", "b.txt"]);
        s.find = "a".into();
        s.replace = "x".into();
        s.drafts[0] = Some("手写.txt".into());
        let plan = s.plan();
        assert_eq!(plan.rows[0].new, "手写.txt");
        assert_eq!(plan.rows[1].new, "b.txt"); // 没命中查找，名字不变
        assert_eq!(plan.applicable, 1);
    }

    #[test]
    fn plan_checks_collisions_per_folder() {
        // 两个不同文件夹里改成同一个名字是合法的；同一文件夹里就不行
        let items = vec![
            RenameItem { id: "1".into(), parent: "p1".into(), name: "a.txt".into() },
            RenameItem { id: "2".into(), parent: "p2".into(), name: "b.txt".into() },
        ];
        let siblings = vec![
            ("p1".to_string(), "a.txt".to_string()),
            ("p2".to_string(), "b.txt".to_string()),
        ];
        let mut s = RenameState::open(items, siblings);
        s.drafts[0] = Some("同名.txt".into());
        s.drafts[1] = Some("同名.txt".into());
        assert_eq!(s.plan().problems, 0);
        assert_eq!(s.plan().applicable, 2);

        // 同一文件夹里两行撞名：后一行标红
        let mut s2 = st(&["a.txt", "b.txt"]);
        s2.drafts[0] = Some("同名.txt".into());
        s2.drafts[1] = Some("同名.txt".into());
        let plan = s2.plan();
        assert_eq!(plan.problems, 1);
        assert_eq!(plan.applicable, 1);
    }

    #[test]
    fn plan_no_change_means_nothing_applicable() {
        let s = st(&["a.txt", "b.txt"]);
        let plan = s.plan();
        assert_eq!(plan.applicable, 0);
        assert_eq!(plan.problems, 0);
        assert!(plan.rows.iter().all(|r| !r.changed));
    }
}
