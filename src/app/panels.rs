//! 右侧滑入面板：版本历史 / 设置 / 全文搜索。

use std::time::Instant;

use eframe::egui::{self, Align, Layout, CornerRadius, Stroke};

use super::theme;
use super::widgets::{self, Icon};
use super::{App, Panel};

impl App {
    pub fn show_right_panel(&mut self, ui: &mut egui::Ui) {
        match self.panel {
            Some(Panel::Versions) => self.show_versions_panel(ui),
            Some(Panel::Settings) => self.show_settings_panel(ui),
            Some(Panel::Search) => self.show_search_panel(ui),
            None => {}
        }
    }

    fn close_panel(&mut self) {
        self.panel = None;
        self.settings_draft = None;
        self.space_del = None;
    }

    // ─────────────────────────── 空间与口令 ───────────────────────────

    /// 设置页最上方「空间与口令」：一眼看清这个保险库共有几个空间、哪个正在用；
    /// 删除多余空间、新建空间、修改当前空间的口令都在这一块里。
    fn settings_spaces_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "空间与口令");

        let spaces = match crate::service::list_spaces(&self.state) {
            Ok(s) => s,
            Err(e) => {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("读取空间列表失败：{e}"))
                            .size(11.5)
                            .color(theme::DANGER),
                    )
                    .wrap(),
                );
                return;
            }
        };
        let total = spaces.len();
        let cur_ord = spaces
            .iter()
            .find(|s| s.current)
            .map(|s| s.ordinal)
            .unwrap_or(1);
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "这个保险库一共有 {total} 个空间。每个空间有自己的口令和自己的内容，用哪个口令进入就只看得到哪一套，互相看不见。"
                ))
                .size(11.5)
                .color(theme::FAINT),
            )
            .wrap(),
        );
        ui.add_space(6.0);

        // 删除确认在本帧内只记结果，循环结束后统一执行（避免在遍历时改 self.space_del）
        let mut want_del: Option<(String, String)> = None;
        let mut cancel_del = false;

        for sp in &spaces {
            let deleting = self.space_del.as_ref().is_some_and(|(id, _)| id == &sp.id);
            let frame = egui::Frame::new()
                .fill(if sp.current { theme::ACCENT_SOFT } else { theme::ROW })
                .stroke(Stroke::new(
                    1.0,
                    if sp.current { theme::ACCENT_LINE } else { theme::LINE },
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(10, 8));
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let mut title = format!("空间 {}", sp.ordinal);
                    if sp.primary {
                        title.push_str(" · 主空间");
                    }
                    ui.label(
                        egui::RichText::new(title)
                            .size(13.0)
                            .color(theme::TEXT)
                            .strong(),
                    );
                    let (state_text, state_color) = if sp.current {
                        ("当前使用中", theme::ACCENT)
                    } else if sp.initialized {
                        ("已使用", theme::MUTED)
                    } else {
                        ("空空间", theme::FAINT)
                    };
                    ui.label(egui::RichText::new(state_text).size(11.0).color(state_color));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !sp.primary && !sp.current && !deleting {
                            if widgets::ghost_button(ui, "删除…").clicked() {
                                self.space_del = Some((sp.id.clone(), String::new()));
                            }
                        }
                    });
                });
                let mut sub = String::new();
                if sp.created_at > 0 {
                    sub.push_str(&format!("创建于 {} · ", widgets::fmt_datetime(sp.created_at)));
                }
                sub.push_str(if sp.initialized {
                    "独立索引，内容与其它空间互不可见"
                } else {
                    "还没有放进任何内容"
                });
                ui.label(egui::RichText::new(sub).size(11.0).color(theme::FAINT));

                if deleting {
                    ui.add_space(4.0);
                    ui.separator();
                    let need_pw = sp.initialized;
                    if need_pw {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "删除会同时清空这个空间里的所有文件、索引和口令，无法恢复。输入它的口令确认：",
                                )
                                .size(11.0)
                                .color(theme::DANGER),
                            )
                            .wrap(),
                        );
                        if let Some((id, pw)) = self.space_del.as_mut() {
                            if id == &sp.id {
                                ui.add(
                                    egui::TextEdit::singleline(pw)
                                        .password(true)
                                        .hint_text(format!("空间 {} 的口令", sp.ordinal))
                                        .desired_width(ui.available_width()),
                                );
                            }
                        }
                    } else {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("这个空间是空的，删除后不能恢复。")
                                    .size(11.0)
                                    .color(theme::DANGER),
                            )
                            .wrap(),
                        );
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if widgets::danger_button(ui, "确认删除").clicked() {
                            let pw = self
                                .space_del
                                .as_ref()
                                .map(|(_, p)| p.trim().to_string())
                                .unwrap_or_default();
                            want_del = Some((sp.id.clone(), pw));
                        }
                        if widgets::ghost_button(ui, "取消").clicked() {
                            cancel_del = true;
                        }
                    });
                }
            });
            ui.add_space(6.0);
        }
        if cancel_del {
            self.space_del = None;
        }
        if let Some((id, pw)) = want_del {
            let target = spaces.iter().find(|s| s.id == id);
            let ord = target.map(|s| s.ordinal).unwrap_or(0);
            let need_pw = target.is_some_and(|s| s.initialized);
            if need_pw && pw.is_empty() {
                self.notify("请输入要删除的那个空间的口令");
            } else {
                let password = if need_pw { Some(pw.as_str()) } else { None };
                match crate::service::remove_space(&self.state, &id, password) {
                    Ok(rep) => {
                        self.space_del = None;
                        self.notify(format!(
                            "已删除空间 {ord}：清掉 {} 个文件、{} 个密文块，释放 {}",
                            rep.files,
                            rep.blobs,
                            widgets::fmt_size(rep.freed_bytes)
                        ));
                    }
                    Err(e) => self.notify(format!("删除失败：{e}")),
                }
            }
        }

        // ── 新建空间 ──
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new("添加一个新空间")
                .size(12.5)
                .color(theme::TEXT)
                .strong(),
        );
        ui.add(
            egui::Label::new(
                egui::RichText::new("在同一个保险库里再开一套独立内容：用新口令进入看到的就是这个新空间（一开始是空的），其它空间看不到它。")
                    .size(11.0)
                    .color(theme::FAINT),
            )
            .wrap(),
        );
        ui.add_space(4.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.settings_second.1)
                .password(true)
                .hint_text("新空间口令")
                .desired_width(ui.available_width()),
        );
        ui.add_space(3.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.settings_second.2)
                .password(true)
                .hint_text("再输一遍新空间口令")
                .desired_width(ui.available_width()),
        );
        ui.add_space(3.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.settings_second.0)
                .password(true)
                .hint_text(format!("当前空间的口令（空间 {cur_ord}，用来确认是本人）"))
                .desired_width(ui.available_width()),
        );
        ui.add_space(4.0);
        if widgets::ghost_button(ui, "新建空间").clicked() {
            let (auth, new_pw, again) = self.settings_second.clone();
            if new_pw.trim().is_empty() {
                self.notify("请输入新空间口令");
            } else if new_pw != again {
                self.notify("两次输入的新空间口令不一致");
            } else {
                match crate::service::add_space(&self.state, &auth, &new_pw) {
                    Ok(()) => {
                        self.settings_second = Default::default();
                        self.notify(format!("已新建空间 {}：锁定后用新口令进入", total + 1));
                    }
                    Err(e) => self.notify(format!("新建失败：{e}")),
                }
            }
        }

        // ── 修改当前空间的口令 ──
        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(format!("修改空间 {cur_ord} 的口令"))
                .size(12.5)
                .color(theme::TEXT)
                .strong(),
        );
        ui.add(
            egui::Label::new(
                egui::RichText::new("只改当前所在空间的口令，其它空间不受影响；只重新封装密钥，文件不用重新加密。不限制口令复杂度。")
                    .size(11.0)
                    .color(theme::FAINT),
            )
            .wrap(),
        );
        ui.add_space(4.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.settings_pw.0)
                .password(true)
                .hint_text("当前空间的原口令")
                .desired_width(ui.available_width()),
        );
        ui.add_space(3.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.settings_pw.1)
                .password(true)
                .hint_text("新口令")
                .desired_width(ui.available_width()),
        );
        ui.add_space(3.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.settings_pw.2)
                .password(true)
                .hint_text("再输一遍新口令")
                .desired_width(ui.available_width()),
        );
        ui.add_space(4.0);
        if widgets::ghost_button(ui, "更换口令").clicked() {
            let (old, next, again2) = self.settings_pw.clone();
            if next.trim().is_empty() {
                self.notify("请输入新口令");
            } else if next != again2 {
                self.notify("两次输入的新口令不一致");
            } else {
                match crate::service::change_password(&self.state, &old, &next) {
                    Ok(()) => {
                        self.settings_pw = Default::default();
                        self.notify("口令已更换（只重新封装密钥，文件没动）");
                    }
                    Err(e) => self.notify(format!("更换失败：{e}")),
                }
            }
        }
    }

    // ─────────────────────────── 版本历史 ───────────────────────────

    fn show_versions_panel(&mut self, ui: &mut egui::Ui) {
        let name = self
            .selected
            .as_ref()
            .filter(|s| s.id == self.versions_for)
            .map(|s| s.name.clone())
            .unwrap_or_default();

        egui::Panel::right("versions-panel")
            .exact_size(460.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(14)))
            .show(ui, |ui| {
                panel_header(ui, "版本历史", &name, || self.close_panel());

                ui.label(
                    egui::RichText::new("每次保存都会留一份快照。旧版本按「近密远疏」自动清理，钉住的永远保留。")
                        .size(11.5)
                        .color(theme::FAINT),
                );
                ui.add_space(6.0);

                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let versions = self.versions.clone();
                    let id = self.versions_for.clone();
                    if versions.is_empty() {
                        ui.add_space(20.0);
                        ui.vertical_centered(|ui| {
                            ui.label(egui::RichText::new("还没有历史版本").size(12.5).color(theme::FAINT));
                        });
                        return;
                    }
                    for v in versions {
                        let row = egui::Frame::new()
                            .fill(if v.current { theme::ACCENT_SOFT } else { theme::PANEL })
                            .stroke(Stroke::new(
                                1.0,
                                if v.current { theme::ACCENT_LINE } else { theme::LINE },
                            ))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(egui::Margin::symmetric(10, 8));
                        row.show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        egui::RichText::new(widgets::fmt_datetime(v.created_at))
                                            .size(13.0)
                                            .color(theme::TEXT),
                                    );
                                    let mut sub = widgets::fmt_size(v.size).to_string();
                                    if v.current {
                                        sub.push_str(" · 当前版本");
                                    } else if v.pinned {
                                        sub.push_str(" · 已钉住");
                                    }
                                    ui.label(egui::RichText::new(sub).size(11.5).color(theme::MUTED));
                                });

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if !v.current {
                                        if widgets::ghost_button(ui, "恢复").clicked() {
                                            match crate::service::restore_version(&self.state, &id, &v.id) {
                                                Ok(e2) => {
                                                    self.notify("已恢复到该版本（会生成一个新版本，历史不丢）");
                                                    self.versions =
                                                        crate::service::list_versions(&self.state, &id).unwrap_or_default();
                                                    if let Some(s) = self.selected.as_mut() {
                                                        if s.id == e2.id {
                                                            *s = e2;
                                                        }
                                                    }
                                                    // 内容变了，编辑器重新加载
                                                    self.editor = None;
                                                    self.need_list = true;
                                                    self.invalidate_duplicates();
                                                }
                                                Err(err) => self.notify(format!("恢复失败：{err}")),
                                            }
                                        }
                                    }
                                    let pinned = v.pinned;
                                    let pin_btn = egui::Button::new("").fill(egui::Color32::TRANSPARENT);
                                    let resp = ui.add_sized([28.0, 28.0], pin_btn);
                                    let color = if pinned { theme::ACCENT } else { theme::FAINT };
                                    widgets::icon(ui.painter(), resp.rect.center(), Icon::Pin, color, 15.0);
                                    if resp.clicked() {
                                        if let Err(err) =
                                            crate::service::pin_version(&self.state, &id, &v.id, !pinned)
                                        {
                                            self.notify(format!("操作失败：{err}"));
                                        }
                                        self.versions =
                                            crate::service::list_versions(&self.state, &id).unwrap_or_default();
                                    }
                                    resp.on_hover_text(if pinned { "取消钉住" } else { "钉住（清理时永不删除）" });
                                });
                            });
                        });
                        ui.add_space(6.0);
                    }
                });
            });
    }

    // ─────────────────────────── 设置 ───────────────────────────

    fn show_settings_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("settings-panel")
            .exact_size(500.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(14)))
            .show(ui, |ui| {
                panel_header(ui, "设置", "", || self.close_panel());

                // 草稿不存在（比如库被锁又解锁）就重新拉
                if self.settings_draft.is_none() {
                    self.settings_draft = crate::service::get_settings(&self.state).ok();
                    self.settings_capture = crate::service::app_prefs(&self.state).capture_guard;
                }
                if self.settings_draft.is_none() {
                    ui.label(egui::RichText::new("设置不可用").color(theme::MUTED));
                    return;
                }

                // 保存/取消先记下来，等整页画完再执行。
                // 这两个动作会清空 settings_draft，而下面的区块还要读它；
                // 在这里直接执行的话，后面的 clone().unwrap() 会 panic——
                // release 是 panic=abort，表现出来就是「点保存就闪退」。
                let mut want_save = false;
                let mut want_cancel = false;

                // 底部操作条：提示和按钮放在同一行里垂直居中。
                // 之前提示一行、按钮另起一行，两行总高超过 52px，
                // 文字和按钮就顶出面板，和上面滚动区的内容叠在一起。
                egui::Panel::bottom("settings-footer")
                    .exact_size(56.0)
                    .frame(
                        egui::Frame::new()
                            .fill(theme::PANEL)
                            .inner_margin(egui::Margin {
                                left: 0,
                                right: 10,
                                top: 10,
                                bottom: 10,
                            }),
                    )
                    .show_inside(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new("设置保存在加密索引里，别人看不到你开了哪些功能")
                                        .size(11.0)
                                        .color(theme::FAINT),
                                )
                                .truncate(),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::primary_button(ui, "保存设置").clicked() {
                                    want_save = true;
                                }
                                if widgets::ghost_button(ui, "取消").clicked() {
                                    want_cancel = true;
                                }
                            });
                        });
                    });

                egui::ScrollArea::vertical()
                    .id_salt("settings-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 右边给滚动条留 10px，避免滚动条压住右对齐的输入框和按钮
                        let content_w = ui.available_width() - 10.0;
                        ui.set_width(content_w);

                        // ── 空间与口令（放在最上面：一共几个空间、删空间、建空间、改口令都在这里） ──
                        self.settings_spaces_section(ui);
                        ui.add_space(10.0);

                        // ── 安全 ──
                        section(ui, "安全");

                        let mut cap = self.settings_capture;
                        setting_row(ui, "反截屏", "阻止其他程序截取本窗口画面", |ui| {
                            ui.checkbox(&mut cap, "");
                        });
                        if cap != self.settings_capture {
                            match crate::service::set_capture_guard(&self.state, self.hwnd.unwrap_or(0), cap) {
                                Ok(applied) => {
                                    self.settings_capture = cap;
                                    if cap && !applied {
                                        self.notify("这台系统不支持反截屏（需要 Win10 2004 及以上）");
                                        self.settings_capture = false;
                                    }
                                }
                                Err(e) => self.notify(format!("设置失败：{e}")),
                            }
                        }

                        let Some(mut d) = self.settings_draft.clone() else { return; };
                        let lock_opts: [(u32, &str); 6] = [
                            (0, "不自动锁"),
                            (1, "1 分钟"),
                            (5, "5 分钟"),
                            (15, "15 分钟"),
                            (30, "30 分钟"),
                            (60, "60 分钟"),
                        ];
                        let cur = lock_opts
                            .iter()
                            .find(|(m, _)| *m == d.auto_lock_minutes)
                            .map(|(_, t)| t.to_string())
                            .unwrap_or_else(|| format!("{} 分钟", d.auto_lock_minutes));
                        setting_row(ui, "空闲自动锁定", "超过这段时间没有操作就自动锁库", |ui| {
                            egui::ComboBox::from_id_salt("auto-lock")
                                .selected_text(cur)
                                .width(140.0)
                                .show_ui(ui, |ui| {
                                    for (m, t) in lock_opts {
                                        ui.selectable_value(&mut d.auto_lock_minutes, m, t);
                                    }
                                });
                        });
                        self.settings_draft = Some(d);

                        // ── 版本历史 ──
                        ui.add_space(10.0);
                        section(ui, "版本历史");

                        let Some(mut d) = self.settings_draft.clone() else { return; };
                        let ret_opts: [(&str, &str); 3] = [
                            ("tiered", "近密远疏（推荐）"),
                            ("all", "全部保留"),
                            ("off", "只留最新"),
                        ];
                        let cur = ret_opts
                            .iter()
                            .find(|(k, _)| *k == d.version_retention)
                            .map(|(_, t)| t.to_string())
                            .unwrap_or_default();
                        setting_row(ui, "保留策略", "越久远的版本越稀疏，占用很小", |ui| {
                            egui::ComboBox::from_id_salt("retention")
                                .selected_text(cur)
                                .width(170.0)
                                .show_ui(ui, |ui| {
                                    for (k, t) in ret_opts {
                                        ui.selectable_value(&mut d.version_retention, k.to_string(), t);
                                    }
                                });
                        });
                        setting_row(ui, "单文件版本上限", "超出后从最旧的未钉住版本开始清", |ui| {
                            ui.add(
                                egui::DragValue::new(&mut d.max_versions)
                                    .range(1..=5000)
                                    .suffix(" 个"),
                            );
                        });
                        self.settings_draft = Some(d);

                        // ── 备份 ──
                        ui.add_space(10.0);
                        section(ui, "备份");

                        let Some(mut d) = self.settings_draft.clone() else { return; };
                        setting_row(ui, "启用备份", "复制密文，不需要解密", |ui| {
                            ui.checkbox(&mut d.backup.enabled, "");
                        });

                        setting_row(ui, "备份位置", "建议放在另一块物理磁盘上", |ui| {
                            if widgets::ghost_button(ui, "浏览").clicked() {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    d.backup.target = dir.display().to_string();
                                }
                            }
                            ui.add(
                                egui::TextEdit::singleline(&mut d.backup.target)
                                    .hint_text("例如 D:\\Backup\\XVault")
                                    .desired_width(ui.available_width()),
                            );
                        });

                        let mode_opts: [(&str, &str); 2] =
                            [("mirror", "镜像（省空间）"), ("snapshot", "快照（可回滚）")];
                        let cur = mode_opts
                            .iter()
                            .find(|(k, _)| *k == d.backup.mode)
                            .map(|(_, t)| t.to_string())
                            .unwrap_or_default();
                        setting_row(ui, "备份方式", "", |ui| {
                            egui::ComboBox::from_id_salt("bk-mode")
                                .selected_text(cur)
                                .width(170.0)
                                .show_ui(ui, |ui| {
                                    for (k, t) in mode_opts {
                                        ui.selectable_value(&mut d.backup.mode, k.to_string(), t);
                                    }
                                });
                        });

                        if d.backup.mode == "snapshot" {
                            setting_row(ui, "快照保留", "最多留几份带时间戳的快照", |ui| {
                                ui.add(
                                    egui::DragValue::new(&mut d.backup.keep_copies)
                                        .range(1..=100)
                                        .suffix(" 份"),
                                );
                            });
                        }

                        let iv_opts: [(u32, &str); 6] = [
                            (15, "15 分钟"),
                            (30, "30 分钟"),
                            (60, "1 小时"),
                            (180, "3 小时"),
                            (720, "12 小时"),
                            (1440, "1 天"),
                        ];
                        let cur = iv_opts
                            .iter()
                            .find(|(m, _)| *m == d.backup.interval_minutes)
                            .map(|(_, t)| t.to_string())
                            .unwrap_or_else(|| format!("{} 分钟", d.backup.interval_minutes));
                        let last = if d.backup.last_backup_at > 0 {
                            format!("上次备份：{}", widgets::fmt_datetime(d.backup.last_backup_at))
                        } else {
                            "还没有备份过".to_string()
                        };
                        setting_row(ui, "自动备份间隔", &last, |ui| {
                            egui::ComboBox::from_id_salt("bk-interval")
                                .selected_text(cur)
                                .width(140.0)
                                .show_ui(ui, |ui| {
                                    for (m, t) in iv_opts {
                                        ui.selectable_value(&mut d.backup.interval_minutes, m, t);
                                    }
                                });
                        });

                        ui.add_space(2.0);
                        if widgets::ghost_button(ui, "立即备份一次").clicked() {
                            // 先保存设置再备份，保证目标目录是最新的
                            if let Some(draft) = self.settings_draft.take() {
                                match crate::service::update_settings(&self.state, draft.clone()) {
                                    Ok(s) => self.settings_draft = Some(s),
                                    Err(e) => self.notify(format!("保存设置失败：{e}")),
                                }
                            }
                            match crate::service::backup_now(&self.state) {
                                Ok(rep) => self.notify(rep.message.clone()),
                                Err(e) => self.notify(format!("备份失败：{e}")),
                            }
                            self.settings_draft = crate::service::get_settings(&self.state).ok();
                        } else {
                            self.settings_draft = Some(d);
                        }
                        ui.add_space(6.0);

                        // ── 索引目录 ──
                        ui.add_space(10.0);
                        section(ui, "索引目录");

                        if let Ok(l) = crate::service::index_layout(&self.state) {
                            setting_note(ui, "库目录", &l.root);
                            setting_note(
                                ui,
                                "索引目录",
                                &format!("{}（{} 个索引文件）", l.meta, l.files),
                            );
                        }
                        setting_row(
                            ui,
                            "索引存放位置",
                            "默认就在库目录里。挪出去后库目录只剩不会被重写的密文块，适合整体放进网盘同步目录",
                            |ui| {
                                if widgets::ghost_button(ui, "浏览").clicked() {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        self.settings_meta_dir = dir.display().to_string();
                                    }
                                }
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.settings_meta_dir)
                                        .hint_text("例如 D:\\software\\yu23-index")
                                        .desired_width(ui.available_width()),
                                );
                            },
                        );
                        ui.horizontal(|ui| {
                            if widgets::ghost_button(ui, "把索引移到该目录").clicked() {
                                let p = self.settings_meta_dir.trim().to_string();
                                if p.is_empty() {
                                    self.notify("先填一个索引目录");
                                } else {
                                    match crate::service::set_index_dir(&self.state, Some(&p)) {
                                        Ok(msg) => {
                                            self.notify(msg);
                                            self.settings_meta_dir.clear();
                                        }
                                        Err(e) => self.notify(format!("移动索引失败：{e}")),
                                    }
                                }
                            }
                            if widgets::ghost_button(ui, "取消分离（移回库目录）").clicked() {
                                match crate::service::set_index_dir(&self.state, None) {
                                    Ok(msg) => {
                                        self.settings_meta_dir.clear();
                                        self.notify(msg);
                                    }
                                    Err(e) => self.notify(format!("取消分离失败：{e}")),
                                }
                            }
                        });
                        ui.add_space(4.0);
                        setting_note(
                            ui,
                            "注意",
                            "分离后换机/恢复要同时拿到库目录和索引目录；此布局下程序内实时同步不可用",
                        );

                        // ── 实时同步 ──
                        ui.add_space(10.0);
                        section(ui, "实时同步");

                        let Some(mut d) = self.settings_draft.clone() else { return; };
                        setting_row(
                            ui,
                            "启用实时同步",
                            "库里一有变化，等几秒就同步；目标固定写到 <位置>\\xvault",
                            |ui| {
                                ui.checkbox(&mut d.sync.enabled, "");
                            },
                        );

                        setting_row(
                            ui,
                            "同步位置",
                            "填同步盘挂载的本地目录；不要填库目录，也不要和备份共用同一个位置",
                            |ui| {
                                if widgets::ghost_button(ui, "浏览").clicked() {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        d.sync.target = dir.display().to_string();
                                    }
                                }
                                ui.add(
                                    egui::TextEdit::singleline(&mut d.sync.target)
                                        .hint_text("例如 D:\\hope\\sync")
                                        .desired_width(ui.available_width()),
                                );
                            },
                        );

                        setting_row(
                            ui,
                            "删除也同步（镜像）",
                            "普通删除先入回收站，不会删云端；彻底删除/清空回收站才删目标端副本",
                            |ui| {
                                ui.checkbox(&mut d.sync.mirror_delete, "");
                            },
                        );

                        let deb_opts: [(u32, &str); 4] =
                            [(3, "3 秒"), (10, "10 秒"), (30, "30 秒"), (60, "60 秒")];
                        let cur = deb_opts
                            .iter()
                            .find(|(s, _)| *s == d.sync.debounce_secs)
                            .map(|(_, t)| t.to_string())
                            .unwrap_or_else(|| format!("{} 秒", d.sync.debounce_secs));
                        setting_row(ui, "合并延迟", "编辑器自动保存很频繁，攒一会儿再传", |ui| {
                            egui::ComboBox::from_id_salt("sync-debounce")
                                .selected_text(cur)
                                .width(120.0)
                                .show_ui(ui, |ui| {
                                    for (s, t) in deb_opts {
                                        ui.selectable_value(&mut d.sync.debounce_secs, s, t);
                                    }
                                });
                        });

                        let report = crate::service::sync_report(&self.state);
                        let last = match report {
                            Some(rep) => format!(
                                "{} · {}",
                                widgets::fmt_datetime(rep.at),
                                rep.message
                            ),
                            None => "还没有同步过".to_string(),
                        };
                        setting_note(ui, "上次同步", &last);

                        ui.add_space(2.0);
                        if widgets::ghost_button(ui, "立即同步一次").clicked() {
                            if let Some(draft) = self.settings_draft.take() {
                                match crate::service::update_settings(&self.state, draft.clone()) {
                                    Ok(s) => self.settings_draft = Some(s),
                                    Err(e) => self.notify(format!("保存设置失败：{e}")),
                                }
                            }
                            self.state.kick_sync_now();
                            self.notify("已开始同步，进度看「上次同步」");
                            self.settings_draft = Some(d);
                        } else {
                            self.settings_draft = Some(d);
                        }

                        // ── 数据与便携 ──
                        ui.add_space(10.0);
                        section(ui, "数据与便携");
                        let cfg_dir = crate::service::app_config_dir();
                        let default_vault = crate::service::app_local_data_dir().join("vault");
                        ui.label(
                            egui::RichText::new(format!("配置目录：{}", cfg_dir.display()))
                                .size(11.5)
                                .color(theme::MUTED),
                        );
                        ui.label(
                            egui::RichText::new(format!("默认库位置：{}", default_vault.display()))
                                .size(11.5)
                                .color(theme::MUTED),
                        );
                        if crate::service::is_portable_mode() {
                            ui.label(
                                egui::RichText::new(
                                    "便携模式已启用：配置、日志和默认保险库都在程序旁的 data 目录里，整个文件夹拷走即可。",
                                )
                                .size(11.5)
                                .color(theme::ACCENT_DARK),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new(
                                    "便携模式：程序（exe）同级有一个 data 文件夹时自动启用。也可以点下面的按钮一键创建，之后配置、日志和默认保险库都放进 data，整个文件夹拷走即可。",
                                )
                                .size(11.5)
                                .color(theme::MUTED),
                            );
                            if widgets::ghost_button(ui, "启用便携模式（在程序旁创建 data 目录）").clicked() {
                                match crate::service::enable_portable_mode(&self.state) {
                                    Ok(d) => self.notify(format!("已启用便携模式：{}", d.display())),
                                    Err(e) => self.notify(format!("启用失败：{e}")),
                                }
                            }
                        }

                        // ── 关于 ──
                        ui.add_space(10.0);
                        section(ui, "关于");

                        ui.label(
                            egui::RichText::new(format!("小舟保险库 v{}", env!("CARGO_PKG_VERSION")))
                                .size(13.0)
                                .color(theme::TEXT),
                        );
                        ui.label(
                            egui::RichText::new("本地加密保险库：文件内容、文件名、目录结构、设置全部加密后存本地磁盘，无服务器、无账号、不联网。Argon2id 派生密钥，XChaCha20-Poly1305 加密，逐 1MB 分块防篡改。")
                                .size(11.5)
                                .color(theme::MUTED),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "授权状态：{} · 开源协议 MIT",
                                crate::license::GATING_ENABLED.then(|| "已启用门控").unwrap_or("全功能免费")
                            ))
                            .size(11.5)
                            .color(theme::MUTED),
                        );
                        ui.add_space(12.0);
                    });

                if want_save {
                    if let Some(draft) = self.settings_draft.take() {
                        match crate::service::update_settings(&self.state, draft) {
                            Ok(_) => self.notify("设置已保存"),
                            Err(e) => self.notify(format!("保存失败：{e}")),
                        }
                    }
                    self.close_panel();
                }
                if want_cancel {
                    self.close_panel();
                }
            });
    }


    // ─────────────────────────── 全文搜索 ───────────────────────────

    fn show_search_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("search-panel")
            .exact_size(560.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::same(14)))
            .show(ui, |ui| {
                panel_header(ui, "全文搜索", "", || self.close_panel());

                let building = self.state.search_building.load(std::sync::atomic::Ordering::SeqCst);

                // 输入框（打开时聚焦）
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.search.q)
                        .hint_text("搜索文件内容与文件名，支持中文（二元组切分）")
                        .desired_width(f32::INFINITY),
                );
                // 只抢一次焦点：每帧抢会顺带 interrupt_ime()，
                // 中文（拼音）会因为组合被逐帧重置而打不进去。
                if self.search.focus_pending {
                    resp.request_focus();
                    self.search.focus_pending = false;
                }

                // 防抖 180ms 查询
                if resp.changed() {
                    self.search.typed_at = Some(Instant::now());
                }
                if self
                    .search
                    .typed_at
                    .is_some_and(|t| t.elapsed().as_millis() >= 180)
                {
                    self.search.typed_at = None;
                    let q = self.search.q.clone();
                    match crate::service::search_query(&self.state, &q, None) {
                        Ok(hits) => self.search.hits = hits,
                        Err(_) => self.search.hits.clear(),
                    }
                    ui.ctx().request_repaint();
                }

                ui.add_space(4.0);

                if !self.search.report.built {
                    ui.label(
                        egui::RichText::new("索引只存在内存里，锁库即清空；不解密就搜不到内容。")
                            .size(11.5)
                            .color(theme::FAINT),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let label = if building { "建立中…" } else { "建立索引" };
                        if widgets::primary_button(ui, label).clicked() && !building {
                            if let Err(e) = crate::service::search_build(&self.state, ui.ctx().clone()) {
                                self.notify(format!("建索引失败：{e}"));
                            }
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        let mut line = format!("索引 {} 个文件", self.search.report.docs);
                        if self.search.report.truncated {
                            line.push_str("（已达上限）");
                        }
                        ui.label(egui::RichText::new(line).size(11.5).color(theme::FAINT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            
                            if widgets::ghost_button(ui, if building { "建立中…" } else { "重建" }).clicked()
                                && !building
                            {
                                let _ = crate::service::search_build(&self.state, ui.ctx().clone());
                            }
                        });
                    });

                // 底部说明条先占位
                egui::Panel::bottom("search-footer")
                    .exact_size(30.0)
                    .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 4)))
                    .show_inside(ui, |ui| {
                        ui.label(
                            egui::RichText::new("索引不落盘、不联网。只索引 1 MB 以内的文本类文件，其余按文件名匹配。")
                                .size(11.0)
                                .color(theme::FAINT),
                        );
                    });

                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        if self.search.q.trim().is_empty() {
                            return;
                        }
                        if self.search.hits.is_empty() {
                            ui.add_space(12.0);
                            ui.vertical_centered(|ui| {
                                ui.label(egui::RichText::new("没有命中").size(12.5).color(theme::FAINT));
                            });
                            return;
                        }
                        let q = self.search.q.to_lowercase();
                        for hit in self.search.hits.clone() {
                            let hit_ui = egui::Frame::new()
                                .fill(theme::PANEL)
                                .inner_margin(egui::Margin::symmetric(6, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        widgets::icon(
                                            ui.painter(),
                                            ui.cursor().left_center() + egui::Vec2::new(8.0, 0.0),
                                            Icon::File,
                                            theme::FAINT,
                                            14.0,
                                        );
                                        ui.add_space(18.0);
                                        ui.vertical(|ui| {
                                            ui.label(
                                                egui::RichText::new(hit.name.as_str())
                                                    .size(13.0)
                                                    .color(theme::TEXT),
                                            );
                                            ui.add(rich_snippet(&hit.snippet, &q));
                                        });
                                    });
                                    let _ = hit_ui_placeholder();
                                })
                                .response;
                            if hit_ui.clicked() {
                                let id = hit.id.clone();
                                self.open_by_id(&id);
                            }
                            ui.add_space(2.0);
                        }
                    });
                }

            });
    }
}


