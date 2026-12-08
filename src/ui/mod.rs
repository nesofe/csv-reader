//! ui：egui 界面。归属 `dev-view`，只许通过 `core::Doc` 取数。
//!
//! 本文件负责：工具栏、扫描进度/取消、跳转对话框、偏好持久化。
//! 表格本身（列宽、冻结、虚拟滚动）在 [`table`]。
//!
//! # 后台解析失败（契约 §1.0，4559ea7）
//!
//! `scan()` 返回 `ScanState::Failed(e)` 时：显示 `e` 的中文文案（`OpenError` 的
//! Display），**不渲染表格**，并禁用跳转 / 表头 / 冻结等交互入口。失败必须走
//! `Failed` 这个状态，不能用 `scan_error()` 旁路。
//!
//! # 保存与降级提示（REQ-062 / REQ-067）
//!
//! `Ctrl+S` → `doc.unmap()` → `EditSession::save(None)` → `doc.remap()`。
//! `SaveReport.warnings` **必须逐条显示**（日期降级等静默降级的反面），
//! 显示在底部常驻面板里，直到用户点「知道了」；保存失败同样常驻并保留改动。

use std::path::{Path, PathBuf};
use std::time::Instant;

use eframe::egui;

use crate::core::{Doc, ScanState};
use crate::write::{EditSession, SaveReport, WriteError};

mod config;
mod goto;
mod table;

use config::Prefs;
use table::TableView;

const ERR_COLOR: egui::Color32 = egui::Color32::from_rgb(220, 80, 80);
const WARN_COLOR: egui::Color32 = egui::Color32::from_rgb(220, 160, 60);

pub struct App {
    pub doc: Option<Doc>,
    pub error: Option<String>,
    pub open_ms: f64,
    /// 当前文件扩展名（小写），表头开关按它持久化（REQ-023）。
    ext: String,
    header_row: bool,
    prefs: Prefs,
    /// 偏好写盘失败时的中文提示（不阻断使用）。
    config_warn: Option<String>,
    table: TableView,
    goto: GotoState,
    cancel_requested: bool,
    /// 编辑会话：首次编辑时才创建（文本文件会全量快照，不能每个文件都建）。
    session: Option<EditSession>,
    /// 最近一次保存的结果/错误；warnings 必须逐条展示（REQ-067）。
    save_notice: Option<SaveNotice>,
    /// 下一帧请求一次重绘（面板首帧按内容定高，需要第二帧才稳定）。
    repaint_pending: bool,
}

/// 保存结果提示。`warnings` 非空时逐条显示，不允许只打日志。
struct SaveNotice {
    target: PathBuf,
    backup: Option<PathBuf>,
    warnings: Vec<String>,
    error: Option<String>,
}

impl SaveNotice {
    fn from_report(report: SaveReport) -> Self {
        Self {
            target: report.target,
            backup: report.backup,
            warnings: report.warnings,
            error: None,
        }
    }

    fn from_error(err: WriteError) -> Self {
        Self {
            target: PathBuf::new(),
            backup: None,
            warnings: Vec::new(),
            error: Some(err.to_string()),
        }
    }
}

/// `Ctrl+G` 对话框状态。
#[derive(Default)]
struct GotoState {
    visible: bool,
    row_input: String,
    col_input: String,
    row_error: Option<String>,
    col_error: Option<String>,
    focus_row: bool,
}

