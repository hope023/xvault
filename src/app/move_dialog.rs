//! 「移动到…」：从全库文件夹树里挑一个目标，把选中的文件/文件夹挪过去。
//!
//! 交互重做（0.2）：
//! - 真正的树形目录：可展开 / 收起，只显示当前关心的层级，不再一屏平铺整棵树；
//! - 筛选即全局搜索：输入关键字后平铺显示匹配的完整路径；
//! - 弹窗里直接「新建文件夹」：建在当前选中的目标里，建完自动选中它；
//! - 双击文件夹 = 立即移入；Enter 确认、Esc 取消；
//! - 支持一次移动多项（`open_move_dialog_many`），规则仍由服务层把关。
//!
//! 这里只负责挑目标；真正的移动走 `service::move_entry` / `service::move_entries`——
//! 重名、移进自己子目录这些规则由服务层把关，失败原因留在弹窗里，不关窗。

use std::collections::{HashMap, HashSet};

use eframe::egui::{self, Align, Align2, CornerRadius, Layout, Stroke, TextEdit, Vec2};

use super::theme;
use super::widgets::{self, Icon};
use super::App;
use crate::service::{EntryView, FolderView};

/// 树里的一行：`flat=true` 表示筛选结果列表（平铺显示完整路径）。
struct TreeRow {
    idx: usize,
    flat: bool,
}

pub struct MoveDialog {
    pub ids: Vec<String>,
    pub names: Vec<String>,
    /// 单条时是它当前所在文件夹：列表里标出来，且不能选（选它等于原地不动）
    pub current_parent: Option<String>,
    /// 全库文件夹快照（DFS 顺序，根 `root` 排第一）
    pub folders: Vec<FolderView>,
    /// 不能当目标的文件夹：自己 + 自己的子孙（文件夹不能移进自己里面）
    pub blocked: HashSet<String>,
    pub target: Option<String>,
    /// 展开着的文件夹 id
    pub expanded: HashSet<String>,
    pub filter: String,
    /// 正在新建文件夹：`new_in` 是父文件夹 id
    pub creating: bool,
    pub new_in: String,
    pub new_name: String,
    pub new_error: Option<String>,
    pub focus_new: bool,
    pub error: Option<String>,
}

impl MoveDialog {
    /// 单个条目：保留原有构造签名（kittest 与旧入口都用它）。
    pub fn new(e: &EntryView, folders: Vec<FolderView>) -> Self {
        let mut blocked = HashSet::new();
        if e.kind == "dir" {
            blocked.insert(e.id.clone());
            // 父 id 就在快照里，一路往下收自己的子孙即可，不用再回服务层
            let mut frontier = vec![e.id.clone()];
            while let Some(cur) = frontier.pop() {
                for f in &folders {
                    if f.parent == cur && blocked.insert(f.id.clone()) {
                        frontier.push(f.id.clone());
                    }
                }
            }
        }
        let mut expanded = HashSet::new();
        expanded.insert("root".to_string());
        // 把「当前所在」的祖先链展开，打开弹窗就能看到自己站在哪
        let mut cur = e.parent.clone();
        let mut guard = 0;
        while guard < 64 {
            guard += 1;
            expanded.insert(cur.clone());
            match folders.iter().find(|f| f.id == cur) {
                Some(f) if !f.parent.is_empty() => cur = f.parent.clone(),
                _ => break,
            }
        }
        Self {
            ids: vec![e.id.clone()],
            names: vec![e.name.clone()],
            current_parent: Some(e.parent.clone()),
            folders,
            blocked,
            target: None,
            expanded,
            filter: String::new(),
            creating: false,
            new_in: "root".into(),
            new_name: String::new(),
            new_error: None,
            focus_new: false,
            error: None,
        }
    }

    /// 多个条目：阻止目标 = 所有文件夹自身及子孙的并集。
    pub fn new_many(entries: &[EntryView], folders: Vec<FolderView>) -> Self {
        let mut blocked = HashSet::new();
        for e in entries.iter().filter(|e| e.kind == "dir") {
            if blocked.insert(e.id.clone()) {
                let mut frontier = vec![e.id.clone()];
                while let Some(cur) = frontier.pop() {
                    for f in &folders {
                        if f.parent == cur && blocked.insert(f.id.clone()) {
                            frontier.push(f.id.clone());
                        }
                    }
                }
            }
        }
        let mut expanded = HashSet::new();
        expanded.insert("root".to_string());
        Self {
            ids: entries.iter().map(|e| e.id.clone()).collect(),
            names: entries.iter().map(|e| e.name.clone()).collect(),
            current_parent: None,
            folders,
            blocked,
            target: None,
            expanded,
            filter: String::new(),
            creating: false,
            new_in: "root".into(),
            new_name: String::new(),
            new_error: None,
            focus_new: false,
            error: None,
        }
    }

