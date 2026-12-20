//! 阅读模式：txt 小说分章 / md 轻量排版 / 字号调节。
//!
//! 编辑模式仍然沿用原来的等宽 TextEdit；切成阅读模式后按「章/节」分段渲染，
//! 一屏只排版一段正文，几 MB 的小说也不会每帧重排全文。

use eframe::egui::{self, Align, Color32, FontId, Layout, RichText, Stroke, TextFormat};

use super::theme;
use super::widgets;
use super::App;

pub const FONT_MIN: f32 = 12.0;
pub const FONT_MAX: f32 = 30.0;
pub const FONT_DEFAULT: f32 = 17.0;

/// 没有章节标题的纯文本，按这个字符数切成「节」
const CHUNK_CHARS: usize = 4000;
/// 正文栏最大宽度：窗口再宽也不把一行拉太长
const READ_WIDTH: f32 = 720.0;
/// 正文颜色（比标题的墨色略浅，长时间阅读不刺眼）
const BODY: Color32 = Color32::from_rgb(0x2f, 0x2f, 0x29);
const CODE_BG: Color32 = Color32::from_rgb(0xed, 0xed, 0xe8);

/// 阅读相关的界面状态。跟随 App 存活，换文件时只重置解析结果和章节位置，
/// 字号、目录开合这些偏好保留。
pub struct ReaderState {
    pub doc_id: String,
    pub doc: Option<ParsedDoc>,
    /// 解析时正文的字节长度，用来判断编辑后缓存是否过期
    pub parsed_len: usize,
    pub cur: usize,
    /// 字号；0 表示还没从设置里读过
    pub font: f32,
    pub outline: bool,
    /// 下一帧把阅读区滚回顶部（换章时用）
    pub scroll_top: bool,
    /// 测试用：上一帧正文的实际滚动偏移
    #[cfg(test)]
    pub last_offset_y: f32,
}

impl Default for ReaderState {
    fn default() -> Self {
        Self {
            doc_id: String::new(),
            doc: None,
            parsed_len: 0,
            cur: 0,
            font: 0.0,
            outline: true,
            scroll_top: true,
            #[cfg(test)]
            last_offset_y: 0.0,
        }
    }
}

/// 一段（章/节）：正文在原文里的字节区间。
#[derive(Clone)]
pub struct Section {
    pub title: String,
    /// 正文起点。txt 的章节标题行在它之前（标题单独画）；md 的标题行就是正文第一行。
    pub start: usize,
    pub end: usize,
}

pub struct ParsedDoc {
    pub sections: Vec<Section>,
    pub markdown: bool,
    /// 识别到章节标题（决定量词「章」和首行缩进）
    pub novel: bool,
    pub indent: bool,
}

pub fn is_markdown(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    ext == "md" || ext == "markdown"
}

// ─────────────────────────── 解析 ───────────────────────────

pub fn parse_document(name: &str, text: &str) -> ParsedDoc {
    if is_markdown(name) {
        parse_markdown(text)
    } else {
        parse_text(text)
    }
}

fn lines_with_offsets(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        out.push((pos, line));
        pos += line.len();
    }
    out
}

fn is_cn_number(c: char) -> bool {
    "零〇一二三四五六七八九十百千万两壹贰叁肆伍陆柒捌玖拾佰仟".contains(c)
}

/// 「第 12 章」「第三回」「第一卷」这类。行本身要够短（调用方限制），
/// 且「第」后面必须紧跟数字/中文数字，再接章回卷等量词。
fn numbered_heading(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('第') else { return false };
    let mut idx = 0;
    let mut saw = false;
    for (i, c) in rest.char_indices() {
        if c.is_ascii_digit() || is_cn_number(c) {
            saw = true;
            idx = i + c.len_utf8();
        } else {
            break;
        }
    }
    if !saw {
        return false;
    }
    // 「第 12 章」允许中间有空格
    let tail = rest[idx..].trim_start_matches([' ', '\u{3000}']);
    matches!(
        tail.chars().next(),
        Some('章' | '回' | '节' | '卷' | '部' | '集' | '篇' | '话')
    )
}