impl GotoState {
    fn open(&mut self) {
        self.visible = true;
        self.row_input.clear();
        self.col_input.clear();
        self.row_error = None;
        self.col_error = None;
        self.focus_row = true;
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// 每帧把 `Doc::scan()` 归纳成「这一帧该画什么」。
enum ScanUi {
    Blank,
    Scanning {
        path: String,
        done: usize,
        total: usize,
    },
    Cancelled,
    /// 后台解析失败：契约 §1.0 规定错误主路径是 `ScanState::Failed`（REQ-024）。
    Failed {
        path: String,
        error: String,
    },
    Ready,
}

impl Default for App {
    fn default() -> Self {
        Self {
            doc: None,
            error: None,
            open_ms: 0.0,
            ext: String::new(),
            header_row: true,
            prefs: config::load(),
            config_warn: None,
            table: TableView::default(),
            goto: GotoState::default(),
            cancel_requested: false,
            session: None,
            save_notice: None,
            repaint_pending: false,
        }
    }
}

impl App {
    pub fn load(&mut self, path: String) {
        let t0 = Instant::now();
        match Doc::open(Path::new(&path)) {
            Ok(d) => {
                self.open_ms = t0.elapsed().as_secs_f64() * 1000.0;
                let ext = Path::new(&path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                // REQ-023：同类文件沿用上次的表头开关
                self.header_row = self.prefs.header_for(&ext);
                self.ext = ext;
                self.table.reset(d.col_count());
                self.table.freeze_first = self.prefs.freeze_first_col;
                // 新文件从顶部开始，别沿用上一个文件的滚动位置
                self.table.pending_row = Some(0);
                self.goto.reset();
                self.error = None;
                self.cancel_requested = false;
                self.session = None;
                self.save_notice = None;
                self.doc = Some(d);
            }
            Err(e) => {
                self.error = Some(e.to_string());
                self.doc = None;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        if ui
            .ctx()
            .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::G))
            && self.doc.is_some()
            && !self.is_scanning()
            && !self.is_scan_failed()
        {
            self.goto.open();
        }
        // Ctrl+S：与跳转同一 gate（扫描中/解析失败不落盘）
        if ui
            .ctx()
            .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S))
            && self.doc.is_some()
            && !self.is_scanning()
            && !self.is_scan_failed()
        {
            self.save_now();
        }

        self.toolbar(ui);
        self.save_notice_panel(ui);
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));
        // 失败/扫描中不弹跳转框：按钮与 Ctrl+G 都已拦住，这里再兜一层，
        // 保证「每条通路都挡住」，不会出现窗口残留。
        if self.goto.visible && !self.is_scan_failed() && !self.is_scanning() {
            self.goto_window(ui);
        }
        if std::mem::take(&mut self.repaint_pending) {
            ui.ctx().request_repaint();
        }
    }

    fn is_scanning(&self) -> bool {
        matches!(
            self.doc.as_ref().map(Doc::scan),
            Some(ScanState::Scanning { .. })
        )
    }

    fn is_scan_failed(&self) -> bool {
        matches!(self.doc.as_ref().map(Doc::scan), Some(ScanState::Failed(_)))
    }

    /// 保存当前编辑会话：unmap → save → remap（Windows 上漏了 unmap 会「改了但存不上」）。
    ///
    /// 没有会话时不会为了「无改动」去建会话（文本文件建会话要全量快照）；
    /// 但只读 / xls / ods 要给出明确中文原因（REQ-065 / REQ-070）。
    fn save_now(&mut self) {
        if self.session.is_none() {
            let Some(doc) = self.doc.as_ref() else {
                return;
            };
            let read_only = doc.read_only();
            let msg = if matches!(self.ext.as_str(), "xls" | "ods") {
                "该格式暂不支持保存，可以查看或用其他工具转换".to_string()
            } else if read_only {
                "文件较大，已以只读方式打开，不能保存".to_string()
            } else {
                // 没有改动：Ctrl+S 是空操作（不重写文件、不产生备份）
                return;
            };
            self.save_notice = Some(SaveNotice::from_error(WriteError::Permission(msg)));
            self.repaint_pending = true;
            return;
        }

        if let Some(doc) = self.doc.as_mut() {
            doc.unmap();
        }
        let result = match self.session.as_mut() {
            Some(session) => session.save(None),
            None => return,
        };
        if let Some(doc) = self.doc.as_mut() {
            doc.remap();
        }

        self.save_notice = Some(match result {
            Ok(report) => SaveNotice::from_report(report),
            Err(err) => SaveNotice::from_error(err),
        });
        self.repaint_pending = true;
    }

    /// 底部常驻提示条：保存结果 + 逐条 warnings（REQ-067，不允许静默降级）。
    fn save_notice_panel(&mut self, ui: &mut egui::Ui) {
        let Some(notice) = self.save_notice.as_ref() else {
            return;
        };
        // 底部面板首帧按 interact_size 定高，内容多时会被裁；显式给一个够高的
        // min_size，再 request_repaint 一次，保证 warnings 立刻逐条可见。
        let rows = if notice.error.is_some() {
            3
        } else {
            2 + notice.warnings.len() + usize::from(!notice.warnings.is_empty())
        };
        let min_height = 12.0 + 22.0 * rows as f32;
        let mut dismiss = false;
        egui::Panel::bottom("save_notice")
            .min_size(min_height)
            .show(ui, |ui| {
                ui.add_space(2.0);
                match &notice.error {
                    Some(err) => {
                        ui.colored_label(ERR_COLOR, format!("保存失败：{err}"));
                        ui.label("原有改动仍保留在界面上，可重试或另存为。");
                    }
                    None => {
                        ui.horizontal(|ui| {
                            ui.label(format!("已保存：{}", notice.target.display()));
                            if let Some(backup) = &notice.backup {
                                ui.weak(format!("（备份 {}）", backup.display()));
                            }
                        });
                    }
                }
                if !notice.warnings.is_empty() {
                    ui.label("保存提示：");
                    for warning in &notice.warnings {
                        ui.colored_label(WARN_COLOR, format!("• {warning}"));
                    }
                }
                if ui.button("知道了").clicked() {
                    dismiss = true;
                }
            });
        if dismiss {
            self.save_notice = None;
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("csv-reader");
                ui.separator();
                match &self.doc {
                    Some(d) => {
                        ui.label(d.path().display().to_string());
                        ui.separator();
                        match d.scan() {
                            // 后台解析期间 row_count() 还没定，不要显示误导性的 0 行
                            ScanState::Scanning { done, total } => {
                                ui.label(format!("解析中 {done} / {total}"));
                            }
                            // 失败时也不显示「0 行」，那是假数据
                            ScanState::Failed(_) => {
                                ui.colored_label(ERR_COLOR, "解析失败（原因见下方）");
                            }
                            _ => {
                                let rows = table::display_rows(d.row_count(), self.header_row);
                                let rows_text = if self.header_row && d.row_count() > 0 {
                                    format!("{rows} 行数据（+1 行表头）")
                                } else {
                                    format!("{rows} 行")
                                };
                                ui.label(format!(
                                    "{} × {} 列 · {} · 打开 {:.0} ms",
                                    rows_text,
                                    d.col_count(),
                                    d.encoding(),
                                    self.open_ms
                                ));
                                if d.read_only() {
                                    ui.colored_label(WARN_COLOR, "只读");
                                }
                            }
                        }
                    }
                    None => {
                        ui.label("没有打开的文件");
                    }
                }
            });

            ui.horizontal(|ui| {
                let enabled = self.doc.is_some() && !self.is_scanning() && !self.is_scan_failed();
                ui.add_enabled_ui(enabled, |ui| {
                    if ui.checkbox(&mut self.header_row, "首行作表头").changed() {
                        changed = true;
                    }
                    if ui
                        .checkbox(&mut self.table.freeze_first, "冻结首列")
                        .changed()
                    {
                        changed = true;
                    }
                    if ui.button("跳转 (Ctrl+G)").clicked() {
                        self.goto.open();
                    }
                });
                if let Some(msg) = &self.config_warn {
                    ui.colored_label(WARN_COLOR, msg);
                }
            });

            if let Some(err) = &self.error {
                ui.colored_label(ERR_COLOR, err);
            }
        });
        if changed {
            self.persist_prefs();
        }
    }

    fn persist_prefs(&mut self) {
        self.prefs.set_header(&self.ext, self.header_row);
        self.prefs.freeze_first_col = self.table.freeze_first;
        self.config_warn = config::save(&self.prefs).err();
    }

    fn central(&mut self, ui: &mut egui::Ui) {
        let scan = match self.doc.as_ref() {
            None => ScanUi::Blank,
            Some(d) => match d.scan() {
                ScanState::Scanning { done, total } => ScanUi::Scanning {
                    path: d.path().display().to_string(),
                    done,
                    total,
                },
                ScanState::Cancelled => ScanUi::Cancelled,
                ScanState::Failed(error) => ScanUi::Failed {
                    path: d.path().display().to_string(),
                    error: error.to_string(),
                },
                ScanState::Idle => ScanUi::Ready,
            },
        };

        match scan {
            ScanUi::Blank => blank_state(ui),
            ScanUi::Scanning { path, done, total } => {
                let mut cancel = false;
                ui.vertical_centered(|ui| {
                    ui.add_space(80.0);
                    ui.label(format!("正在解析 {path} …"));
                    let frac = if total == 0 {
                        0.0
                    } else {
                        done as f32 / total as f32
                    };
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(360.0)
                            .show_percentage(),
                    );
                    ui.label(format!("已读 {done} / {total} 行"));
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
                if cancel {
                    if let Some(d) = &self.doc {
                        d.cancel_scan();
                    }
                    // REQ-043：取消后回到空白状态，不报错
                    self.cancel_requested = true;
                }
                ui.ctx().request_repaint();
            }
            ScanUi::Cancelled => {
                // core 那边已经放弃解析：不留半截数据
                self.cancel_requested = true;
            }
            ScanUi::Failed { path, error } => {
                ui.vertical_centered(|ui| {
                    ui.add_space(80.0);
                    ui.colored_label(ERR_COLOR, format!("无法解析 {path}"));
                    ui.colored_label(ERR_COLOR, error);
                });
            }
            ScanUi::Ready => self.draw_table(ui),
        }

        if std::mem::take(&mut self.cancel_requested) {
            self.doc = None;
        }
    }

    fn draw_table(&mut self, ui: &mut egui::Ui) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let row_count = doc.row_count();
        let ncols = doc.col_count();
        if ncols == 0 || row_count == 0 {
            ui.label("文件没有可显示的内容");
            return;
        }
        if table::display_rows(row_count, self.header_row) == 0 {
            // 表头仍然要显示，只是没有数据行（REQ-021）
            ui.label("文件只有表头，没有数据行");
        }

        let titles = self.column_titles();
        self.table.ui(ui, doc, self.header_row, &titles);
    }

    /// 列标题：表头开启时取第 1 行；关掉时是「列1 / 列2 …」（REQ-023）。
    fn column_titles(&self) -> Vec<String> {
        let Some(doc) = &self.doc else {
            return Vec::new();
        };
        let header = if self.header_row && doc.row_count() > 0 {
            doc.page(0, 1).into_iter().next()
        } else {
            None
        };
        table::column_titles(header.as_deref(), doc.col_count())
    }

    fn goto_window(&mut self, ui: &mut egui::Ui) {
        let total_rows = self
            .doc
            .as_ref()
            .map(|d| table::display_rows(d.row_count(), self.header_row))
            .unwrap_or(0);
        let titles = self.column_titles();

        let mut open = self.goto.visible;
        let mut close_requested = false;
        let mut jump_row = false;
        let mut jump_col = false;

        egui::Window::new("跳转")
            .open(&mut open)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 64.0))
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    ui.label("行号");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.goto.row_input)
                            .hint_text(format!("1 - {total_rows}"))
                            .desired_width(120.0),
                    );
                    if self.goto.focus_row {
                        resp.request_focus();
                        self.goto.focus_row = false;
                    }
                    if resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter)) {
                        jump_row = true;
                    }
                    if ui.button("跳到行").clicked() {
                        jump_row = true;
                    }
                });
                if let Some(e) = &self.goto.row_error {
                    ui.colored_label(ERR_COLOR, e);
                }

                ui.horizontal(|ui| {
                    ui.label("列号/列名");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.goto.col_input)
                            .hint_text("例如 3 或 名称")
                            .desired_width(160.0),
                    );
                    if resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter)) {
                        jump_col = true;
                    }
                    if ui.button("跳到列").clicked() {
                        jump_col = true;
                    }
                });
                if let Some(e) = &self.goto.col_error {
                    ui.colored_label(ERR_COLOR, e);
                }

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        close_requested = true;
                    }
                });
            });
        if close_requested {
            open = false;
        }
        if !open {
            // 关窗时清掉旧错误，避免下次打开就带着红字
            self.goto.row_error = None;
            self.goto.col_error = None;
        }

        if jump_row {
            match goto::parse_row_jump(&self.goto.row_input, total_rows) {
                Ok(row) => {
                    self.table.pending_row = Some(row);
                    self.goto.row_error = None;
                    open = false;
                }
                Err(msg) => {
                    self.goto.row_error = Some(msg);
                    open = true;
                }
            }
        }
        if jump_col {
            match goto::parse_col_jump(&self.goto.col_input, &titles) {
                Ok(col) => {
                    self.table.pending_col = Some(col);
                    self.table.selected_col = Some(col);
                    self.goto.col_error = None;
                    open = false;
                }
                Err(msg) => {
                    self.goto.col_error = Some(msg);
                    open = true;
                }
            }
        }
        self.goto.visible = open;
    }
}