    #[allow(dead_code)]
    pub fn count(&self) -> usize {
        self.ids.len()
    }

    /// 标题旁的对象说明：「文件名」或「3 个项目」。
    pub fn subject(&self) -> String {
        if self.ids.len() == 1 {
            format!("「{}」", self.names.first().cloned().unwrap_or_default())
        } else {
            format!("{} 个项目", self.ids.len())
        }
    }

    pub fn path_of(&self, id: &str) -> String {
        self.folders
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.path.clone())
            .unwrap_or_else(|| "全部文件".into())
    }

    /// 这个文件夹现在能不能当目标。
    pub fn selectable(&self, id: &str) -> bool {
        if self.blocked.contains(id) {
            return false;
        }
        if self.current_parent.as_deref() == Some(id) {
            return false;
        }
        true
    }

    fn children(&self) -> HashMap<String, Vec<usize>> {
        let mut map: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, f) in self.folders.iter().enumerate() {
            map.entry(f.parent.clone()).or_default().push(i);
        }
        map
    }

    /// 当前应该画出来的行（树形按展开状态；筛选时平铺匹配项）。
    fn visible_rows(&self) -> Vec<TreeRow> {
        let needle = self.filter.trim().to_lowercase();
        if !needle.is_empty() {
            return self
                .folders
                .iter()
                .enumerate()
                .filter(|(_, f)| f.path.to_lowercase().contains(&needle))
                .map(|(idx, _)| TreeRow { idx, flat: true })
                .collect();
        }
        let kids = self.children();
        let mut out = Vec::new();
        // DFS：先根，再按展开状态递归
        let mut stack: Vec<usize> = vec![0];
        while let Some(idx) = stack.pop() {
            out.push(TreeRow { idx, flat: false });
            let id = self.folders[idx].id.as_str();
            if self.expanded.contains(id) {
                if let Some(list) = kids.get(id) {
                    for &c in list.iter().rev() {
                        stack.push(c);
                    }
                }
            }
        }
        out
    }
}

impl App {
    /// 打开「移动到…」：一次性取文件夹树快照，移动过程中列表不受别的操作影响。
    pub fn open_move_dialog(&mut self, e: &EntryView) {
        if e.deleted_at.is_some() {
            return;
        }
        match crate::service::list_folder_tree(&self.state) {
            Ok(folders) => {
                self.moving = Some(MoveDialog::new(e, folders));
            }
            Err(err) => self.notify(format!("读取文件夹失败：{err}")),
        }
    }

    /// 批量移动入口：菜单/多选里调用；只有一个条目时自动退化成单条弹窗。
    /// 目前界面还没有多选，留给后续多选列表直接复用；逻辑与单条共用同一套校验。
    #[allow(dead_code)]
    pub fn open_move_dialog_many(&mut self, entries: &[EntryView]) {
        let live: Vec<EntryView> = entries
            .iter()
            .filter(|e| e.deleted_at.is_none())
            .cloned()
            .collect();
        if live.is_empty() {
            return;
        }
        if live.len() == 1 {
            self.open_move_dialog(&live[0]);
            return;
        }
        match crate::service::list_folder_tree(&self.state) {
            Ok(folders) => self.moving = Some(MoveDialog::new_many(&live, folders)),
            Err(err) => self.notify(format!("读取文件夹失败：{err}")),
        }
    }