fn named_heading(s: &str) -> bool {
    const NAMED: &[&str] = &[
        "楔子", "序章", "序言", "引子", "前言", "后记", "尾声", "终章", "大结局", "番外",
        "完本感言", "作者的话", "内容简介",
    ];
    if NAMED.iter().any(|p| s.starts_with(p)) {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("chapter") {
        let rest = rest.trim_start();
        return rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || "ivxlcdm".contains(c));
    }
    false
}

fn detect_chapter(line: &str) -> bool {
    let t = line.trim().trim_start_matches('\u{feff}').trim();
    if t.is_empty() || t.chars().count() > 42 {
        return false;
    }
    // 有的 txt 章节行前面带「正文」两个字
    let t = t.strip_prefix("正文").map(str::trim_start).unwrap_or(t);
    if t.is_empty() {
        return false;
    }
    numbered_heading(t) || named_heading(t)
}

fn parse_text(text: &str) -> ParsedDoc {
    let mut heads: Vec<(usize, usize, String)> = Vec::new(); // (标题行起点, 正文起点, 标题)
    for (start, line) in lines_with_offsets(text) {
        if detect_chapter(line) {
            heads.push((start, start + line.len(), clean_title(line.trim())));
        }
    }
    if heads.is_empty() {
        return ParsedDoc {
            sections: chunk_sections(text),
            markdown: false,
            novel: false,
            indent: false,
        };
    }
    let mut sections = Vec::new();
    if !text[..heads[0].0].trim().is_empty() {
        sections.push(Section {
            title: "卷首".into(),
            start: 0,
            end: heads[0].0,
        });
    }
    for (i, h) in heads.iter().enumerate() {
        let end = heads.get(i + 1).map(|n| n.0).unwrap_or(text.len());
        sections.push(Section {
            title: h.2.clone(),
            start: h.1,
            end,
        });
    }
    ParsedDoc {
        sections,
        markdown: false,
        novel: true,
        indent: wants_indent(text),
    }
}

