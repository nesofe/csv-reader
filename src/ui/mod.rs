//! ui：egui 界面。归属 `dev-view`，只许通过 `core::Doc` 取数。
//!
//! 本文件负责：工具栏、扫描进度/取消、跳转对话框、偏好持久化。
//! 表格本身（列宽、冻结、虚拟滚动）在 [`table`]。
//!
//! # 阻塞：后台解析失败要走 `ScanState::Failed`（契约 §1.0，4559ea7）
//!
//! 截至并入 main `2df5a1f`（2026-12-08），`src/core/mod.rs` 的 `ScanState`
//! 仍是 `Idle / Scanning / Cancelled`，**没有契约要求的 `Failed(OpenError)`**，
//! `wait_ready()` 也还是 void。核对方式：merge 后 `grep -rn "Failed(OpenError)" src/`
//! 为空，且逐一检查全部本地分支都没有该变体；`docs/AC-LEDGER.md` 当时记的
//! 「已修」是台账错误（lead 已更正）。
//!
//! 因此本文件暂时用 `Doc::scan_error()` 显示坏文件的错误：用户可见行为
//! （中文原因、不画表格）是对的，但**错误通道不合契约**。
//!
//! core 落地后按下面改，然后重跑 `cargo build` / `cargo test` /
//! `cargo build --target x86_64-pc-windows-gnu`：
//!
//! 1. `scan()` 匹配 `Failed(e)` → 显示 `e.to_string()`（`OpenError` 的 Display
//!    已是中文），**不渲染表格**；
//! 2. 失败状态下禁用所有交互入口：跳转、首行作表头、冻结首列；F4 的编辑入口
//!    合并进来后（双击 / 打字 / F2 / Ctrl+S / 追加行）也必须在这里禁用——
//!    坏文件能进编辑态就是在毁文件的路上加了一脚油门；
//! 3. 删掉 `scan_error()` 旁路；改完 `grep -rn scan_error src/ui/` 只应剩注释
//!    （core 若把它保留成便捷访问器，`src/core` 里还会命中定义，那是允许的）；
//! 4. 把坏 xlsx 测试从「显示错误」升级为断言 `matches!(scan(), Failed(_))`
//!    **且没有表格**（防止「既显示错误又渲染一张空表」）；
//! 5. 三条验收命令的输出贴回群里。

use std::path::Path;
use std::time::Instant;

use eframe::egui;

use crate::core::{Doc, ScanState};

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
    /// 后台解析失败：`open()` 是成功的，只有 `scan_error()` 有原因（REQ-024）。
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
        {
            self.goto.open();
        }

        self.toolbar(ui);
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));
        if self.goto.visible {
            self.goto_window(ui);
        }
    }

    fn is_scanning(&self) -> bool {
        matches!(
            self.doc.as_ref().map(Doc::scan),
            Some(ScanState::Scanning { .. })
        )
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
                        if let ScanState::Scanning { done, total } = d.scan() {
                            // 后台解析期间 row_count() 还没定，不要显示误导性的 0 行
                            ui.label(format!("解析中 {done} / {total}"));
                        } else {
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
                    None => {
                        ui.label("没有打开的文件");
                    }
                }
            });

            ui.horizontal(|ui| {
                let enabled = self.doc.is_some() && !self.is_scanning();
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
            Some(d) => match d.scan_error() {
                Some(error) => ScanUi::Failed {
                    path: d.path().display().to_string(),
                    error,
                },
                None => match d.scan() {
                    ScanState::Scanning { done, total } => ScanUi::Scanning {
                        path: d.path().display().to_string(),
                        done,
                        total,
                    },
                    ScanState::Cancelled => ScanUi::Cancelled,
                    ScanState::Idle => ScanUi::Ready,
                },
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
    fn 后台解析失败要显示中文错误() {
        let mut path = std::env::temp_dir();
        path.push(format!("csv-reader-f3-bad-{}.xlsx", std::process::id()));
        // 有 ZIP 外壳但内部 XML 损坏：open() 成功，错误从 scan_error() 出来
        std::fs::write(&path, b"PK\x03\x04garbage garbage!!PK\x05\x06").unwrap();

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        assert!(app.doc.is_some(), "open 应该成功返回");
        app.doc.as_ref().unwrap().wait_ready();

        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(
            texts.iter().any(|t| t.contains("无法解析")),
            "界面应显示解析失败：{texts:?}"
        );
        assert!(
            app.doc.as_ref().unwrap().scan_error().is_some(),
            "core 应给出错误原因"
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