    /// 确认移动。成功才关弹窗；失败把原因留在里面，方便换个目标再试。
    fn apply_move_dialog(&mut self) {
        let Some(d) = self.moving.as_ref() else { return };
        let Some(target) = d.target.clone() else { return };
        if !d.selectable(&target) {
            return;
        }
        let label = d.path_of(&target);
        let ids = d.ids.clone();
        let names = d.names.clone();
        let result = if ids.len() == 1 {
            crate::service::move_entry(&self.state, &ids[0], &target).map(|v| vec![v])
        } else {
            crate::service::move_entries(&self.state, &ids, &target)
        };
        match result {
            Ok(views) => {
                let msg = if names.len() == 1 {
                    format!("已把「{}」移动到「{label}」", names[0])
                } else {
                    format!("已移动 {} 项到「{label}」", views.len())
                };
                self.notify(msg);
                if let Some(v) = views.first() {
                    if self.selected.as_ref().is_some_and(|s| s.id == v.id) {
                        self.selected = Some(v.clone());
                    }
                }
                for v in &views {
                    for t in self.tabs.iter_mut() {
                        if t.entry.id == v.id {
                            t.entry.parent = v.parent.clone();
                        }
                    }
                }
                self.moving = None;
                self.need_list = true;
                // 位置变了，「在哪里」的提示要重算
                self.invalidate_duplicates();
            }
            Err(e) => {
                if let Some(d) = self.moving.as_mut() {
                    d.error = Some(format!("{e}"));
                }
            }
        }
    }

    /// 弹窗里新建文件夹：成功后刷新快照、展开父目录并自动选中新文件夹。
    fn apply_new_folder_in_dialog(&mut self, parent: String, raw_name: String) {
        let name = raw_name.trim().to_string();
        if name.is_empty() {
            if let Some(d) = self.moving.as_mut() {
                d.new_error = Some("请输入文件夹名字".into());
                d.focus_new = true;
            }
            return;
        }
        if name.contains('\\') || name.contains('/') {
            if let Some(d) = self.moving.as_mut() {
                d.new_error = Some("文件夹名字不能包含 \\ 或 /".into());
            }
            return;
        }
        match crate::service::create_folder(&self.state, &parent, &name) {
            Ok(created) => {
                let snapshot = crate::service::list_folder_tree(&self.state).ok();
                self.need_list = true;
                if let Some(d) = self.moving.as_mut() {
                    if let Some(folders) = snapshot {
                        d.folders = folders;
                    }
                    d.expanded.insert("root".into());
                    d.expanded.insert(parent.clone());
                    d.expanded.insert(created.id.clone());
                    d.target = Some(created.id.clone());
                    d.creating = false;
                    d.new_name.clear();
                    d.new_error = None;
                    d.error = None;
                    d.new_in = created.id.clone();
                }
                self.notify(format!("已新建文件夹「{}」", created.name));
            }
            Err(e) => {
                if let Some(d) = self.moving.as_mut() {
                    d.new_error = Some(format!("新建失败：{e}"));
                    d.focus_new = true;
                }
            }
        }
    }

