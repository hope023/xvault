//! 中列文件列表：面包屑/标题、筛选框、工具按钮、条目行（类型色块 + 徽标 + 右键菜单）。

use eframe::egui::{self, Align, Align2, CornerRadius, FontId, Layout, Stroke, TextEdit, Vec2};

use super::theme;
use super::{sort, App, Nav, Panel};
use super::widgets::{self, Icon};

const ROW_H: f32 = 48.0;

/// 拖拽时携带的东西：把某一项拖到文件夹 / 面包屑上就是移动。
pub struct DragItem {
    pub id: String,
    pub name: String,
}

impl App {
    pub fn show_file_list(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("filelist")
            .exact_size(384.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(10)))
            .show(ui, |ui| {
                self.file_list_header(ui);
                ui.add_space(4.0);
                self.file_list_toolbar(ui);
                if self.nav == Nav::Dir {
                    ui.add_space(4.0);
                    self.file_list_actions(ui);
                }
                ui.add_space(6.0);

                // ── 后台导入/导出：转圈 + 进度 + 取消 ──
                if self.job_running() {
                    self.show_job_strip(ui);
                    ui.add_space(6.0);
                }

                // ── 重复文件：跨目录分组，不走普通列表 ──
                if self.nav == Nav::Duplicates {
                    self.show_duplicate_files(ui);
                    return;
                }

                // ── 列表 ──
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let filter = self.filter.to_lowercase();
                        let shown: Vec<usize> = self
                            .entries
                            .iter()
                            .enumerate()
                            .filter(|(_, e)| filter.is_empty() || e.name.to_lowercase().contains(&filter))
                            .map(|(i, _)| i)
                            .collect();

                        if shown.is_empty() {
                            widgets::empty_state(
                                ui,
                                Icon::Folder,
                                if self.nav == Nav::Trash { "回收站是空的" } else { "这里还没有东西" },
                                if self.nav == Nav::Trash {
                                    "删除的文件会先来到这里"
                                } else {
                                    "拖文件进来试试，或者点上面的「导入」按钮"
                                },
                            );
                            return;
                        }

                        for idx in shown {
                            let e = self.entries[idx].clone();
                            self.file_row(ui, &e);
                        }
                    });
            });
    }

    /// 页头：目录导航用面包屑（带「上一级」按钮和条目数），分类页用标题。
    fn file_list_header(&mut self, ui: &mut egui::Ui) {
        if self.nav == Nav::Dir {
            let trail = self.trail.clone();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let all = crumb_button(ui, "全部文件", trail.is_empty());
                if all.clicked() {
                    self.goto_trail(0);
                }
                // 拖到「全部文件」= 移回根目录
                if let Some(p) = all.dnd_release_payload::<DragItem>() {
                    self.move_entry_to(&p.id, &p.name, "root", "全部文件");
                }
                for (i, c) in trail.iter().enumerate() {
                    ui.label(egui::RichText::new("/").size(12.0).color(theme::FAINT));
                    let last = i + 1 == trail.len();
                    let r = crumb_button(ui, &c.name, last);
                    if r.clicked() {
                        self.goto_crumb(i);
                    }
                    // 拖到面包屑 = 移到该层
                    if let Some(p) = r.dnd_release_payload::<DragItem>() {
                        let (tid, tname) = (c.id.clone(), c.name.clone());
                        self.move_entry_to(&p.id, &p.name, &tid, &tname);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("{} 项", self.entries.len()))
                            .size(11.5)
                            .color(theme::FAINT),
                    );
                    if !trail.is_empty()
                        && widgets::icon_button(ui, Icon::ArrowUp, "上一级文件夹")
                            .clicked()
                    {
                        self.goto_trail(trail.len() - 1);
                    }
                });
            });
        } else {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(self.nav.title()).size(15.0).color(theme::TEXT).strong());
                if self.nav == Nav::Duplicates {
                    let total = if self.dups.wasted > 0 {
                        format!(" · 可省 {}", widgets::fmt_size(self.dups.wasted))
                    } else {
                        String::new()
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "{} 组 · {} 个文件{total}",
                            self.dups.group_count, self.dups.files
                        ))
                        .size(11.5)
                        .color(theme::FAINT),
                    );
                } else {
                    ui.label(
                        egui::RichText::new(format!("{} 项", self.entries.len()))
                            .size(11.5)
                            .color(theme::FAINT),
                    );
                }
                // 回收站非空时给一个整批销毁的入口；图标按钮说不清「清空」这件事
                if self.nav == Nav::Trash && !self.entries.is_empty() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = egui::Button::new(
                            egui::RichText::new("清空回收站").size(12.0).color(theme::DANGER),
                        )
                        .fill(theme::PANEL)
                        .stroke(Stroke::new(1.0, theme::DANGER))
                        .corner_radius(CornerRadius::same(6));
                        if ui.add(btn).clicked() {
                            let n = self.entries.len();
                            self.confirm = Some(widgets::Confirm::purge_trash(n));
                        }
                    });
                }
            });
        }
    }

    /// 筛选框 + 全文搜索入口。
    fn file_list_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let filter_w = (ui.available_width() - 36.0).max(120.0);
            ui.add(
                TextEdit::singleline(&mut self.filter)
                    .hint_text(if self.nav == Nav::Duplicates {
                        "筛选重复文件名或所在目录"
                    } else {
                        "筛选当前列表（Ctrl+K 搜全文）"
                    })
                    .desired_width(filter_w),
            );
            if widgets::icon_button(ui, Icon::Search, "全文搜索（Ctrl+K）").clicked() {
                self.panel = Some(Panel::Search);
                self.search.focus_pending = true;
                self.search.report = crate::service::search_status(&self.state);
            }
        });
    }

    /// 目录页的操作行：文字按钮，不再是一排说不清用途的小图标。
    fn file_list_actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if widgets::tool_button(ui, Icon::FolderPlus, "新建文件夹", "新建文件夹并立即命名")
                .clicked()
            {
                self.new_folder();
            }
            if widgets::tool_button(ui, Icon::Edit, "批量重命名", "对当前列表里的条目批量重命名")
                .clicked()
            {
                self.open_rename_list();
            }
            // 一个入口覆盖文件和文件夹
            let btn = widgets::tool_button(
                ui,
                Icon::Upload,
                "导入",
                "导入文件或文件夹（也可直接拖进来）",
            );
            let mut pick = 0u8; // 1 = 文件，2 = 文件夹
            egui::Popup::menu(&btn).show(|ui| {
                ui.set_min_width(190.0);
                if ui.button("导入文件…（可多选）").clicked() {
                    pick = 1;
                    ui.close();
                }
                if ui.button("导入文件夹…（含子目录）").clicked() {
                    pick = 2;
                    ui.close();
                }
            });
            let picked = match pick {
                0 => None,
                // 任务进行中就别开文件对话框了：选完才被拒更烦
                _ if self.job_running() => {
                    self.notify("已有导入或导出在进行，等它结束再试");
                    None
                }
                1 => rfd::FileDialog::new()
                    .set_title("选择要导入的文件")
                    .pick_files(),
                2 => rfd::FileDialog::new()
                    .set_title("选择要导入的文件夹")
                    .pick_folder()
                    .map(|p| vec![p]),
                _ => None,
            };
            if let Some(paths) = picked {
                let v: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                self.import_from(v);
            }
            // 排序方式：回收站固定按删除时间排，重复文件固定按可省空间排
            if self.nav != Nav::Trash && self.nav != Nav::Duplicates {
                let tip = format!("排序方式（当前：{}）", self.sort.label());
                let btn = widgets::tool_button(ui, Icon::Sort, "排序", &tip);
                egui::Popup::menu(&btn).show(|ui| {
                    ui.set_min_width(150.0);
                    for k in sort::SortKey::ALL {
                        if ui.selectable_label(self.sort.key == k, k.label()).clicked() {
                            self.sort.set_key(k);
                            sort::sort_entries(&mut self.entries, self.sort);
                        }
                    }
                    ui.separator();
                    let desc = ui.checkbox(&mut self.sort.desc, "倒序");
                    if desc.on_hover_text("反向排列（名称 Z→A、时间新→旧）").changed() {
                        sort::sort_entries(&mut self.entries, self.sort);
                    }
                });
            }
        });
    }

    fn file_row(&mut self, ui: &mut egui::Ui, e: &crate::service::EntryView) {
        let selected = self.selected.as_ref().is_some_and(|s| s.id == e.id);
        let width = ui.available_width();
        let (rect, resp) =
            ui.allocate_exact_size(Vec2::new(width, ROW_H), egui::Sense::click_and_drag());

        // 拖起这一行：payload 由 egui 托管，松手时落到哪个文件夹就移到哪
        resp.dnd_set_drag_payload(DragItem { id: e.id.clone(), name: e.name.clone() });

        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ListItem, true, &e.name));

        if selected {
            ui.painter().rect_filled(rect, CornerRadius::same(8), theme::ACCENT_SOFT);
        } else if resp.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::same(8), theme::HOVER);
        }

        // 类型色块 + 图标
        let (bg, fg) = theme::tint(if e.kind == "dir" { "dir" } else { &e.preview });
        let icon_rect = egui::Rect::from_center_size(
            rect.left_center() + Vec2::new(20.0, 0.0),
            Vec2::splat(28.0),
        );
        ui.painter().rect_filled(icon_rect, CornerRadius::same(7), bg);
        widgets::icon(
            ui.painter(),
            icon_rect.center(),
            match (e.kind.as_str(), e.preview.as_str()) {
                ("dir", _) => Icon::Folder,
                (_, "image") => Icon::Image,
                (_, "video") => Icon::Video,
                (_, "audio") => Icon::Audio,
                (_, "text") => Icon::Text,
                _ => Icon::File,
            },
            fg,
            16.0,
        );

        // 名称 + 元信息（长名截在行内，不压到右侧徽标）
        let clip = ui.painter().with_clip_rect(egui::Rect::from_min_max(
            rect.min,
            egui::pos2(rect.right() - 40.0, rect.bottom()),
        ));
        clip.text(
            rect.left_center() + Vec2::new(44.0, -9.0),
            Align2::LEFT_CENTER,
            e.name.as_str(),
            FontId::proportional(13.0),
            theme::TEXT,
        );
        let meta = if e.kind == "dir" {
            format!("文件夹 · {}", widgets::fmt_size(e.size))
        } else {
            format!("{} · {}", widgets::fmt_size(e.size), widgets::fmt_time(e.modified_at))
        };
        clip.text(
            rect.left_center() + Vec2::new(44.0, 10.0),
            Align2::LEFT_CENTER,
            meta,
            FontId::proportional(11.0),
            theme::FAINT,
        );

        // 版本徽标
        if e.kind == "file" && e.version_count > 1 {
            ui.painter().text(
                rect.right_center() - Vec2::new(10.0, 0.0),
                Align2::RIGHT_CENTER,
                format!("v{}", e.version_count),
                FontId::proportional(10.5),
                theme::FAINT,
            );
        }

        // ── 右键菜单：常用操作都在这里，不用再去右侧找按钮 ──
        let nav = self.nav;
        let trashed = nav == Nav::Trash || e.deleted_at.is_some();
        resp.context_menu(|ui| {
            ui.set_min_width(190.0);
            if trashed {
                if ui.button("恢复到原位置").clicked() {
                    self.restore_selected(&e.id);
                    ui.close();
                }
                if ui
                    .button(egui::RichText::new("彻底删除…").color(theme::DANGER))
                    .clicked()
                {
                    self.confirm = Some(widgets::Confirm::purge_entry(e.id.clone(), &e.name));
                    ui.close();
                }
                return;
            }
            if e.kind == "dir" && nav == Nav::Dir {
                if ui.button("打开文件夹").clicked() {
                    self.open_dir(&e.id, &e.name);
                    ui.close();
                }
                if ui.button("在此新建子文件夹").clicked() {
                    self.new_subfolder_in(&e.id, &e.name);
                    ui.close();
                }
                ui.separator();
            }
            if ui.button("重命名（F2）").clicked() {
                self.open_rename_one(e);
                ui.close();
            }
            if ui.button("移动到…").clicked() {
                self.open_move_dialog(e);
                ui.close();
            }
            if e.kind == "file" && ui.button("按序号改名").clicked() {
                self.rename_selected_to_number(&e.id);
                ui.close();
            }
            if ui
                .button(if e.kind == "dir" {
                    "解密导出整个文件夹…"
                } else {
                    "解密导出到本地…"
                })
                .clicked()
            {
                self.start_export(e.clone());
                ui.close();
            }
            ui.separator();
            if ui
                .button(egui::RichText::new("移入回收站（Delete）").color(theme::DANGER))
                .clicked()
            {
                self.confirm = Some(if e.kind == "dir" {
                    widgets::Confirm::delete_folder(e.id.clone(), &e.name)
                } else {
                    widgets::Confirm::delete_entry(e.id.clone(), &e.name)
                });
                ui.close();
            }
        });

        // 文件夹作为落点：拖动中高亮，松手就移动
        if e.kind == "dir" && self.nav == Nav::Dir {
            let dragging = resp
                .dnd_hover_payload::<DragItem>()
                .is_some_and(|p| p.id != e.id);
            if dragging {
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(8),
                    Stroke::new(1.5, theme::ACCENT),
                    egui::StrokeKind::Inside,
                );
            }
            if let Some(p) = resp.dnd_release_payload::<DragItem>() {
                if p.id != e.id {
                    let (tid, tname) = (e.id.clone(), e.name.clone());
                    self.move_entry_to(&p.id, &p.name, &tid, &tname);
                }
            }
        }

        if resp.clicked() {
            self.select(Some(e.clone()));
        }
        if resp.double_clicked() && e.kind == "dir" && self.nav == Nav::Dir {
            let (id, name) = (e.id.clone(), e.name.clone());
            self.open_dir(&id, &name);
        }
    }

    pub fn goto_crumb(&mut self, idx: usize) {
        if let Some(c) = self.trail.get(idx).cloned() {
            self.trail.truncate(idx + 1);
            self.parent = c.id;
            self.need_list = true;
            self.select(None);
        }
    }

    /// 重复文件页：按「内容指纹」分好组的副本，跨目录列在一起。
    ///
    /// 组头说清「几份、单份多大、删到只剩一份能省多少」；行里说清「在哪」。
    /// 单击预览，双击直接定位到所在文件夹并选中——不用自己顺着目录找。
    fn show_duplicate_files(&mut self, ui: &mut egui::Ui) {
        if self.dups_pending {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0));
                ui.label(
                    egui::RichText::new("正在补算旧文件指纹…")
                        .size(11.0)
                        .color(theme::MUTED),
                );
            });
            ui.add_space(2.0);
        } else if let Some(err) = self.dups_error.clone() {
            ui.label(
                egui::RichText::new(format!("查重没完成：{err}"))
                    .size(11.5)
                    .color(theme::WARN),
            );
            ui.add_space(2.0);
        }

        if self.dups.groups.is_empty() {
            if self.dups_pending {
                widgets::empty_state(
                    ui,
                    Icon::Copy,
                    "正在按内容指纹扫描…",
                    "旧文件要先解密算一次指纹，算完会自动出现",
                );
            } else {
                widgets::empty_state(
                    ui,
                    Icon::Copy,
                    "没有重复文件",
                    "库里每份内容都只有一份，没有白占的空间",
                );
                if self.dups.unchecked > 0 {
                    ui.label(
                        egui::RichText::new(format!(
                            "另有 {} 个旧文件还没有内容指纹，本次没参与比对",
                            self.dups.unchecked
                        ))
                        .size(11.0)
                        .color(theme::FAINT),
                    );
                }
            }
            return;
        }

        let filter = self.filter.to_lowercase();
        let groups = self.dups.groups.clone();
        let hidden = self.dups.hidden_groups;
        let unchecked = self.dups.unchecked;
        let mut shown_any = false;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for g in &groups {
                    let hits: Vec<crate::service::DuplicateHit> = g
                        .entries
                        .iter()
                        .filter(|h| {
                            filter.is_empty()
                                || h.name.to_lowercase().contains(&filter)
                                || h.folder.to_lowercase().contains(&filter)
                        })
                        .cloned()
                        .collect();
                    if hits.is_empty() {
                        continue;
                    }
                    shown_any = true;
                    duplicate_group_header(ui, g, hits.len());
                    for h in &hits {
                        self.duplicate_row(ui, h);
                    }
                    ui.add_space(8.0);
                }

                if !shown_any {
                    widgets::empty_state(
                        ui,
                        Icon::Copy,
                        "没有匹配的重复文件",
                        "换个关键词试试，或者清空筛选框",
                    );
                }
                if hidden > 0 {
                    ui.label(
                        egui::RichText::new(format!(
                            "只列了前 {} 组，另有 {hidden} 组没展开",
                            groups.len()
                        ))
                        .size(11.0)
                        .color(theme::FAINT),
                    );
                }
                if unchecked > 0 {
                    ui.label(
                        egui::RichText::new(format!(
                            "另有 {unchecked} 个旧文件没有内容指纹，未参与比对"
                        ))
                        .size(11.0)
                        .color(theme::FAINT),
                    );
                }
            });
    }

    fn duplicate_row(&mut self, ui: &mut egui::Ui, h: &crate::service::DuplicateHit) {
        let selected = self.selected.as_ref().is_some_and(|s| s.id == h.id);
        let (rect, resp) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), 46.0),
            egui::Sense::click(),
        );
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ListItem, true, &h.name));
        if selected {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), theme::ACCENT_SOFT);
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), theme::HOVER);
        }

        // 类型色块：和普通列表同一套配色
        let (bg, fg) = theme::tint(&h.preview);
        let icon_rect = egui::Rect::from_center_size(
            rect.left_center() + Vec2::new(20.0, 0.0),
            Vec2::splat(28.0),
        );
        ui.painter().rect_filled(icon_rect, CornerRadius::same(7), bg);
        widgets::icon(
            ui.painter(),
            icon_rect.center(),
            match h.preview.as_str() {
                "image" => Icon::Image,
                "video" => Icon::Video,
                "audio" => Icon::Audio,
                "text" => Icon::Text,
                _ => Icon::File,
            },
            fg,
            16.0,
        );

        ui.painter().text(
            rect.left_center() + Vec2::new(44.0, -8.0),
            Align2::LEFT_CENTER,
            h.name.as_str(),
            FontId::proportional(13.0),
            theme::TEXT,
        );
        ui.painter().text(
            rect.left_center() + Vec2::new(44.0, 10.0),
            Align2::LEFT_CENTER,
            format!("{} · {}", h.folder, widgets::fmt_size(h.size)),
            FontId::proportional(11.0),
            theme::FAINT,
        );

        let resp = resp.on_hover_text("单击预览 · 双击定位到所在文件夹 · 右键可定位/删除");
        let hit = h.clone();
        resp.context_menu(|ui| {
            if ui.button("定位到所在文件夹").clicked() {
                self.open_by_id(&hit.id);
                ui.close();
            }
            if ui.button("在右侧预览").clicked() {
                if let Some(v) = crate::service::entry_view(&self.state, &hit.id) {
                    self.select(Some(v));
                }
                ui.close();
            }
            ui.separator();
            if ui
                .button(egui::RichText::new("移入回收站…").color(theme::DANGER))
                .clicked()
            {
                self.confirm = Some(widgets::Confirm::delete_entry(hit.id.clone(), &hit.name));
                ui.close();
            }
        });
        if resp.clicked() {
            if let Some(v) = crate::service::entry_view(&self.state, &h.id) {
                self.select(Some(v));
            }
        }
        if resp.double_clicked() {
            self.open_by_id(&h.id);
        }
    }
}