/// md 的 ATX 标题：井号加空格开头。必须井号后面有空白。
fn md_heading(line: &str) -> Option<(usize, String)> {
    let t = line.trim_start();
    let level = t.chars().take_while(|c| *c == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &t[level..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    if title.is_empty() {
        return None;
    }
    Some((level, clean_title(title)))
}

fn parse_markdown(text: &str) -> ParsedDoc {
    let mut heads: Vec<(usize, usize, String)> = Vec::new(); // (行起点, 级别, 标题)
    let mut fence = false;
    for (start, line) in lines_with_offsets(text) {
        let t = line.trim_start();
        if t.starts_with("\u{60}\u{60}\u{60}") || t.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        if let Some((level, title)) = md_heading(line) {
            heads.push((start, level, title));
        }
    }
    if heads.is_empty() {
        return ParsedDoc {
            sections: chunk_sections(text),
            markdown: true,
            novel: false,
            indent: false,
        };
    }
    // 按最外层标题切章。常见 md 书是「# 书名 + 多个 ## 章」：
    // 一级标题只有一个时降到下一级切，否则整本书会变成一节。
    let min_level = heads.iter().map(|h| h.1).min().unwrap_or(1);
    let mut split_level = min_level;
    if heads.iter().filter(|h| h.1 == min_level).count() == 1 {
        if let Some(next) = heads
            .iter()
            .map(|h| h.1)
            .filter(|l| *l > min_level)
            .min()
        {
            if heads.iter().filter(|h| h.1 == next).count() > 1 {
                split_level = next;
            }
        }
    }
    let tops: Vec<&(usize, usize, String)> =
        heads.iter().filter(|h| h.1 == split_level).collect();
    let mut sections = Vec::new();
    if !text[..tops[0].0].trim().is_empty() {
        let title = if split_level != min_level {
            heads
                .iter()
                .find(|h| h.1 == min_level)
                .map(|h| h.2.clone())
                .unwrap_or_else(|| "开头".into())
        } else {
            "开头".into()
        };
        sections.push(Section {
            title,
            start: 0,
            end: tops[0].0,
        });
    }
    for (i, h) in tops.iter().enumerate() {
        let end = tops.get(i + 1).map(|n| n.0).unwrap_or(text.len());
        sections.push(Section {
            title: h.2.clone(),
            start: h.0,
            end,
        });
    }
    ParsedDoc {
        sections,
        markdown: true,
        novel: false,
        indent: false,
    }
}

fn chunk_sections(text: &str) -> Vec<Section> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = 0;
    for (pos, line) in lines_with_offsets(text) {
        let n = line.chars().count();
        if chars + n > CHUNK_CHARS && pos > start {
            out.push(Section {
                title: format!("第 {} 节", out.len() + 1),
                start,
                end: pos,
            });
            start = pos;
            chars = 0;
        }
        chars += n;
    }
    if start < text.len() || out.is_empty() {
        out.push(Section {
            title: format!("第 {} 节", out.len() + 1),
            start,
            end: text.len(),
        });
    }
    if out.len() == 1 {
        out[0].title.clear();
    }
    out
}

/// 去掉 md 行内标记，标题在目录里要干净的文字
fn clean_title(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if rest.starts_with("**") || rest.starts_with("__") || rest.starts_with("~~") {
            i += 2;
            continue;
        }
        if rest.starts_with('\u{60}') {
            i += 1;
            continue;
        }
        if rest.starts_with('[') {
            if let Some((label, used)) = md_link(rest) {
                out.push_str(label);
                i += used;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out.trim().to_string()
}

/// 中文比例够高才做首行缩进（英文/代码不加）
fn wants_indent(text: &str) -> bool {
    let sample: String = text.chars().take(20_000).collect();
    let total = sample.chars().filter(|c| !c.is_whitespace()).count();
    if total == 0 {
        return false;
    }
    let cjk = sample.chars().filter(|c| is_cjk(*c)).count();
    cjk * 5 > total // > 20%
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x9fff | 0xf900..=0xfaff | 0x3000..=0x303f | 0xff00..=0xffef
    )
}

// ─────────────────────────── 界面 ───────────────────────────

impl App {
    /// 顶部工具条。放在检查器正文的顶部，编辑/阅读两种模式都显示。
    pub fn reader_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("editor-toolbar")
            .exact_size(36.0)
            .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(0, 5)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    self.ensure_reader_font();
                    let edit = ui.selectable_label(!self.reader_on, RichText::new("编辑").size(12.0));
                    if edit.clicked() {
                        self.reader_on = false;
                    }
                    let read = ui.selectable_label(self.reader_on, RichText::new("阅读").size(12.0));
                    if read.clicked() {
                        if !self.reader_on {
                            self.reader_on = true;
                            // 编辑过的话缓存作废，下一帧重新分章
                            self.reader.doc = None;
                            self.reader.scroll_top = true;
                        }
                        if self.privacy_on {
                            self.exit_privacy_mode();
                        }
                    }
                    if !self.reader_on {
                        return;
                    }

                    ui.separator();
                    if widgets::ghost_button(ui, "A-")
                        .on_hover_text("缩小字号")
                        .clicked()
                    {
                        self.bump_font(-1.0);
                    }
                    ui.label(
                        RichText::new(format!("{}", self.reader.font.round().max(0.0) as i32))
                            .size(12.0)
                            .color(theme::MUTED),
                    );
                    if widgets::ghost_button(ui, "A+")
                        .on_hover_text("放大字号")
                        .clicked()
                    {
                        self.bump_font(1.0);
                    }

                    let (nsec, novel) = self
                        .reader
                        .doc
                        .as_ref()
                        .map(|d| (d.sections.len(), d.novel))
                        .unwrap_or((0, false));
                    if nsec > 1 {
                        ui.separator();
                        if ui
                            .selectable_label(self.reader.outline, RichText::new("目录").size(12.0))
                            .clicked()
                        {
                            self.reader.outline = !self.reader.outline;
                        }
                        let unit = if novel { "章" } else { "节" };
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::ghost_button(ui, &format!("下一{unit}")).clicked() {
                                self.step_chapter(1, nsec);
                            }
                            ui.label(
                                RichText::new(format!(
                                    "{} / {}",
                                    self.reader.cur.min(nsec - 1) + 1,
                                    nsec
                                ))
                                .size(11.5)
                                .color(theme::FAINT),
                            );
                            if widgets::ghost_button(ui, &format!("上一{unit}")).clicked() {
                                self.step_chapter(-1, nsec);
                            }
                        });
                    }
                });
            });
    }

    /// 阅读主体：目录 + 正文（或只有正文）。
    pub fn show_reader(&mut self, ui: &mut egui::Ui) {
        self.ensure_reader_doc();
        self.ensure_reader_font();
        // doc 先取出来，正文渲染只借用局部变量，避免嵌套借用 self
        let Some(doc) = self.reader.doc.take() else { return };
        let Some(text) = self.editor.as_ref().map(|ed| ed.text.as_str()) else {
            self.reader.doc = Some(doc);
            return;
        };
        let cur = self.reader.cur.min(doc.sections.len().saturating_sub(1));
        let size = self.reader.font;
        let outline = self.reader.outline;
        // 只在换章后的第一帧把滚动位置归零；不清掉的话每帧都会强制回顶，正文拖不动
        let jump = self.reader.scroll_top;
        self.reader.scroll_top = false;
        let mut clicked: Option<usize> = None;
        #[cfg(test)]
        let mut offset_y = 0.0f32;

        let full_h = ui.available_height();
        ui.horizontal_top(|ui| {
            if outline && doc.sections.len() > 1 {
                ui.allocate_ui_with_layout(
                    egui::vec2(170.0, full_h),
                    Layout::top_down(Align::LEFT),
                    |ui| outline_list(ui, &doc, cur, &mut clicked),
                );
                ui.separator();
            }

            let mut area = egui::ScrollArea::vertical()
                .id_salt("reader-body")
                .auto_shrink([false, false]);
            if jump {
                area = area.vertical_scroll_offset(0.0);
            }
            let _out = area.show(ui, |ui| {
                let avail = ui.available_width();
                let col = avail.min(READ_WIDTH);
                let pad = ((avail - col) * 0.5).max(0.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(pad);
                    ui.vertical(|ui| {
                        ui.set_width(col);
                        ui.add_space(size * 0.7);
                        let sec = &doc.sections[cur];
                        if doc.markdown {
                            render_markdown_body(ui, text, sec, size, col);
                        } else {
                            render_text_body(ui, text, sec, &doc, size, col);
                        }
                        ui.add_space(size * 1.5);
                        let unit = if doc.novel { "章" } else { "节" };
                        ui.horizontal(|ui| {
                            if cur > 0
                                && widgets::ghost_button(ui, &format!("← 上一{unit}")).clicked()
                            {
                                clicked = Some(cur - 1);
                            }
                            if cur + 1 < doc.sections.len()
                                && widgets::ghost_button(ui, &format!("下一{unit} →")).clicked()
                            {
                                clicked = Some(cur + 1);
                            }
                        });
                        ui.add_space(24.0);
                    });
                });
            });
            #[cfg(test)]
            {
                offset_y = _out.state.offset().y;
            }
        });

        self.reader.cur = clicked.unwrap_or(cur).min(doc.sections.len().saturating_sub(1));
        if clicked.is_some() {
            self.reader.scroll_top = true;
        }
        #[cfg(test)]
        {
            self.reader.last_offset_y = offset_y;
        }
        self.reader.doc = Some(doc);
    }

    fn step_chapter(&mut self, delta: i32, total: usize) {
        if total == 0 {
            return;
        }
        let cur = self.reader.cur.min(total - 1) as i32;
        let next = (cur + delta).clamp(0, total as i32 - 1) as usize;
        if next != self.reader.cur {
            self.reader.cur = next;
            self.reader.scroll_top = true;
        }
    }

    fn bump_font(&mut self, delta: f32) {
        self.ensure_reader_font();
        let f = (self.reader.font + delta).clamp(FONT_MIN, FONT_MAX);
        if (f - self.reader.font).abs() < 0.01 {
            return;
        }
        self.reader.font = f;
        // 字号存进加密索引里的设置，重开应用也记得
        if let Ok(mut s) = crate::service::get_settings(&self.state) {
            s.reader_font_size = f;
            if let Ok(saved) = crate::service::update_settings(&self.state, s) {
                if let Some(d) = self.settings_draft.as_mut() {
                    d.reader_font_size = saved.reader_font_size;
                }
            }
        }
    }

    fn ensure_reader_font(&mut self) {
        if self.reader.font > 0.0 {
            return;
        }
        self.reader.font = crate::service::get_settings(&self.state)
            .map(|s| s.reader_font_size)
            .unwrap_or(FONT_DEFAULT)
            .clamp(FONT_MIN, FONT_MAX);
    }

    fn ensure_reader_doc(&mut self) {
        let Some(id) = self.selected.as_ref().map(|s| s.id.clone()) else { return };
        let Some(name) = self.selected.as_ref().map(|s| s.name.clone()) else { return };
        let Some(ed) = self.editor.as_ref() else { return };
        let stale = self.reader.doc_id != id
            || self.reader.doc.is_none()
            || self.reader.parsed_len != ed.text.len();
        if !stale {
            return;
        }
        let doc = parse_document(&name, &ed.text);
        self.reader.parsed_len = ed.text.len();
        if self.reader.doc_id != id {
            self.reader.cur = 0;
            self.reader.scroll_top = true;
        }
        self.reader.doc_id = id;
        self.reader.cur = self
            .reader
            .cur
            .min(doc.sections.len().saturating_sub(1));
        self.reader.doc = Some(doc);
    }
}

