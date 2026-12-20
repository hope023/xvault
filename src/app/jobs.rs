//! 耗时的导入/导出任务：后台线程 + 转圈进度 + 取消。
//!
//! 这两件事以前都在 UI 线程里同步跑：几千个文件就是几秒到几十秒的假死，
//! 中途连「转圈」都画不出来。现在加密/解密都在库锁之外做，
//! 索引只在登记条目时短锁写入，界面全程能动，进度条跟着后台的回报走。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout};

use super::theme;
use super::widgets;
use super::App;
use crate::service::{self, EntryView, TaskProgress};

/// 后台线程发回的消息。
pub enum JobMsg {
    Progress(TaskProgress),
    Done { text: String },
}

pub struct Job {
    /// 「正在导入」/「正在导出」
    pub verb: &'static str,
    /// 任务对象：导入时是文件名或「N 项」，导出时是条目名
    pub what: String,
    pub progress: TaskProgress,
    pub cancel: Arc<AtomicBool>,
    /// 已经点过取消，等后台收尾
    pub cancelling: bool,
    pub rx: Receiver<JobMsg>,
    pub started: Instant,
}

/// 进度回报的节流间隔：太密会把通道和重绘刷爆，太疏进度条又像卡住。
const REPORT_EVERY: Duration = Duration::from_millis(40);

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

/// 自绘的细进度条（6px）。
///
/// 不用 `ProgressBar` 是为了把计数文字放到条下面单独一行：左侧栏只有三百来像素，
/// 文字压在条上会糊成一片。总量未知时画一段来回跑的滑块——它就是「转圈」的另一种形态。
fn task_bar(ui: &mut egui::Ui, frac: Option<f32>) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 6.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let radius = egui::CornerRadius::same(3);
    ui.painter().rect_filled(rect, radius, theme::LINE);
    match frac {
        Some(f) => {
            let f = f.clamp(0.0, 1.0);
            if f > 0.0 {
                let mut fill = rect;
                fill.set_width((rect.width() * f).clamp(6.0, rect.width()));
                ui.painter().rect_filled(fill, radius, theme::ACCENT);
            }
        }
        None => {
            let t = ui.input(|i| i.time) as f32;
            let phase = (t * 0.5).fract();
            let seg = (rect.width() * 0.32).max(24.0);
            let x = rect.left() + (rect.width() + seg) * phase - seg;
            let l = x.max(rect.left());
            let r = (x + seg).min(rect.right());
            if r - l > 1.0 {
                let chunk = egui::Rect::from_min_max(
                    egui::pos2(l, rect.top()),
                    egui::pos2(r, rect.bottom()),
                );
                ui.painter().rect_filled(chunk, radius, theme::ACCENT);
            }
            // 滑块要一直跑到总量数出来为止
            ui.ctx().request_repaint();
        }
    }
}

fn import_summary(out: &service::ImportOutcome) -> String {
    if out.cancelled {
        return format!("已取消导入（已导入 {} 项）", out.imported);
    }
    if out.errors.is_empty() {
        format!("已加密导入 {} 项 · 原文件未删除", out.imported)
    } else {
        let first = clip(out.errors.first().map(String::as_str).unwrap_or(""), 60);
        format!(
            "已加密导入 {} 项 · {} 个失败（{first}）",
            out.imported,
            out.errors.len()
        )
    }
}

fn export_summary(out: &service::ExportOutcome, folder: bool) -> String {
    let dest = out.dest.display().to_string();
    if out.cancelled {
        return format!("已取消导出（已写出 {} 个文件）", out.files);
    }
    if !out.errors.is_empty() {
        let first = clip(out.errors.first().map(String::as_str).unwrap_or(""), 60);
        return format!(
            "已导出 {} 个文件 · {} 个失败（{first}）",
            out.files,
            out.errors.len()
        );
    }
    if folder {
        format!(
            "已导出 {} 个文件（{}）到 {}",
            out.files,
            widgets::fmt_size(out.bytes),
            dest
        )
    } else {
        format!("已解密导出到 {dest}")
    }
}