/// 把命中片段里的查询词高亮。
fn rich_snippet(snippet: &str, q: &str) -> egui::Label {
    use egui::text::{LayoutJob, TextFormat};
    use egui::FontId;

    let mut job = LayoutJob::default();
    let normal = TextFormat::simple(FontId::proportional(12.0), theme::MUTED);
    let marked = TextFormat {
        background: egui::Color32::from_rgb(0xfd, 0xf0, 0xc8),
        ..TextFormat::simple(FontId::proportional(12.0), theme::TEXT)
    };

    let lower = snippet.to_lowercase();
    let mut pos = 0usize;
    while let Some(found) = lower[pos..].find(q) {
        let start = pos + found;
        let end = start + q.len();
        if !snippet.is_char_boundary(start) || !snippet.is_char_boundary(end) {
            break;
        }
        if start > pos {
            job.append(&snippet[pos..start], 0.0, normal.clone());
        }
        job.append(&snippet[start..end], 0.0, marked.clone());
        pos = end;
    }
    if pos < snippet.len() {
        job.append(&snippet[pos..], 0.0, normal);
    }
    egui::Label::new(job)
}

fn panel_header(ui: &mut egui::Ui, title: &str, sub: &str, close: impl FnOnce()) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).size(15.0).color(theme::TEXT).strong());
        if !sub.is_empty() {
            ui.label(egui::RichText::new(sub).size(11.5).color(theme::FAINT));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::icon_button(ui, Icon::X, "关闭").clicked() {
                close();
            }
        });
    });
    ui.separator();
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(2.0);
    ui.label(egui::RichText::new(title).size(12.5).color(theme::ACCENT).strong());
    ui.separator();
}