fn outline_list(ui: &mut egui::Ui, doc: &ParsedDoc, cur: usize, clicked: &mut Option<usize>) {
    ui.spacing_mut().item_spacing.y = 2.0;
    let height = ui.available_height();
    egui::ScrollArea::vertical()
        .id_salt("reader-outline")
        .max_height(height)
        .auto_shrink([false, false])
        .show_rows(ui, 26.0, doc.sections.len(), |ui, range| {
            for i in range {
                let sec = &doc.sections[i];
                let title = if sec.title.is_empty() { "（无标题）" } else { sec.title.as_str() };
                let text = RichText::new(truncate_chars(title, 12)).size(12.0);
                let resp = ui.add_sized(
                    [ui.available_width(), 24.0],
                    egui::Button::selectable(i == cur, text),
                );
                let resp = resp.on_hover_text(truncate_chars(title, 60));
                if resp.clicked() {
                    *clicked = Some(i);
                }
            }
        });
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ─────────────────────────── txt 正文 ───────────────────────────

fn render_text_body(
    ui: &mut egui::Ui,
    text: &str,
    sec: &Section,
    doc: &ParsedDoc,
    size: f32,
    width: f32,
) {
    if doc.novel && !sec.title.is_empty() {
        let tsize = (size * 1.32).max(19.0);
        ui.vertical_centered(|ui| {
            ui.add(egui::Label::new(simple_job(&sec.title, tsize, theme::TEXT, width)));
        });
        ui.add_space(size * 0.9);
    }
    let body = text.get(sec.start..sec.end).unwrap_or("");
    let paras = paragraphs(body, doc.indent);
    for p in paras {
        ui.add(egui::Label::new(simple_job(&p, size, BODY, width)));
        ui.add_space(size * 0.45);
    }
}

/// 把一段正文切成自然段。两种常见排版都照顾：
/// - 一行一段（中文小说，绝大多数行以句末标点结尾）→ 每行一段；
/// - 按宽度硬换行（无空行）→ 连续行合并成段，空行分段。
fn paragraphs(body: &str, indent: bool) -> Vec<String> {
    let raw: Vec<&str> = body.lines().map(|l| l.trim_end_matches('\r')).collect();
    let nonempty: Vec<&str> = raw.iter().copied().filter(|l| !l.trim().is_empty()).collect();
    if nonempty.is_empty() {
        return Vec::new();
    }
    let ended = nonempty
        .iter()
        .filter(|l| ends_sentence(l.trim()))
        .count();
    let one_line_each = ended * 2 >= nonempty.len();
    let mut out = Vec::new();
    if one_line_each {
        for l in nonempty {
            out.push(apply_indent(l.trim(), indent));
        }
    } else {
        let mut cur = String::new();
        for l in &raw {
            let t = l.trim();
            if t.is_empty() {
                if !cur.is_empty() {
                    out.push(apply_indent(&cur, indent));
                    cur.clear();
                }
            } else {
                if !cur.is_empty() && needs_space(&cur, t) {
                    cur.push(' ');
                }
                cur.push_str(t);
            }
        }
        if !cur.is_empty() {
            out.push(apply_indent(&cur, indent));
        }
    }
    out
}

fn apply_indent(s: &str, indent: bool) -> String {
    if indent && !s.is_empty() && !s.starts_with(char::is_whitespace) {
        format!("\u{3000}\u{3000}{s}")
    } else {
        s.to_string()
    }
}

fn ends_sentence(s: &str) -> bool {
    matches!(
        s.chars().last(),
        Some('。' | '！' | '？' | '…' | '”' | '’' | '"' | '!' | '?' | '.' | '；' | ';' | '：' | ':')
    )
}

fn needs_space(left: &str, right: &str) -> bool {
    let l = left.chars().last();
    let r = right.chars().next();
    match (l, r) {
        (Some(a), Some(b)) if is_cjk(a) || is_cjk(b) => false,
        _ => true,
    }
}

// ─────────────────────────── md 正文 ───────────────────────────

fn render_markdown_body(
    ui: &mut egui::Ui,
    text: &str,
    sec: &Section,
    size: f32,
    width: f32,
) {
    let body = text.get(sec.start..sec.end).unwrap_or("");
    render_md_lines(ui, body, size, width);
}

fn render_md_lines(ui: &mut egui::Ui, body: &str, size: f32, width: f32) {
    let mut para = String::new();
    let mut code: Option<String> = None;

    for raw in body.lines() {
        let line = raw.trim_end_matches('\r');
        let t = line.trim_start();

        if code.is_some() {
            if t.starts_with("\u{60}\u{60}\u{60}") || t.starts_with("~~~") {
                let src = code.take().unwrap_or_default();
                draw_code(ui, &src, size, width);
            } else if let Some(buf) = code.as_mut() {
                buf.push_str(line);
                buf.push('\n');
            }
            continue;
        }

        if t.starts_with("\u{60}\u{60}\u{60}") || t.starts_with("~~~") {
            flush_para(ui, &mut para, size, width);
            code = Some(String::new());
            continue;
        }
        if line.trim().is_empty() {
            flush_para(ui, &mut para, size, width);
            continue;
        }
        if let Some((level, title)) = md_heading(line) {
            flush_para(ui, &mut para, size, width);
            draw_heading(ui, level, &title, size, width);
            continue;
        }
        if is_rule(t) {
            flush_para(ui, &mut para, size, width);
            ui.add_space(size * 0.5);
            ui.separator();
            ui.add_space(size * 0.5);
            continue;
        }
        if let Some((depth, text)) = bullet_item(line) {
            flush_para(ui, &mut para, size, width);
            draw_bullet(ui, depth, text, size, width);
            continue;
        }
        if let Some((num, text)) = numbered_item(line) {
            flush_para(ui, &mut para, size, width);
            draw_numbered(ui, num, text, size, width);
            continue;
        }
        if let Some(text) = quote_item(line) {
            flush_para(ui, &mut para, size, width);
            draw_quote(ui, text, size, width);
            continue;
        }
        let t = line.trim();
        if !para.is_empty() && needs_space(&para, t) {
            para.push(' ');
        }
        para.push_str(t);
    }
    flush_para(ui, &mut para, size, width);
    if let Some(src) = code {
        draw_code(ui, &src, size, width);
    }
}

fn flush_para(ui: &mut egui::Ui, para: &mut String, size: f32, width: f32) {
    if para.is_empty() {
        return;
    }
    ui.add(egui::Label::new(inline_job(para, size, width)));
    ui.add_space(size * 0.55);
    para.clear();
}

fn is_rule(t: &str) -> bool {
    let t = t.trim();
    let n = t.chars().count();
    n >= 3
        && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*') || t.chars().all(|c| c == '_'))
}

fn bullet_item(line: &str) -> Option<(usize, &str)> {
    let spaces = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
    let t = &line[spaces..];
    let rest = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("+ "))?;
    Some(((spaces / 2).min(3), rest.trim()))
}