/// 面包屑按钮：当前层加深加粗，其余用次要色；悬停有浅底。
fn crumb_button(ui: &mut egui::Ui, text: &str, current: bool) -> egui::Response {
    let color = if current { theme::TEXT } else { theme::MUTED };
    let btn = egui::Button::new(egui::RichText::new(text).size(13.0).color(color))
        .fill(egui::Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6));
    ui.add(btn)
}

/// 组头：几份、单份多大、删到只剩一份能省多少。
fn duplicate_group_header(
    ui: &mut egui::Ui,
    g: &crate::service::DuplicateGroup,
    shown: usize,
) {
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 28.0),
        egui::Sense::hover(),
    );
    let n = g.entries.len();
    let left = if shown < n {
        format!("{} 个副本（筛出 {shown}）· {}", n, widgets::fmt_size(g.size))
    } else {
        format!("{} 个副本 · {}", n, widgets::fmt_size(g.size))
    };
    let saved = format!("可省 {}", widgets::fmt_size(g.wasted));
    // 组头是自绘的，得自己报无障碍标签，否则测试和读屏都看不见
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Label,
            true,
            format!("{left} · {saved}"),
        )
    });
    ui.painter()
        .rect_filled(rect, CornerRadius::same(7), theme::ACCENT_SOFT);
    ui.painter().text(
        rect.left_center() + Vec2::new(10.0, 0.0),
        Align2::LEFT_CENTER,
        left,
        FontId::proportional(11.5),
        theme::ACCENT_DARK,
    );
    ui.painter().text(
        rect.right_center() - Vec2::new(10.0, 0.0),
        Align2::RIGHT_CENTER,
        saved,
        FontId::proportional(11.0),
        theme::ACCENT,
    );
}