/// 设置项左列宽度：标题 + 灰色说明。
const SETTING_LABEL_W: f32 = 196.0;

/// 一行设置：左列固定宽度放标题和说明（自动换行），右列放控件（靠右、垂直居中）。
/// 之前调用方先画控件、这里再补标签，控件和标签会上下错开成两行；
/// 现在左标签、右控件在同一行，控件不会和别的文字叠在一起。
fn setting_row(
    ui: &mut egui::Ui,
    label: &str,
    desc: &str,
    add_control: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_width(SETTING_LABEL_W);
            ui.label(egui::RichText::new(label).size(13.0).color(theme::TEXT));
            if !desc.is_empty() {
                ui.add(
                    egui::Label::new(egui::RichText::new(desc).size(11.0).color(theme::FAINT))
                        .wrap(),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            add_control(ui);
        });
    });
    ui.add_space(8.0);
}

/// 说明型设置行：只有标题和说明，没有控件；长路径和提示语占满整行宽度并自动换行。
fn setting_note(ui: &mut egui::Ui, label: &str, desc: &str) {
    ui.label(egui::RichText::new(label).size(13.0).color(theme::TEXT));
    if !desc.is_empty() {
        ui.add(egui::Label::new(egui::RichText::new(desc).size(11.0).color(theme::FAINT)).wrap());
    }
    ui.add_space(8.0);
}

fn hit_ui_placeholder() {}