fn numbered_item(line: &str) -> Option<(&str, &str)> {
    let spaces = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
    let t = &line[spaces..];
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let rest = &t[digits..];
    let rest = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "))?;
    Some((&t[..digits], rest.trim()))
}

fn quote_item(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let rest = t.strip_prefix('>')?;
    Some(rest.trim_start())
}

fn draw_heading(ui: &mut egui::Ui, level: usize, title: &str, size: f32, width: f32) {
    let (s, color, before) = match level {
        1 => (size * 1.5, theme::TEXT, size * 0.9),
        2 => (size * 1.28, theme::TEXT, size * 0.8),
        3 => (size * 1.12, theme::TEXT, size * 0.6),
        _ => (size, theme::MUTED, size * 0.45),
    };
    ui.add_space(before);
    ui.add(egui::Label::new(simple_job(title, s.max(14.0), color, width)));
    ui.add_space(size * 0.35);
}

fn draw_bullet(ui: &mut egui::Ui, depth: usize, text: &str, size: f32, width: f32) {
    let indent = depth as f32 * 16.0;
    let inner = (width - indent - 18.0).max(80.0);
    ui.horizontal_top(|ui| {
        ui.add_space(indent);
        ui.label(RichText::new("•").size(size).color(theme::MUTED));
        ui.add(egui::Label::new(inline_job(text, size, inner)));
    });
    ui.add_space(size * 0.25);
}