    pub fn show_move_dialog(&mut self, ctx: &egui::Context) {
        if self.moving.is_none() {
            return;
        }
        if !self.unlocked() {
            self.moving = None;
            return;
        }

        let mut close = false;
        let mut apply = false;
        let mut create_req: Option<(String, String)> = None;
        let mut toggle_expand: Option<String> = None;
        let mut start_create = false;

        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let typing = ctx.egui_wants_keyboard_input();

        // 遮罩（与确认弹窗、批量重命名一致）
        egui::Area::new(egui::Id::new("move-dialog-mask"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::Pos2::ZERO)
            .show(ctx, |ui| {
                let screen = ctx.input(|i| i.raw.screen_rect).unwrap_or(egui::Rect::EVERYTHING);
                ui.painter().rect_filled(
                    screen,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(27, 27, 25, 56),
                );
            });

        egui::Area::new(egui::Id::new("move-dialog"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let Some(d) = self.moving.as_mut() else { return };
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .corner_radius(CornerRadius::same(12))
                    .stroke(Stroke::new(1.0, theme::LINE))
                    .inner_margin(egui::Margin::same(18))
                    .show(ui, |ui| {
                        ui.set_width(560.0);

                        // ── 标题 ──
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("移动到…")
                                    .text_style(egui::TextStyle::Name("H2".into()))
                                    .color(theme::TEXT),
                            );
                            ui.label(
                                egui::RichText::new(d.subject())
                                    .size(12.5)
                                    .color(theme::MUTED),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::icon_button(ui, Icon::X, "关闭（Esc）").clicked() {
                                    close = true;
                                }
                            });
                        });
                        ui.label(
                            egui::RichText::new("单击选中目标 · 双击文件夹直接移入 · Enter 确认 · Esc 取消")
                                .size(11.5)
                                .color(theme::FAINT),
                        );

                        ui.add_space(10.0);

                        // ── 工具行：筛选 + 新建文件夹 ──
                        ui.horizontal(|ui| {
                            let new_w = 104.0;
                            let filter_w = (ui.available_width() - new_w - 8.0).max(160.0);
                            ui.add(
                                TextEdit::singleline(&mut d.filter)
                                    .hint_text("筛选文件夹（支持路径片段）")
                                    .desired_width(filter_w),
                            );
                            let btn = ui.add_sized(
                                Vec2::new(new_w, 28.0),
                                egui::Button::new(
                                    egui::RichText::new("＋ 新建文件夹").size(12.0),
                                )
                                .fill(theme::PANEL)
                                .stroke(Stroke::new(1.0, theme::LINE_STRONG))
                                .corner_radius(CornerRadius::same(7)),
                            );
                            if btn
                                .on_hover_text("在当前选中的目标里新建一个文件夹，并把它设为移动目标")
                                .clicked()
                            {
                                start_create = true;
                            }
                        });

                        // ── 新建文件夹的内联输入条 ──
                        if d.creating {
                            ui.add_space(6.0);
                            let new_parent = d.new_in.clone();
                            let parent_label = d.path_of(&new_parent);
                            let mut cancel_new = false;
                            egui::Frame::new()
                                .fill(theme::ROW)
                                .stroke(Stroke::new(1.0, theme::ACCENT_LINE))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(format!("在「{parent_label}」里新建："))
                                                .size(12.0)
                                                .color(theme::MUTED),
                                        );
                                        let resp = ui.add(
                                            TextEdit::singleline(&mut d.new_name)
                                                .hint_text("文件夹名字")
                                                .desired_width(190.0),
                                        );
                                        if d.focus_new {
                                            resp.request_focus();
                                            d.focus_new = false;
                                        }
                                        let enter_new = resp.lost_focus()
                                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                        let create_clicked =
                                            widgets::primary_small(ui, "创建").clicked();
                                        if create_clicked || enter_new {
                                            create_req =
                                                Some((new_parent.clone(), d.new_name.clone()));
                                        }
                                        if ui.button("取消").clicked() {
                                            cancel_new = true;
                                        }
                                    });
                                    if let Some(err) = &d.new_error {
                                        ui.label(
                                            egui::RichText::new(err.as_str())
                                                .size(11.5)
                                                .color(theme::DANGER),
                                        );
                                    }
                                });
                            if cancel_new {
                                d.creating = false;
                                d.new_name.clear();
                                d.new_error = None;
                            }
                        }

                        ui.add_space(8.0);

                        // ── 文件夹树 ──
                        let rows = d.visible_rows();
                        let kids_map = d.children();
                        egui::Frame::new()
                            .fill(theme::ROW)
                            .stroke(Stroke::new(1.0, theme::LINE))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(egui::Margin::same(4))
                            .show(ui, |ui| {
                                // 固定最小高度：展开/收起或筛选结果多少变化时弹窗不跳
                                ui.set_min_height(200.0);
                                egui::ScrollArea::vertical()
                                    .id_salt("move-tree")
                                    .max_height(340.0)
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                        for row in &rows {
                                            let f = d.folders[row.idx].clone();
                                            let disabled = !d.selectable(&f.id);
                                            let selected = d.target.as_deref() == Some(f.id.as_str());
                                            let has_kids = kids_map
                                                .get(f.id.as_str())
                                                .is_some_and(|k| !k.is_empty());
                                            let expanded = d.expanded.contains(&f.id);
                                            let indent =
                                                if row.flat { 0.0 } else { f.depth as f32 * 18.0 };

                                            let (rect, resp) = ui.allocate_exact_size(
                                                Vec2::new(ui.available_width(), 30.0),
                                                egui::Sense::click(),
                                            );
                                            resp.widget_info(|| {
                                                egui::WidgetInfo::selected(
                                                    egui::Role::Button,
                                                    true,
                                                    selected,
                                                    f.name.clone(),
                                                )
                                            });

                                            if selected {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(7),
                                                    theme::ACCENT_SOFT,
                                                );
                                            } else if resp.hovered() && !disabled {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(7),
                                                    theme::HOVER,
                                                );
                                            }

                                            let row_hover = resp.hovered();
                                            // 展开/收起箭头（在行最左侧的独立点击区）
                                            let mut chev_resp = None;
                                            if !row.flat && has_kids {
                                                let chev_rect = egui::Rect::from_center_size(
                                                    egui::pos2(
                                                        rect.left() + indent + 14.0,
                                                        rect.center().y,
                                                    ),
                                                    Vec2::splat(22.0),
                                                );
                                                let cr = ui
                                                    .interact(
                                                        chev_rect,
                                                        ui.id().with(("mv-chev", f.id.as_str())),
                                                        egui::Sense::click(),
                                                    )
                                                    .on_hover_text(if expanded {
                                                        "收起"
                                                    } else {
                                                        "展开子文件夹"
                                                    });
                                                widgets::icon(
                                                    ui.painter(),
                                                    chev_rect.center(),
                                                    if expanded {
                                                        Icon::ChevronDown
                                                    } else {
                                                        Icon::ChevronRight
                                                    },
                                                    theme::MUTED,
                                                    13.0,
                                                );
                                                chev_resp = Some(cr);
                                            }

                                            // 文件夹图标
                                            let icon_x = rect.left() + indent + 32.0;
                                            let (bg, fg) = theme::tint("dir");
                                            let icon_rect = egui::Rect::from_center_size(
                                                egui::pos2(icon_x, rect.center().y),
                                                Vec2::splat(22.0),
                                            );
                                            if disabled {
                                                ui.painter().rect_filled(
                                                    icon_rect,
                                                    CornerRadius::same(6),
                                                    theme::LINE,
                                                );
                                                widgets::icon(
                                                    ui.painter(),
                                                    icon_rect.center(),
                                                    Icon::Folder,
                                                    theme::FAINT,
                                                    14.0,
                                                );
                                            } else {
                                                ui.painter().rect_filled(
                                                    icon_rect,
                                                    CornerRadius::same(6),
                                                    bg,
                                                );
                                                widgets::icon(
                                                    ui.painter(),
                                                    icon_rect.center(),
                                                    Icon::Folder,
                                                    fg,
                                                    14.0,
                                                );
                                            }

                                            // 名字（筛选平铺模式显示完整路径）
                                            let label = if row.flat {
                                                f.path.as_str()
                                            } else {
                                                f.name.as_str()
                                            };
                                            let text_color = if disabled {
                                                theme::FAINT
                                            } else if selected {
                                                theme::ACCENT
                                            } else if f.depth == 0 && !row.flat {
                                                theme::TEXT
                                            } else {
                                                theme::TEXT
                                            };
                                            let mut font = egui::FontId::proportional(13.0);
                                            if selected || (f.depth == 0 && !row.flat) {
                                                font.size = 13.0;
                                            }
                                            let text_pos = egui::pos2(icon_x + 18.0, rect.center().y);
                                            let clip = ui.painter().with_clip_rect(egui::Rect::from_min_max(
                                                rect.min,
                                                egui::pos2(rect.right() - 96.0, rect.bottom()),
                                            ));
                                            clip.text(
                                                text_pos,
                                                Align2::LEFT_CENTER,
                                                label,
                                                font,
                                                text_color,
                                            );

                                            // 右侧状态
                                            if selected {
                                                widgets::icon(
                                                    ui.painter(),
                                                    egui::pos2(rect.right() - 18.0, rect.center().y),
                                                    Icon::Check,
                                                    theme::ACCENT,
                                                    14.0,
                                                );
                                            } else if d.current_parent.as_deref()
                                                == Some(f.id.as_str())
                                            {
                                                ui.painter().text(
                                                    egui::pos2(
                                                        rect.right() - 12.0,
                                                        rect.center().y,
                                                    ),
                                                    Align2::RIGHT_CENTER,
                                                    "当前所在",
                                                    egui::FontId::proportional(11.0),
                                                    theme::FAINT,
                                                );
                                            } else if d.blocked.contains(&f.id) {
                                                ui.painter().text(
                                                    egui::pos2(
                                                        rect.right() - 12.0,
                                                        rect.center().y,
                                                    ),
                                                    Align2::RIGHT_CENTER,
                                                    "自己的子目录",
                                                    egui::FontId::proportional(11.0),
                                                    theme::FAINT,
                                                );
                                            } else if !row.flat && has_kids && !expanded {
                                                let n = kids_map
                                                    .get(f.id.as_str())
                                                    .map(|k| k.len())
                                                    .unwrap_or(0);
                                                ui.painter().text(
                                                    egui::pos2(
                                                        rect.right() - 12.0,
                                                        rect.center().y,
                                                    ),
                                                    Align2::RIGHT_CENTER,
                                                    format!("{n} 个子文件夹"),
                                                    egui::FontId::proportional(11.0),
                                                    theme::FAINT,
                                                );
                                            }
                                            let _ = row_hover;

                                            // 交互：先看箭头，再看整行
                                            let chev_clicked =
                                                chev_resp.map(|r| r.clicked()).unwrap_or(false);
                                            if chev_clicked {
                                                toggle_expand = Some(f.id.clone());
                                            } else if resp.double_clicked() && !disabled {
                                                // 双击文件夹：选中它并直接移入
                                                d.target = Some(f.id.clone());
                                                d.error = None;
                                                apply = true;
                                            } else if resp.clicked() && !disabled {
                                                d.target = Some(f.id.clone());
                                                d.error = None;
                                            }
                                        }

                                        if rows.is_empty() {
                                            ui.add_space(12.0);
                                            ui.vertical_centered(|ui| {
                                                ui.label(
                                                    egui::RichText::new("没有匹配的文件夹")
                                                        .size(12.0)
                                                        .color(theme::FAINT),
                                                );
                                            });
                                            ui.add_space(12.0);
                                        }
                                    });
                            });

                        if let Some(err) = &d.error {
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(err.as_str())
                                    .size(12.0)
                                    .color(theme::DANGER),
                            );
                        }

                        ui.add_space(10.0);

                        // ── 底栏：左「目标路径」、右「取消 / 移动到这里」 ──
                        let chosen = d.target.as_deref().map(|t| d.path_of(t));
                        ui.horizontal(|ui| {
                            let btn_w = 190.0;
                            let info_w = (ui.available_width() - btn_w).max(80.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(info_w, 34.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_max_width(info_w);
                                    match &chosen {
                                        Some(p) => {
                                            ui.label(
                                                egui::RichText::new("目标")
                                                    .size(11.5)
                                                    .color(theme::FAINT),
                                            );
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(p)
                                                        .size(11.5)
                                                        .color(theme::MUTED),
                                                )
                                                .truncate(),
                                            );
                                        }
                                        None => {
                                            ui.label(
                                                egui::RichText::new("还没有选择目标文件夹")
                                                    .size(11.5)
                                                    .color(theme::FAINT),
                                            );
                                        }
                                    }
                                },
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::ghost_button(ui, "取消").clicked() {
                                    close = true;
                                }
                                let enabled = chosen.is_some()
                                    && d.target.as_deref().is_some_and(|t| d.selectable(t));
                                let btn = egui::Button::new(
                                    egui::RichText::new("移动到这里").color(theme::WHITE),
                                )
                                .fill(theme::ACCENT)
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(0.0, 34.0));
                                if ui.add_enabled(enabled, btn).clicked() {
                                    apply = true;
                                }
                            });
                        });
                    });
            });

        if let Some(id) = toggle_expand {
            if let Some(d) = self.moving.as_mut() {
                if !d.expanded.remove(&id) {
                    d.expanded.insert(id);
                }
            }
        }
        if start_create {
            if let Some(d) = self.moving.as_mut() {
                d.new_in = d
                    .target
                    .clone()
                    .filter(|t| d.selectable(t))
                    .unwrap_or_else(|| "root".into());
                d.creating = true;
                d.new_name.clear();
                d.new_error = None;
                d.focus_new = true;
            }
        }
        if let Some((parent, name)) = create_req {
            self.apply_new_folder_in_dialog(parent, name);
        }
        if esc {
            // 正在输入新文件夹名时，Esc 先取消新建，不关整个弹窗
            let creating = self.moving.as_ref().is_some_and(|d| d.creating);
            if creating {
                if let Some(d) = self.moving.as_mut() {
                    d.creating = false;
                    d.new_name.clear();
                    d.new_error = None;
                }
            } else {
                close = true;
            }
        }
        if enter && !typing && !apply {
            let ready = self
                .moving
                .as_ref()
                .is_some_and(|d| d.target.as_deref().is_some_and(|t| d.selectable(t)));
            if ready && !self.moving.as_ref().is_some_and(|d| d.creating) {
                apply = true;
            }
        }
        if close {
            self.moving = None;
        }
        if apply && !close {
            self.apply_move_dialog();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: &str, parent: &str, name: &str, path: &str, depth: usize) -> FolderView {
        FolderView {
            id: id.into(),
            name: name.into(),
            parent: parent.into(),
            path: path.into(),
            depth,
        }
    }

    fn entry(id: &str, parent: &str, name: &str, kind: &str) -> EntryView {
        EntryView {
            id: id.into(),
            parent: parent.into(),
            name: name.into(),
            kind: kind.into(),
            mime: String::new(),
            size: 0,
            created_at: 0,
            modified_at: 0,
            version_count: 1,
            deleted_at: None,
            preview: String::new(),
        }
    }

    /// root
    /// ├─ a 资料
    /// │  └─ a1 2024
    /// │     └─ a11 一月
    /// └─ b 收件箱
    fn tree() -> Vec<FolderView> {
        vec![
            folder("root", "", "全部文件", "全部文件", 0),
            folder("a", "root", "资料", "全部文件 / 资料", 1),
            folder("a1", "a", "2024", "全部文件 / 资料 / 2024", 2),
            folder("a11", "a1", "一月", "全部文件 / 资料 / 2024 / 一月", 3),
            folder("b", "root", "收件箱", "全部文件 / 收件箱", 1),
        ]
    }

    fn visible_ids(d: &MoveDialog) -> Vec<String> {
        d.visible_rows()
            .iter()
            .map(|r| d.folders[r.idx].id.clone())
            .collect()
    }

    #[test]
    fn tree_starts_collapsed_except_root() {
        let d = MoveDialog::new(&entry("f", "root", "a.txt", "file"), tree());
        assert_eq!(visible_ids(&d), vec!["root", "a", "b"], "根默认展开，子层收起");
    }

    #[test]
    fn expanding_a_folder_reveals_children() {
        let mut d = MoveDialog::new(&entry("f", "root", "a.txt", "file"), tree());
        d.expanded.insert("a".into());
        assert_eq!(visible_ids(&d), vec!["root", "a", "a1", "b"]);
        d.expanded.insert("a1".into());
        assert_eq!(visible_ids(&d), vec!["root", "a", "a1", "a11", "b"]);
        d.expanded.remove("a");
        assert_eq!(visible_ids(&d), vec!["root", "a", "b"], "收起父目录时子孙一并藏起来");
    }

    #[test]
    fn current_parent_chain_is_expanded_on_open() {
        // 文件在「资料/2024/一月」里：打开弹窗应该能看到自己站在哪
        let d = MoveDialog::new(&entry("f", "a11", "a.txt", "file"), tree());
        assert!(d.expanded.contains("root") && d.expanded.contains("a") && d.expanded.contains("a1"));
        assert_eq!(visible_ids(&d), vec!["root", "a", "a1", "a11", "b"]);
        assert!(!d.selectable("a11"), "当前所在不能被选为目标（选它等于原地不动）");
        assert!(d.selectable("b"));
    }

    #[test]
    fn folder_cannot_move_into_itself_or_its_descendants() {
        let d = MoveDialog::new(&entry("a", "root", "资料", "dir"), tree());
        assert!(!d.selectable("a"), "不能移进自己");
        assert!(!d.selectable("a1") && !d.selectable("a11"), "不能移进自己的子目录");
        assert!(d.selectable("b"), "别的分支可以");
    }

    #[test]
    fn batch_blocks_union_of_all_selected_subtrees() {
        let d = MoveDialog::new_many(
            &[
                entry("a", "root", "资料", "dir"),
                entry("b", "root", "收件箱", "dir"),
            ],
            tree(),
        );
        assert_eq!(d.count(), 2);
        assert!(d.subject().contains("2 个项目"));
        assert!(!d.selectable("a") && !d.selectable("a11") && !d.selectable("b"));
        assert!(d.selectable("root"), "批量移动不标记当前目录，根可以当目标");
        assert!(d.current_parent.is_none());
    }

    #[test]
    fn filter_flattens_to_matching_full_paths() {
        let mut d = MoveDialog::new(&entry("f", "root", "a.txt", "file"), tree());
        d.filter = "2024".into();
        let rows = d.visible_rows();
        let ids: Vec<&str> = rows.iter().map(|r| d.folders[r.idx].id.as_str()).collect();
        assert_eq!(ids, vec!["a1", "a11"], "按路径片段匹配，父路径含关键字也命中");
        assert!(rows.iter().all(|r| r.flat), "筛选结果平铺显示，和展开状态无关");
        // 筛选结果仍然遵守不可选规则：当前所在（根）不能选，其它文件夹可以
        assert!(!d.selectable("root"));
        assert!(d.selectable("a1"));
    }
}