impl App {
    /// 是否有耗时任务在跑（导入 / 导出）。
    pub fn job_running(&self) -> bool {
        self.job.is_some()
    }

    /// 导入文件/文件夹：一次可以多个，全部在后台做。
    pub fn start_import(&mut self, paths: Vec<String>) {
        let paths: Vec<String> = paths
            .into_iter()
            .filter(|p| !p.trim().is_empty())
            .collect();
        if paths.is_empty() {
            return;
        }
        if self.job.is_some() {
            self.notify("已有导入或导出在进行，等它结束再试");
            return;
        }

        let what = if paths.len() == 1 {
            Path::new(&paths[0])
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| paths[0].clone())
        } else {
            format!("{} 项", paths.len())
        };
        let parent = self.parent.clone();
        let state = Arc::clone(&self.state);
        let ctx = self.ctx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();

        let c = Arc::clone(&cancel);
        let tx_done = tx.clone();
        let ctx2 = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("xvault-import".into())
            .spawn(move || {
                let mut last = Instant::now();
                let mut sink = |p: TaskProgress| {
                    if p.scanning || last.elapsed() >= REPORT_EVERY {
                        last = Instant::now();
                        let _ = tx.send(JobMsg::Progress(p));
                        ctx.request_repaint();
                    }
                };
                let text = match service::import_paths_task(&state, &paths, &parent, &c, &mut sink) {
                    Ok(out) => import_summary(&out),
                    Err(e) => format!("导入失败：{e}"),
                };
                let _ = tx_done.send(JobMsg::Done { text });
                ctx2.request_repaint();
            });