fn draw_numbered(ui: &mut egui::Ui, num: &str, text: &str, size: f32, width: f32) {
    let inner = (width - 30.0).max(80.0);
    ui.horizontal_top(|ui| {
        ui.label(RichText::new(format!("{num}.")).size(size).color(theme::MUTED));
        ui.add(egui::Label::new(inline_job(text, size, inner)));
    });
    ui.add_space(size * 0.25);
}

fn draw_quote(ui: &mut egui::Ui, text: &str, size: f32, width: f32) {
    let inner = (width - 20.0).max(80.0);
    egui::Frame::new()
        .fill(theme::ACCENT_SOFT)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            let mut job = inline_job(text, size * 0.96, inner);
            // 引文整体压暗一点
            for section in &mut job.sections {
                if section.format.background == Color32::TRANSPARENT {
                    section.format.color = theme::MUTED;
                }
            }
            ui.add(egui::Label::new(job));
        });
    ui.add_space(size * 0.35);
}

fn draw_code(ui: &mut egui::Ui, code: &str, size: f32, width: f32) {
    let inner = (width - 16.0).max(80.0);
    egui::Frame::new()
        .fill(CODE_BG)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            let mut job = egui::text::LayoutJob::default();
            job.wrap.max_width = inner;
            job.append(
                code.trim_end(),
                0.0,
                TextFormat {
                    font_id: FontId::monospace((size * 0.88).max(11.0)),
                    color: BODY,
                    line_height: Some(size * 1.4),
                    ..Default::default()
                },
            );
            ui.add(egui::Label::new(job));
        });
    ui.add_space(size * 0.4);
}