fn blank_state(ui: &mut egui::Ui) {
    ui.vertical_centered(|ui| {
        ui.add_space(120.0);
        ui.heading("csv-reader");
        ui.label("没有打开的文件");
        ui.label("用命令行参数指定文件，或把 csv 放到 exe 同目录并命名为 sample.csv");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 在没有显示器的机器上跑一帧真实的 egui 布局/绘制。
    /// 返回（图形数, 本帧画出的文本列表），文本列表用来断言「画到了哪些行/列」。
    fn frame(app: &mut App, size: egui::Vec2) -> (usize, Vec<String>) {
        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::default());
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| app.ui(ui));
        let shapes = output.shapes.len();
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                texts.push(text.galley.text().to_string());
            }
        }
        output.drop_without_applying_deltas();
        (shapes, texts)
    }

    fn has(texts: &[String], s: &str) -> bool {
        texts.iter().any(|t| t == s)
    }

    /// 发一个按键事件跑一帧（测 Ctrl+G 这类快捷键 gate）。
    fn frame_with_key(app: &mut App, key: egui::Key, modifiers: egui::Modifiers) {
        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::default());
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 720.0),
            )),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| app.ui(ui));
        output.drop_without_applying_deltas();
    }

    /// 等后台解析结束。UI 不用 wait_ready（那是 CLI 的阻塞接口），
    /// 只轮询 scan()，测试也按 UI 的真实路径来。
    fn wait_scan_done(app: &App) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while matches!(app.doc.as_ref().unwrap().scan(), ScanState::Scanning { .. }) {
            assert!(std::time::Instant::now() < deadline, "后台解析超时");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn temp_csv(tag: &str, body: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("csv-reader-f3-{}-{}.csv", tag, std::process::id()));
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn 空白界面能渲染() {
        let mut app = App::default();
        assert!(frame(&mut app, egui::vec2(1100.0, 720.0)).0 > 0);
    }

    #[test]
    fn 打开csv后能渲染表格() {
        let path = temp_csv("table", "名称,价格\n苹果,3\n香蕉,5\n葡萄,8\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        assert!(app.doc.is_some(), "应该能打开临时 csv");
        assert!(app.error.is_none());
        app.header_row = true;
        assert_eq!(app.column_titles(), vec!["名称", "价格"]);

        // 冻结首列、并打开跳转窗口，让这些绘制路径都真的跑一遍
        app.table.freeze_first = true;
        app.goto.open();
        let (shapes, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(shapes > 10, "表格应该画出内容，实际图形数 {shapes}");
        // 表头、首行、末行都真的画出来了
        for expected in ["名称", "价格", "苹果", "葡萄", "1"] {
            assert!(has(&texts, expected), "缺少文本 {expected}：{texts:?}");
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 后台解析失败要显示错误且不画表格() {
        let mut path = std::env::temp_dir();
        path.push(format!("csv-reader-f3-bad-{}.xlsx", std::process::id()));
        // 有 ZIP 外壳但内部 XML 损坏：open() 成功，失败从 scan() 的 Failed 状态出来
        std::fs::write(&path, b"PK\x03\x04garbage garbage!!PK\x05\x06").unwrap();

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        assert!(app.doc.is_some(), "open 应该成功返回");

        wait_scan_done(&app);
        assert!(
            matches!(app.doc.as_ref().unwrap().scan(), ScanState::Failed(_)),
            "失败必须是 ScanState::Failed，不能退化成空表"
        );

        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(
            texts.iter().any(|t| t.contains("无法解析")),
            "界面应显示解析失败：{texts:?}"
        );
        // 必须显示 core 的 e.to_string()，不能只显示一个静态 wrapper：
        // 把 error 换成英文/空串时这条会失败
        assert!(
            texts.iter().any(|t| t.contains("损坏")),
            "界面应显示 core 的损坏原因：{texts:?}"
        );
        // 「没有表格」比「显示错误」更硬：防止既显示错误又渲染一张空表
        assert!(!has(&texts, "#"), "失败时不应画表头：{texts:?}");
        assert!(
            !texts
                .iter()
                .any(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit())),
            "失败时不应画行号：{texts:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 表头开关改变列名() {
        let path = temp_csv("head", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        assert_eq!(app.column_titles(), vec!["a", "b"]);
        app.header_row = false;
        assert_eq!(app.column_titles(), vec!["列1", "列2"]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 只有表头也显示表头() {
        let path = temp_csv("header-only", "a,b,c\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        assert_eq!(
            table::display_rows(app.doc.as_ref().unwrap().row_count(), true),
            0,
            "末尾换行不应产生数据行"
        );

        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        for expected in ["a", "b", "c"] {
            assert!(has(&texts, expected), "表头 {expected} 应显示：{texts:?}");
        }
        assert!(
            texts.iter().any(|t| t.contains("没有数据行")),
            "应提示无数据行：{texts:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 保存警告逐条显示且失败也常驻() {
        // 两条 warning 必须都出现在画面上（不许只打日志/只显示第一条）
        let mut app = App::default();
        app.save_notice = Some(SaveNotice::from_report(SaveReport {
            target: PathBuf::from("/tmp/a.xlsx"),
            backup: None,
            rows_written: 3,
            warnings: vec![
                "C1 原本是日期，输入的「明天」无法识别，已按文本保存".into(),
                "D2 的前导零已保留为文本".into(),
            ],
        }));
        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(
            texts.iter().any(|t| t.contains("明天")),
            "第一条 warning 未显示：{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("前导零")),
            "第二条 warning 未显示：{texts:?}"
        );

        // 保存失败：中文原因 + 改动仍保留的提示都要显示
        let mut app = App::default();
        app.save_notice = Some(SaveNotice::from_error(WriteError::Permission(
            "文件正被 Excel 占用，请关闭后重试".into(),
        )));
        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(
            texts.iter().any(|t| t.contains("被 Excel 占用")),
            "保存失败原因未显示：{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("仍保留")),
            "失败时应提示改动仍在：{texts:?}"
        );
    }

    fn make_date_xlsx(path: &std::path::Path) {
        use rust_xlsxwriter::{ExcelDateTime, Format, Workbook};
        let mut wb = Workbook::new();
        let ws = wb.add_worksheet();
        ws.write_string(0, 0, "007").unwrap();
        ws.write_string(0, 1, "北京").unwrap();
        let date_fmt = Format::new().set_num_format("yyyy-mm-dd");
        ws.write_datetime_with_format(
            0,
            2,
            ExcelDateTime::from_ymd(2026, 1, 8).unwrap(),
            &date_fmt,
        )
        .unwrap();
        wb.save(path).unwrap();
    }

    #[test]
    fn 日期降级警告经过保存流程后显示在界面() {
        let mut path = std::env::temp_dir();
        path.push(format!("csv-reader-f3-save-{}.xlsx", std::process::id()));
        make_date_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);
        // 模拟「编辑 C1 为无法识别的日期文本」——这正是将来 edit 接线要做的事
        app.session = Some(EditSession::new(app.doc.as_ref().unwrap()));
        app.session
            .as_mut()
            .unwrap()
            .set_cell(0, 2, "明天".into())
            .unwrap();

        app.save_now();
        let notice = app.save_notice.as_ref().expect("保存应产生报告");
        assert!(notice.error.is_none(), "保存应成功：{:?}", notice.error);
        assert_eq!(notice.warnings.len(), 1, "日期降级必须给 warning");
        assert!(
            notice.warnings[0].contains("日期"),
            "{}",
            notice.warnings[0]
        );

        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(
            texts
                .iter()
                .any(|t| t.contains("日期") && t.contains("无法识别")),
            "界面应逐条显示保存 warning：{texts:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 失败态_ctrl_g_不弹跳转框() {
        // 正常文件：Ctrl+G 应打开跳转框
        let path = temp_csv("ctrl-g", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        frame_with_key(&mut app, egui::Key::G, egui::Modifiers::COMMAND);
        assert!(app.goto.visible, "正常文件 Ctrl+G 应打开跳转框");

        // 坏文件：失败态下 Ctrl+G 不应弹出（review 发现 gate 漏了 is_scan_failed）
        let bad = std::env::temp_dir().join(format!(
            "csv-reader-f3-bad-ctrlg-{}.xlsx",
            std::process::id()
        ));
        std::fs::write(&bad, b"PK\x03\x04garbage garbage!!PK\x05\x06").unwrap();
        let mut app2 = App::default();
        app2.load(bad.to_string_lossy().into_owned());
        wait_scan_done(&app2);
        assert!(matches!(
            app2.doc.as_ref().unwrap().scan(),
            ScanState::Failed(_)
        ));
        frame_with_key(&mut app2, egui::Key::G, egui::Modifiers::COMMAND);
        assert!(!app2.goto.visible, "失败态 Ctrl+G 不应弹出跳转框");

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&bad);
    }

    #[test]
    fn 大文件只画可视行() {
        // 1 万行：如果每帧渲染全部行，visible_rows 会接近 10000。
        let mut body = String::from("c1,c2,c3\n");
        for i in 0..10_000 {
            body.push_str(&format!("{i},{i},{i}\n"));
        }
        let path = temp_csv("big", &body);
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        assert_eq!(app.doc.as_ref().unwrap().row_count(), 10_001);

        frame(&mut app, egui::vec2(1100.0, 720.0));
        let (first, last) = app.table.visible_rows();
        let painted = last - first;
        assert!(painted > 0, "应该画出可视行");
        assert!(painted < 100, "虚拟滚动失效：一帧画了 {painted} 行");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 跳转行后从目标行开始画() {
        let mut body = String::from("c1,c2\n");
        for _ in 0..300 {
            body.push_str("x,y\n");
        }
        let path = temp_csv("jump-row", &body);
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;

        // 第 150 行（0-based 149）
        app.table.pending_row = Some(149);
        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(has(&texts, "150"), "目标行号应出现在可视区：{texts:?}");
        assert!(!has(&texts, "1"), "第 1 行不该还在屏幕上：{texts:?}");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 跳转列后目标列进入可视区() {
        let mut body = String::from("alpha,beta,gamma,delta\n");
        for _ in 0..20 {
            body.push_str("x,x,x,x\n");
        }
        let path = temp_csv("jump-col", &body);
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;

        app.table.pending_col = Some(2);
        let (_, texts) = frame(&mut app, egui::vec2(700.0, 400.0));
        assert!(has(&texts, "gamma"), "目标列应进入可视区：{texts:?}");
        assert!(!has(&texts, "alpha"), "第一列应被横向滚走：{texts:?}");

        let _ = std::fs::remove_file(&path);
    }
}