        match spawned {
            Ok(_) => {
                self.job = Some(Job {
                    verb: "正在导入",
                    what,
                    progress: TaskProgress { scanning: true, ..Default::default() },
                    cancel,
                    cancelling: false,
                    rx,
                    started: Instant::now(),
                });
            }
            Err(e) => self.notify(format!("无法启动导入线程：{e}")),
        }
    }

    /// 导出：文件走「另存为」，文件夹选一个目录整棵树搬出去。
    pub fn start_export(&mut self, e: EntryView) {
        if self.job.is_some() {
            self.notify("已有导入或导出在进行，等它结束再试");
            return;
        }
        if e.deleted_at.is_some() {
            self.notify("回收站里的内容不能导出，先恢复再导出");
            return;
        }

        let folder = e.kind == "dir";
        let dest = if folder {
            match rfd::FileDialog::new()
                .set_title(format!("把「{}」导出到哪个目录", e.name))
                .pick_folder()
            {
                Some(p) => p,
                None => return,
            }
        } else {
            match rfd::FileDialog::new()
                .set_title("解密导出到本地")
                .set_file_name(&e.name)
                .save_file()
            {
                Some(p) => p,
                None => return,
            }
        };

        let state = Arc::clone(&self.state);
        let ctx = self.ctx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let id = e.id.clone();

        let c = Arc::clone(&cancel);
        let tx_done = tx.clone();
        let ctx2 = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("xvault-export".into())
            .spawn(move || {
                let mut last = Instant::now();
                let mut sink = |p: TaskProgress| {
                    if p.scanning || last.elapsed() >= REPORT_EVERY {
                        last = Instant::now();
                        let _ = tx.send(JobMsg::Progress(p));
                        ctx.request_repaint();
                    }
                };
                let text = if folder {
                    match service::export_folder_to(&state, &id, &dest, &c, &mut sink) {
                        Ok(out) => export_summary(&out, true),
                        Err(err) => format!("导出失败：{err}"),
                    }
                } else {
                    match service::export_file_to(&state, &id, &dest, &c, &mut sink) {
                        Ok(out) => export_summary(&out, false),
                        Err(err) => format!("导出失败：{err}"),
                    }
                };
                let _ = tx_done.send(JobMsg::Done { text });
                ctx2.request_repaint();
            });

        match spawned {
            Ok(_) => {
                self.job = Some(Job {
                    verb: "正在导出",
                    what: e.name.clone(),
                    progress: TaskProgress::default(),
                    cancel,
                    cancelling: false,
                    rx,
                    started: Instant::now(),
                });
            }
            Err(err) => self.notify(format!("无法启动导出线程：{err}")),
        }
    }

    /// 每帧收一次后台进度；任务收尾时弹提示并刷新列表。
    pub fn poll_job(&mut self) {
        let Some(job) = self.job.as_mut() else { return };
        let mut done: Option<String> = None;
        loop {
            match job.rx.try_recv() {
                Ok(JobMsg::Progress(p)) => job.progress = p,
                Ok(JobMsg::Done { text }) => {
                    done = Some(text);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = Some("后台任务意外中断".into());
                    break;
                }
            }
        }
        if let Some(text) = done {
            self.job = None;
            self.notify(text);
            self.need_list = true;
            self.need_status = true;
            // 库内容可能变了（导入会新增条目），查重结论作废
            self.invalidate_duplicates();
        }
    }

    /// 文件列表工具行下面的任务条：转圈 + 进度 + 取消。
    pub fn show_job_strip(&mut self, ui: &mut egui::Ui) {
        let Some(job) = self.job.as_mut() else { return };
        let mut cancel_clicked = false;

        egui::Frame::new()
            .fill(theme::ACCENT_SOFT)
            .stroke(egui::Stroke::new(1.0, theme::ACCENT_LINE))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(9, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                // 第一行：转圈 + 任务名 + 取消
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        egui::RichText::new(format!(
                            "{}「{}」",
                            job.verb,
                            clip(&job.what, 14)
                        ))
                        .size(12.0)
                        .color(theme::TEXT)
                        .strong(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if job.cancelling { "正在停止…" } else { "取消" };
                        let btn = egui::Button::new(
                            egui::RichText::new(label)
                                .size(11.5)
                                .color(if job.cancelling { theme::FAINT } else { theme::MUTED }),
                        )
                        .fill(theme::PANEL)
                        .corner_radius(egui::CornerRadius::same(6));
                        if ui.add_enabled(!job.cancelling, btn).clicked() {
                            cancel_clicked = true;
                        }
                    });
                });

                // 第二行：进度条（总量未知时是一段来回跑的滑块）
                let p = &job.progress;
                task_bar(ui, p.frac());

                // 第三行：计数 / 体积 / 用时；再下面一行是当前文件
                let secs = job.started.elapsed().as_secs();
                let counts = if p.scanning {
                    "正在清点文件…".to_string()
                } else {
                    format!(
                        "{} / {} 项 · {} / {} · 已用 {secs} 秒",
                        p.done_items,
                        p.total_items,
                        widgets::fmt_size(p.done_bytes),
                        widgets::fmt_size(p.total_bytes)
                    )
                };
                ui.label(
                    egui::RichText::new(counts)
                        .size(11.0)
                        .color(theme::MUTED),
                );
                if !p.scanning && !p.current.is_empty() {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(clip(&p.current, 22))
                                .size(11.0)
                                .color(theme::FAINT),
                        )
                        .wrap_mode(egui::TextWrapMode::Truncate),
                    );
                }

                // 点取消后不能马上丢掉 rx：后台还要把这一段收尾
                // （已加密的条目得登记、索引得落盘）
                if job.cancelling {
                    ui.ctx().request_repaint_after(Duration::from_millis(120));
                }
            });

        if cancel_clicked {
            job.cancel.store(true, Ordering::SeqCst);
            job.cancelling = true;
        }
    }

    /// 状态栏里的精简提示（左侧栏收起时也能看到进度）。
    pub fn show_job_status(&self, ui: &mut egui::Ui) {
        let Some(job) = &self.job else { return };
        ui.spinner();
        // 状态栏只有一行，名字留给列表里的任务条，这里只报动作和百分比
        let text = match (job.progress.scanning, job.progress.frac()) {
            (false, Some(f)) => format!("{} {:.0}%", job.verb, f * 100.0),
            _ => format!("{}…", job.verb),
        };
        ui.label(egui::RichText::new(text).size(12.0).color(theme::ACCENT));
    }
}