// ─────────────────────────── 行内排版 ───────────────────────────

/// 普通文本：按宽度折行，行高随字号。
fn simple_job(text: &str, size: f32, color: Color32, width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width;
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: FontId::proportional(size),
            color,
            line_height: Some(size * 1.72),
            ..Default::default()
        },
    );
    job
}

/// 行内排版：加粗、行内代码、链接。
/// egui 只有一套字重，加粗用更深的墨色表达，代码用等宽 + 浅底。
fn inline_job(text: &str, size: f32, width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width;
    let mut buf = String::new();
    let mut bold = false;
    let mut code = false;
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if !code && rest.starts_with("**") {
            push_span(&mut job, &mut buf, size, bold, code);
            bold = !bold;
            i += 2;
            continue;
        }
        if rest.starts_with('\u{60}') {
            push_span(&mut job, &mut buf, size, bold, code);
            code = !code;
            i += 1;
            continue;
        }
        if !code && rest.starts_with('[') {
            if let Some((label, used)) = md_link(rest) {
                push_span(&mut job, &mut buf, size, bold, code);
                job.append(
                    label,
                    0.0,
                    TextFormat {
                        font_id: FontId::proportional(size),
                        color: theme::ACCENT,
                        line_height: Some(size * 1.72),
                        underline: Stroke::new(1.0, theme::ACCENT),
                        ..Default::default()
                    },
                );
                i += used;
                continue;
            }
        }
        if rest.starts_with('\\') && rest.len() > 1 {
            let ch = rest[1..].chars().next().unwrap();
            // 只吞掉 \* 这种 Markdown 转义；C:\Users 里的反斜杠要留着
            if ch.is_ascii_punctuation() {
                buf.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    push_span(&mut job, &mut buf, size, bold, code);
    job
}

fn push_span(
    job: &mut egui::text::LayoutJob,
    buf: &mut String,
    size: f32,
    bold: bool,
    code: bool,
) {
    if buf.is_empty() {
        return;
    }
    let mut fmt = TextFormat {
        font_id: if code {
            FontId::monospace(size * 0.92)
        } else {
            FontId::proportional(size)
        },
        color: if bold { theme::TEXT } else { BODY },
        line_height: Some(size * 1.72),
        ..Default::default()
    };
    if code {
        fmt.background = CODE_BG;
    }
    job.append(buf, 0.0, fmt);
    buf.clear();
}

/// 解析链接写法，返回 (文字, 消费的字节数)
fn md_link(s: &str) -> Option<(&str, usize)> {
    if !s.starts_with('[') {
        return None;
    }
    let close = s.find(']')?;
    if close + 1 >= s.len() || !s[close + 1..].starts_with('(') {
        return None;
    }
    let end = s[close + 1..].find(')')?;
    Some((&s[1..close], close + 1 + end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_chapter_detection() {
        let text = "楔子\n\n很久以前。\n\n第一章 开始\n正文一。\n第2章 继续\n正文二。\n第一百二十三章 终\n完。\n";
        let doc = parse_document("novel.txt", text);
        assert!(doc.novel);
        assert_eq!(doc.sections.len(), 4);
        assert_eq!(doc.sections[0].title, "楔子");
        assert_eq!(doc.sections[1].title, "第一章 开始");
        assert_eq!(doc.sections[2].title, "第2章 继续");
        assert_eq!(doc.sections[3].title, "第一百二十三章 终");
        // 章节标题行不进正文
        let body = &text[doc.sections[1].start..doc.sections[1].end];
        assert_eq!(body.trim(), "正文一。");
    }

    #[test]
    fn txt_false_positives_are_prose() {
        let text = "第一次见到她是在很多年前的夏天，那天雨下得特别大，我站在路口发呆。\n";
        let doc = parse_document("a.txt", text);
        assert!(!doc.novel);
        assert_eq!(doc.sections.len(), 1);
    }

    #[test]
    fn markdown_headings_and_fences() {
        let text = "# 第一章\n\n正文 **粗**。\n\n\u{60}\u{60}\u{60}md\n# 代码里的井号不是标题\n\u{60}\u{60}\u{60}\n\n## 第一节\n内容\n\n## 第二节\n内容\n";
        let doc = parse_document("a.md", text);
        assert!(doc.markdown);
        assert_eq!(doc.sections.len(), 3);
        assert_eq!(doc.sections[0].title, "第一章");
        assert_eq!(doc.sections[1].title, "第一节");
        assert_eq!(doc.sections[2].title, "第二节");
        assert!(!doc.sections.iter().any(|s| s.title.contains("代码里")));
        assert!(text[doc.sections[0].start..].starts_with("# 第一章"));
    }

    #[test]
    fn markdown_book_title_then_chapters() {
        let text = "# 书名\n\n前言。\n\n## 第一章\n正文一。\n\n## 第二章\n正文二。\n";
        let doc = parse_document("book.md", text);
        assert_eq!(doc.sections.len(), 3);
        assert_eq!(doc.sections[0].title, "书名");
        assert_eq!(doc.sections[1].title, "第一章");
        assert_eq!(doc.sections[2].title, "第二章");
    }

    #[test]
    fn plain_text_is_chunked() {
        let line = "这一行是没有章节标题的普通文本，用来填满足够多的字符。\n";
        let text = line.repeat(400);
        let doc = parse_document("notes.txt", &text);
        assert!(!doc.novel);
        assert!(doc.sections.len() > 1);
        assert_eq!(doc.sections[0].title, "第 1 节");
        // 每节不超过阈值太多（按行切）
        assert!(text[doc.sections[0].start..doc.sections[0].end].chars().count() <= CHUNK_CHARS + 40);
    }

    #[test]
    fn paragraphs_one_line_each_for_novel() {
        let body = "第一段话。\n第二段话！\n\n第三段话。\n";
        let ps = paragraphs(body, true);
        assert_eq!(ps.len(), 3);
        assert!(ps[0].starts_with('\u{3000}'));
    }

    #[test]
    fn paragraphs_merge_hard_wrapped() {
        let body = "这是被编辑器硬折行的一段很长的文字，\n它在这一行继续，\n\n新的一段从这里开始，\n接着写完。\n";
        let ps = paragraphs(body, false);
        assert_eq!(ps.len(), 2);
        assert!(ps[0].contains("文字，它在这一行继续"));
    }
}
