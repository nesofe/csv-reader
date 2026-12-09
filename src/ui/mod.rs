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
//!
//! # 编辑（REQ-061/069）
//!
//! 键盘事件翻译成 [`edit::Key`] 交给 [`edit::EditState`]，只执行它产出的
//! [`Action`]——UI 不另写一套键位。提交后写进 [`write::EditSession`]，未保存时
//! 标题带 `*`。只读（大文件 / xls / ods）只放行导航键，编辑入口给中文提示。

use std::path::{Path, PathBuf};
use std::time::Instant;

use eframe::egui;

use crate::core::{Doc, ScanState};
use crate::edit::{self, Action};
use crate::view::{self, Cmp, Filter, Filters, Search, Sort};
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
    /// Ctrl+C 复制结果的浮层；None = 不显示
    copy_toast: Option<CopyToast>,
    /// 下一帧请求一次重绘（面板首帧按内容定高，需要第二帧才稳定）。
    repaint_pending: bool,
    /// 编辑/选中状态机（键位由它决定）。
    edit: edit::EditState,
    /// 上次设置的窗口标题，避免每帧重复发命令。
    last_title: String,
    /// 关窗确认弹窗是否打开
    close_confirm: bool,
    /// 用户已确认关闭，别再次拦截
    allow_close: bool,
    /// 另存为弹窗的路径输入；Some 表示弹窗打开
    save_as: Option<String>,
    /// 另存为的错误提示（中文）
    save_as_error: Option<String>,
    /// 搜索状态（D 组）。UI 每帧只推进 `advance`，不同步扫全表。
    search: Search,
    search_open: bool,
    search_input: String,
    search_case: bool,
    search_current_col: bool,
    /// 打开搜索框/改关键字时请求一次焦点
    search_focus: bool,
    /// 关键字变化后，等第一个命中出现时自动跳过去
    search_jump_pending: bool,
    /// 列筛选 / 排序（D 组）
    filters: Filters,
    sort: Option<Sort>,
    /// 筛选/排序后的视图缓存：只在筛选/排序/文档/表头变化时重算，绝不每帧算
    view: Option<ViewCache>,
    /// 列筛选弹窗
    filter_dialog: Option<FilterDialog>,
    /// 筛选弹窗打开后请求一次焦点（文本输入框）
    filter_focus: bool,
    /// 单元格编辑框的文本（由 egui::TextEdit 持有；IME/光标/选区原生支持）
    edit_text: String,
    /// 进入编辑后请求一次焦点
    edit_focus: bool,
    /// 保存前记下的 active sheet；unmap 会把它清零，重开后要恢复
    reload_sheet: Option<usize>,
    /// xlsx 重开是后台解析，sheet 名要等就绪；先记下目标 sheet，就绪后恢复
    pending_sheet: Option<usize>,
    /// 撤销栈的 UI 映射：Some(显示格) = 改单元格，None = 追加行。
    /// 只用于「Ctrl+Z 后把光标带回被撤销的格」。
    undo_cells: Vec<Option<(usize, usize)>>,
    /// 「打开文件」路径弹窗；Some = 打开
    open_dialog: Option<String>,
    open_focus: bool,
    open_error: Option<String>,
}

/// 一次视图重算的结果（Doc 原始行号 + 通过筛选的追加行下标）。
struct ViewCache {
    /// 过滤/排序后的 Doc 数据行（0-based，含表头偏移后的原始行号）
    doc_rows: Vec<usize>,
    /// 通过筛选的追加行下标（session.appended_rows() 的下标）
    appended: Vec<usize>,
    /// 是否真的做了过滤/排序；false 时 doc_rows 为空、按原始顺序显示
    active: bool,
    /// 构建时 Doc 的尺寸，用于检测文档变化后重算
    rows: usize,
    cols: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterMode {
    Values,
    Contains,
    Compare,
}

/// 列筛选弹窗的状态。
struct FilterDialog {
    col: usize,
    mode: FilterMode,
    values: Vec<(String, bool)>,
    contains: String,
    cmp: Cmp,
    operand: String,
    capped: bool,
    error: Option<String>,
}

/// 关窗弹窗的三个选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseChoice {
    Save,
    Discard,
    Cancel,
}

/// 保存结果提示。`warnings` 非空时逐条显示，不允许只打日志。
/// 复制结果的短暂提示（底部浮层，约 1 秒，不改变布局高度）。
struct CopyToast {
    text: String,
    error: bool,
    until: f64,
}

struct SaveNotice {
    target: PathBuf,
    backup: Option<PathBuf>,
    warnings: Vec<String>,
    error: Option<String>,
    /// 非保存类的提示（只读不能编辑、编辑越界等），与保存结果可以并存。
    info: Option<String>,
}

impl SaveNotice {
    fn from_report(report: SaveReport) -> Self {
        Self {
            target: report.target,
            backup: report.backup,
            warnings: report.warnings,
            error: None,
            info: None,
        }
    }

    fn from_error(err: WriteError) -> Self {
        Self {
            target: PathBuf::new(),
            backup: None,
            warnings: Vec::new(),
            error: Some(err.to_string()),
            info: None,
        }
    }

    fn from_info(msg: String) -> Self {
        Self {
            target: PathBuf::new(),
            backup: None,
            warnings: Vec::new(),
            error: None,
            info: Some(msg),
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
            copy_toast: None,
            repaint_pending: false,
            edit: edit::EditState::new(0, 0),
            last_title: String::new(),
            close_confirm: false,
            allow_close: false,
            save_as: None,
            save_as_error: None,
            search: Search::new(),
            search_open: false,
            search_input: String::new(),
            search_case: false,
            search_current_col: false,
            search_focus: false,
            search_jump_pending: false,
            filters: Filters::new(),
            sort: None,
            view: None,
            filter_dialog: None,
            filter_focus: false,
            edit_text: String::new(),
            edit_focus: false,
            reload_sheet: None,
            pending_sheet: None,
            undo_cells: Vec::new(),
            open_dialog: None,
            open_focus: false,
            open_error: None,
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
                self.copy_toast = None;
                self.edit = edit::EditState::new(0, 0);
                self.last_title.clear();
                self.save_as = None;
                self.save_as_error = None;
                self.search.reset();
                self.search_open = false;
                self.search_input.clear();
                self.search_case = false;
                self.search_current_col = false;
                self.search_jump_pending = false;
                self.filters.clear_all();
                self.sort = None;
                self.filter_dialog = None;
                self.filter_focus = false;
                self.view = None;
                self.edit_text.clear();
                self.edit_focus = false;
                self.undo_cells.clear();
                self.reload_sheet = None;
                self.pending_sheet = None;
                self.doc = Some(d);
                self.rebuild_view();
            }
            Err(e) => {
                self.error = Some(e.to_string());
                self.doc = None;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        self.apply_pending_sheet();
        if ui
            .ctx()
            .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::G))
            && self.doc.is_some()
            && !self.is_scanning()
            && !self.is_scan_failed()
        {
            // 打开跳转框前先提交正在编辑的单元格
            self.commit_editing_text();
            self.goto.open();
        }
        // Ctrl+F 搜索（与跳转同样的 ready gate）
        if ui
            .ctx()
            .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
            && self.doc.is_some()
            && !self.is_scanning()
            && !self.is_scan_failed()
        {
            self.open_search();
        }
        // 关窗拦截：有未保存改动时先取消关闭、弹三选一（REQ-062）
        self.handle_close_request(ui.ctx());
        // 键盘交给 edit::EditState（Ctrl+S 也由它产出 Action，见 feed_key）
        self.handle_edit_keys(ui.ctx());
        // 搜索分帧推进（每帧 4096 行，百万行不卡）
        self.advance_search(ui.ctx());

        self.toolbar(ui);
        self.sheet_tabs(ui);
        self.reload_error_banner(ui);
        self.search_bar(ui);
        self.save_notice_panel(ui);
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));
        // 失败/扫描中不弹跳转框：按钮与 Ctrl+G 都已拦住，这里再兜一层，
        // 保证「每条通路都挡住」，不会出现窗口残留。
        if self.goto.visible && !self.is_scan_failed() && !self.is_scanning() {
            self.goto_window(ui);
        }
        self.close_confirm_window(ui);
        self.save_as_window(ui);
        self.filter_window(ui);
        self.open_window(ui);
        self.copy_toast_bar(ui);
        self.update_title(ui.ctx());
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

    /// 有未保存的改动？包括「正在编辑、还没提交」的缓冲。
    fn is_dirty(&self) -> bool {
        if self
            .session
            .as_ref()
            .map(|session| session.dirty())
            .unwrap_or(false)
        {
            return true;
        }
        if self.edit.is_editing() {
            let (row, col) = self.edit.selection();
            return self.edit_text != self.cell_display_value(row, col);
        }
        false
    }

    /// 拦截窗口 ×：有改动就 `CancelClose` + 弹窗，没改动直接放行。
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.allow_close {
            return;
        }
        let requested = ctx.input(|input| input.viewport().close_requested());
        if !requested {
            return;
        }
        // 关窗前先提交正在编辑的单元格：否则「保存并关闭」会漏掉缓冲，
        // 而且单元格 TextEdit 会继续持有焦点，让三选一弹窗的按钮点不动。
        self.commit_editing_text();
        // 弹窗已经开着时用户再点 ×，仍必须 CancelClose：
        // 否则 eframe 看到输出里没有 CancelClose 就直接关窗，未保存改动全丢。
        if self.close_confirm || self.is_dirty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_confirm = true;
        } else {
            self.allow_close = true;
        }
    }

    /// 把正在编辑的缓冲提交掉（关窗保存 / 另存为前用）。
    /// 提交正在编辑的文本并退出编辑态（关窗/保存/点击别处/搜索前用）。
    ///
    /// 文本由 `egui::TextEdit` 持有，不能走状态机的旧缓冲：读 `edit_text`，
    /// 再让状态机退出编辑（返回值基于旧缓冲，丢弃）。
    fn commit_editing_text(&mut self) {
        if !self.edit.is_editing() {
            return;
        }
        let (row, col) = self.edit.selection();
        let value = std::mem::take(&mut self.edit_text);
        let _ = self.edit.select(row, col);
        self.edit_focus = false;
        let current = self.cell_display_value(row, col);
        if value != current {
            self.commit_cell(row, col, value);
        }
        sync_edit_view(&self.edit, &mut self.table);
    }

    /// 执行关窗弹窗的选择。
    fn resolve_close(&mut self, choice: CloseChoice, ctx: &egui::Context) {
        match choice {
            CloseChoice::Save => {
                self.commit_editing_text();
                self.save_now();
                if !self.is_dirty() {
                    self.allow_close = true;
                    self.close_confirm = false;
                    // 同一次关窗流程里直接发 Close，用户不用再点一次 ×
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                // 保存失败：留在窗口里，错误由底部提示条显示
            }
            CloseChoice::Discard => {
                self.allow_close = true;
                self.close_confirm = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            CloseChoice::Cancel => {
                self.close_confirm = false;
            }
        }
    }

    fn close_confirm_window(&mut self, ui: &mut egui::Ui) {
        if !self.close_confirm {
            return;
        }
        let mut choice = None;
        egui::Window::new("未保存的修改")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ui.ctx(), |ui| {
                ui.label("当前文件有未保存的修改，直接关闭会丢失。");
                ui.horizontal(|ui| {
                    if ui.button("保存并关闭").clicked() {
                        choice = Some(CloseChoice::Save);
                    }
                    if ui.button("不保存").clicked() {
                        choice = Some(CloseChoice::Discard);
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(CloseChoice::Cancel);
                    }
                });
            });
        if let Some(choice) = choice {
            self.resolve_close(choice, ui.ctx());
        }
    }

    /// 打开另存为弹窗，默认建议一个不覆盖原文件的路径。
    fn open_save_as(&mut self) {
        self.commit_editing_text();
        let suggested = self
            .doc
            .as_ref()
            .map(|doc| {
                let path = doc.path();
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "另存".to_string());
                let ext = path
                    .extension()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| self.ext.clone());
                let mut name = format!("{stem}-另存.{ext}");
                if let Some(dir) = path.parent() {
                    name = dir.join(name).display().to_string();
                }
                name
            })
            .unwrap_or_default();
        self.save_as = Some(suggested);
        self.save_as_error = None;
    }

    fn save_as_window(&mut self, ui: &mut egui::Ui) {
        let Some(mut path) = self.save_as.clone() else {
            return;
        };
        let mut submit = false;
        let mut cancel = false;
        egui::Window::new("另存为")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ui.ctx(), |ui| {
                ui.label("存到新路径；原文件不会被修改。");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut path)
                        .desired_width(420.0)
                        .hint_text("完整路径，例如 C:\\tmp\\out.csv"),
                );
                if resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                ui.horizontal(|ui| {
                    if ui.button("保存").clicked() {
                        submit = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
                if let Some(err) = &self.save_as_error {
                    ui.colored_label(ERR_COLOR, err);
                }
            });
        self.save_as = Some(path.clone());
        if cancel {
            self.save_as = None;
            self.save_as_error = None;
            return;
        }
        if submit {
            self.save_as_to(&path);
        }
    }

    /// 另存到指定路径：原文件一字节不动（REQ-064），成功后切换到新文件。
    fn save_as_to(&mut self, raw: &str) {
        let raw = raw.trim();
        if raw.is_empty() {
            self.save_as_error = Some("请输入要保存到的路径".to_string());
            return;
        }
        let mut target = PathBuf::from(raw);
        // 会话按原格式写回，扩展名必须一致，否则会出现「后缀是 tsv、内容是 csv」
        match target.extension().and_then(|e| e.to_str()) {
            None => {
                target.set_extension(self.ext.clone());
            }
            Some(ext) if ext.eq_ignore_ascii_case(&self.ext) => {}
            Some(ext) => {
                self.save_as_error = Some(format!(
                    "另存为请使用与原文件相同的扩展名 .{}（当前输入 .{ext}）",
                    self.ext
                ));
                return;
            }
        }
        if self.session.is_none() {
            self.save_as_error = Some("没有可保存的修改".to_string());
            return;
        }

        // unmap 会把 active sheet 清零，先记下来，重开后恢复
        self.reload_sheet = self.doc.as_ref().map(|doc| doc.active_sheet());
        if let Some(doc) = self.doc.as_mut() {
            doc.unmap();
        }
        let result = match self.session.as_mut() {
            Some(session) => session.save(Some(&target)),
            None => return,
        };
        if let Some(doc) = self.doc.as_mut() {
            doc.remap();
        }

        match result {
            Ok(report) => {
                self.save_notice = Some(SaveNotice::from_report(report));
                self.save_as = None;
                self.save_as_error = None;
                self.search.reset();
                self.search_open = false;
                self.search_input.clear();
                self.search_case = false;
                self.search_current_col = false;
                self.search_jump_pending = false;
                self.repaint_pending = true;
                // 切换到新文件（标题/内容都跟着新文件）
                self.reload_path(target);
            }
            Err(err) => self.save_as_error = Some(err.to_string()),
        }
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

        match result {
            Ok(report) => {
                self.save_notice = Some(SaveNotice::from_report(report));
                // xlsx 的 doc.remap() 不重新解析，必须重开 Doc，否则「文件已改、界面没变」
                self.after_save_ok();
            }
            Err(err) => {
                self.save_notice = Some(SaveNotice::from_error(err));
            }
        }
        self.repaint_pending = true;
    }

    /// 底部常驻提示条：保存结果 + 逐条 warnings（REQ-067，不允许静默降级）。
    fn save_notice_panel(&mut self, ui: &mut egui::Ui) {
        let Some(notice) = self.save_notice.as_ref() else {
            return;
        };
        // 底部面板首帧按 interact_size 定高，内容多时会被裁；显式给一个够高的
        // min_size，再 request_repaint 一次，保证 warnings 立刻逐条可见。
        // 面板最多占窗口 40%：warnings 再多也不能把表格挤没，超出部分在面板内滚动
        let max_height = (ui.available_height() * 0.40).max(80.0);
        let mut rows = 2 + usize::from(notice.info.is_some());
        if notice.error.is_some() {
            rows += 1;
        }
        if !notice.warnings.is_empty() {
            rows += 1; // 「保存提示：」标题
        }
        let base_height = 12.0 + 22.0 * rows as f32;
        let warn_height =
            (notice.warnings.len() as f32 * 22.0).min((max_height - base_height).max(0.0));
        let min_height = (base_height + warn_height).min(max_height);
        let mut dismiss = false;
        let mut save_as_clicked = false;
        egui::Panel::bottom("save_notice")
            .min_size(min_height)
            .show(ui, |ui| {
                ui.add_space(2.0);
                match &notice.error {
                    Some(err) => {
                        ui.colored_label(ERR_COLOR, format!("保存失败：{err}"));
                        ui.horizontal(|ui| {
                            ui.label("原有改动仍保留在界面上，可重试（Ctrl+S）；或另存到别处：");
                            if ui.button("另存为…").clicked() {
                                save_as_clicked = true;
                            }
                        });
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
                if let Some(info) = &notice.info {
                    ui.colored_label(WARN_COLOR, info);
                }
                if !notice.warnings.is_empty() {
                    ui.label("保存提示：");
                    egui::ScrollArea::vertical()
                        .id_salt("save_warnings")
                        .max_height(warn_height.max(22.0))
                        .show(ui, |ui| {
                            for warning in &notice.warnings {
                                ui.colored_label(WARN_COLOR, format!("• {warning}"));
                            }
                        });
                }
                if ui.button("知道了").clicked() {
                    dismiss = true;
                }
            });
        if save_as_clicked {
            self.open_save_as();
        }
        if dismiss {
            self.save_notice = None;
        }
    }

    /// 本帧键盘 → [`edit::Key`]。跳转对话框打开时不抢键盘。
    fn handle_edit_keys(&mut self, ctx: &egui::Context) {
        // 任何弹窗/文本输入打开时都不能把键盘喂给表格：
        // 否则在筛选/另存为/打开文件的输入框里打字会去改选中的单元格。
        if self.goto.visible
            || self.search_open
            || self.filter_dialog.is_some()
            || self.save_as.is_some()
            || self.open_dialog.is_some()
            || self.close_confirm
        {
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        if matches!(
            doc.scan(),
            ScanState::Scanning { .. } | ScanState::Failed(_)
        ) {
            return;
        }
        if doc.col_count() == 0 || doc.row_count() == 0 {
            return;
        }
        if self.edit.is_editing() {
            // 文本、IME、光标、选区、复制粘贴都归 TextEdit；这里只抢提交类按键
            let shift = ctx.input(|i| i.modifiers.shift);
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
                self.feed_key(if shift {
                    edit::Key::ShiftEnter
                } else {
                    edit::Key::Enter
                });
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab)) {
                self.feed_key(if shift {
                    edit::Key::ShiftTab
                } else {
                    edit::Key::Tab
                });
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.feed_key(edit::Key::Esc);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
                self.feed_key(edit::Key::CtrlS);
            }
            return;
        }

        // 导航态 Ctrl+C：复制当前选中格（编辑态的复制已交给上面的 TextEdit）
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::C)) {
            self.copy_selected_cell(ctx);
            return;
        }

        for key in collect_edit_keys(ctx) {
            self.feed_key(key);
        }
    }

    /// 把一个逻辑按键喂给状态机并执行动作（测试也直接调它）。
    fn feed_key(&mut self, key: edit::Key) {
        if self.edit.is_editing() {
            // 文本/光标/IME 由 TextEdit 负责，这里只处理提交类按键；
            // Char 分支是给测试直接驱动用的（真实 UI 不会走到）。
            match key {
                edit::Key::Enter => {
                    self.commit_editing_text();
                    self.feed_key(edit::Key::Enter);
                }
                edit::Key::ShiftEnter => {
                    self.commit_editing_text();
                    self.feed_key(edit::Key::ShiftEnter);
                }
                edit::Key::Tab => {
                    self.commit_editing_text();
                    self.feed_key(edit::Key::Tab);
                }
                edit::Key::ShiftTab => {
                    self.commit_editing_text();
                    self.feed_key(edit::Key::ShiftTab);
                }
                edit::Key::CtrlS => {
                    self.commit_editing_text();
                    self.save_now();
                }
                edit::Key::Esc => {
                    let _ = self.edit.on_key(edit::Key::Esc, "");
                    self.edit_text.clear();
                    self.edit_focus = false;
                    sync_edit_view(&self.edit, &mut self.table);
                    self.search.invalidate();
                }
                edit::Key::Char(ch) => self.edit_text.push(ch),
                _ => {}
            }
            return;
        }
        // 只读：编辑类按键一律拦下并给原因；导航键仍然可用（REQ-065 / REQ-070）
        if !self.edit_enabled() && is_edit_entry_key(key) {
            self.show_edit_blocked();
            return;
        }
        let current = self.selected_cell_value();
        let action = self.edit.on_key(key, &current);
        self.apply_edit_action(action);
    }

    fn apply_edit_action(&mut self, action: Action) {
        match action {
            Action::StartEdit | Action::StartEditOverwrite => {
                self.edit_text = self.edit.buffer().to_string();
                self.edit_focus = true;
            }
            Action::Cancel => {
                self.edit_text.clear();
                self.edit_focus = false;
            }
            Action::None | Action::MoveTo { .. } => {}
            Action::Commit { row, col, value } => self.commit_cell(row, col, value),
            Action::CommitThenSave { row, col, value } => {
                // 契约：先落值、再保存；不移动选中格
                self.commit_cell(row, col, value);
                self.save_now();
            }
            Action::ClearCell { row, col } => self.commit_cell(row, col, String::new()),
            Action::Undo => {
                let undone = self
                    .session
                    .as_mut()
                    .map(|session| session.undo())
                    .unwrap_or(false);
                let target = if undone {
                    self.undo_cells.pop().flatten()
                } else {
                    None
                };
                // 撤销追加行后行数会变；内容也变了，搜索必须重扫
                self.search.invalidate();
                self.rebuild_appended_view();
                self.refresh_edit_dimensions();
                // P3：光标跟随被撤销的单元格
                if let Some((row, col)) = target {
                    let (rows, cols) = self.edit.dimensions();
                    if rows > 0 && cols > 0 {
                        let row = row.min(rows - 1);
                        let col = col.min(cols - 1);
                        let _ = self.edit.select(row, col);
                        sync_edit_view(&self.edit, &mut self.table);
                        self.table.reveal(row, col);
                    }
                }
            }
            Action::RequestSave => self.save_now(),
        }
        sync_edit_view(&self.edit, &mut self.table);
        let (row, col) = self.edit.selection();
        self.table.reveal(row, col);
    }

    /// 把显示坐标的一格写进编辑会话；错误（越界/只读）用中文提示。
    fn commit_cell(&mut self, row: usize, col: usize, value: String) {
        if !self.ensure_session() {
            return;
        }
        let doc_row = self.absolute_row(row);
        let result = match self.session.as_mut() {
            Some(session) => session.set_cell(doc_row, col, value),
            None => return,
        };
        match result {
            Ok(()) => {
                self.undo_cells.push(Some((row, col)));
                self.search.invalidate();
            }
            Err(err) => self.show_info(err.to_string()),
        }
    }

    /// 在数据末尾追加一行（REQ-066），并直接进入编辑让用户开始输入。
    fn append_row(&mut self) {
        if !self.ensure_session() {
            return;
        }
        let ncols = self.doc.as_ref().map(|doc| doc.col_count()).unwrap_or(0);
        if ncols == 0 {
            return;
        }
        let result = match self.session.as_mut() {
            Some(session) => session.append_row(vec![String::new(); ncols]),
            None => return,
        };
        match result {
            Ok(()) => {
                self.undo_cells.push(None);
                self.rebuild_appended_view();
                // 新追加的行可能不满足当前筛选：清掉筛选，别让用户「加了却看不见」
                let appended_index = self
                    .session
                    .as_ref()
                    .map(|session| session.appended_rows().len().saturating_sub(1))
                    .unwrap_or(0);
                let visible = self
                    .view
                    .as_ref()
                    .map(|view| view.appended.contains(&appended_index))
                    .unwrap_or(true);
                if !visible && self.filters.is_active() {
                    self.filters.clear_all();
                    self.rebuild_view();
                    self.show_info("已清除筛选，以显示新追加的行".to_string());
                }
                self.refresh_edit_dimensions();
                let last = self.edit.dimensions().0.saturating_sub(1);
                let _ = self.edit.select(last, 0);
                let action = self.edit.on_double_click("");
                self.apply_edit_action(action);
                self.repaint_pending = true;
            }
            Err(err) => self.show_info(err.to_string()),
        }
    }

    /// 首次编辑时才建会话（文本文件会全量快照，不能每个文件都建）。
    fn ensure_session(&mut self) -> bool {
        if self.session.is_some() {
            return true;
        }
        if !self.edit_enabled() {
            self.show_edit_blocked();
            return false;
        }
        let Some(doc) = self.doc.as_ref() else {
            return false;
        };
        self.session = Some(EditSession::new(doc));
        true
    }

    /// 是否可以修改内容：只读（大文件 / xls / ods）与扫描中/失败都不行。
    fn edit_enabled(&self) -> bool {
        let Some(doc) = self.doc.as_ref() else {
            return false;
        };
        if doc.read_only() {
            return false;
        }
        !matches!(
            doc.scan(),
            ScanState::Scanning { .. } | ScanState::Failed(_)
        )
    }

    fn selected_cell_value(&self) -> String {
        let (row, col) = self.edit.selection();
        self.cell_display_value(row, col)
    }

    /// 重算视图缓存。**只在**筛选/排序/文档/表头/追加行变化时调用，绝不每帧。
    fn rebuild_view(&mut self) {
        let Some(doc) = self.doc.as_ref() else {
            self.view = None;
            return;
        };
        let first = usize::from(self.header_row);
        let active = self.filters.is_active() || self.sort.is_some();
        let doc_rows = if active {
            view::visible_rows_from(doc, &self.filters, self.sort.as_ref(), first)
        } else {
            Vec::new()
        };
        let appended = match self.session.as_ref() {
            Some(session) => session
                .appended_rows()
                .iter()
                .enumerate()
                .filter(|(_, fields)| self.filters.row_matches(fields))
                .map(|(i, _)| i)
                .collect(),
            None => Vec::new(),
        };
        self.view = Some(ViewCache {
            doc_rows,
            appended,
            active,
            rows: doc.row_count(),
            cols: doc.col_count(),
        });
    }

    /// 只重算「追加行是否通过筛选」，复用已算好的 Doc 行序列。
    ///
    /// 追加/撤销追加时 Doc 没变，不该为一行追加把百万行再过滤一遍。
    fn rebuild_appended_view(&mut self) {
        let Some(mut view) = self.view.take() else {
            self.rebuild_view();
            return;
        };
        let appended = match self.session.as_ref() {
            Some(session) => session
                .appended_rows()
                .iter()
                .enumerate()
                .filter(|(_, fields)| self.filters.row_matches(fields))
                .map(|(i, _)| i)
                .collect(),
            None => Vec::new(),
        };
        view.appended = appended;
        self.view = Some(view);
    }

    /// 视图里显示的 Doc 数据行数（不含追加行）。
    fn view_doc_len(&self) -> usize {
        match &self.view {
            Some(view) if view.active => view.doc_rows.len(),
            _ => self
                .doc
                .as_ref()
                .map(|doc| table::display_rows(doc.row_count(), self.header_row))
                .unwrap_or(0),
        }
    }

    /// 显示行 → Doc 原始行号（数据行）。落在追加行返回 None。
    /// 复制用的文本：显示坐标 → 显示值（含筛选/排序映射、未保存编辑、追加行）。
    fn copy_text_for(&self, display_row: usize, col: usize) -> Option<String> {
        let doc = self.doc.as_ref()?;
        if col >= doc.col_count() || display_row >= self.display_row_count() {
            return None;
        }
        Some(self.cell_display_value(display_row, col))
    }

    /// 复制当前选中格，并在底部给一次性提示（成功/失败都不静默）。
    fn copy_selected_cell(&mut self, ctx: &egui::Context) {
        let (row, col) = self.edit.selection();
        let Some(text) = self.copy_text_for(row, col) else {
            return;
        };
        let copied = copy_to_clipboard(&text);
        let (message, error) = if copied {
            ("已复制", false)
        } else if cfg!(windows) {
            ("复制失败（剪贴板不可用）", true)
        } else {
            ("当前平台不支持复制", true)
        };
        self.copy_toast = Some(CopyToast {
            text: message.to_string(),
            error,
            until: ctx.input(|i| i.time) + 1.0,
        });
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }

    fn doc_row_at_view(&self, display_row: usize) -> Option<usize> {
        match &self.view {
            Some(view) if view.active => view.doc_rows.get(display_row).copied(),
            _ => {
                let doc = self.doc.as_ref()?;
                let row = display_row + usize::from(self.header_row);
                (row < doc.row_count()).then_some(row)
            }
        }
    }

    /// 显示行 → 追加行下标（session.appended_rows() 的下标）。
    fn appended_at_view(&self, display_row: usize) -> Option<usize> {
        let k = display_row.checked_sub(self.view_doc_len())?;
        self.view.as_ref()?.appended.get(k).copied()
    }

    /// 当前视图的总显示行数（Doc 可见数据行 + 可见追加行）。
    fn display_row_count(&self) -> usize {
        self.view_doc_len()
            + self
                .view
                .as_ref()
                .map(|view| view.appended.len())
                .unwrap_or(0)
    }

    /// 显示行 → 会话/Doc 的绝对行号（追加行排在 Doc 全部行之后）。
    fn absolute_row(&self, row: usize) -> usize {
        if let Some(doc_row) = self.doc_row_at_view(row) {
            return doc_row;
        }
        if let Some(index) = self.appended_at_view(row) {
            if let Some(session) = &self.session {
                return session.appended_start() + index;
            }
        }
        row
    }

    /// 单元格当前显示值：先看未保存的编辑，再回落到追加行 / `Doc`。
    fn cell_display_value(&self, row: usize, col: usize) -> String {
        let Some(doc) = self.doc.as_ref() else {
            return String::new();
        };
        let doc_row = self.doc_row_at_view(row);
        let appended_index = self.appended_at_view(row);
        let abs_row = doc_row
            .or_else(|| {
                appended_index.and_then(|index| {
                    self.session
                        .as_ref()
                        .map(|session| session.appended_start() + index)
                })
            })
            .unwrap_or(row);
        if let Some(value) = self
            .session
            .as_ref()
            .and_then(|session| session.edited_cell(abs_row, col))
        {
            return value.to_string();
        }
        if let Some(index) = appended_index {
            if let Some(fields) = self
                .session
                .as_ref()
                .and_then(|session| session.appended_rows().get(index))
            {
                return fields.get(col).cloned().unwrap_or_default();
            }
        }
        if let Some(doc_row) = doc_row {
            return doc
                .page(doc_row, 1)
                .into_iter()
                .next()
                .and_then(|cells| cells.get(col).cloned())
                .unwrap_or_default();
        }
        String::new()
    }

    /// 只读时尝试编辑：给出具体中文原因（REQ-065 / REQ-070）。
    fn show_edit_blocked(&mut self) {
        let msg = if matches!(self.ext.as_str(), "xls" | "ods") {
            "该格式暂不支持保存，可以查看或用其他工具转换".to_string()
        } else if self
            .doc
            .as_ref()
            .map(|doc| doc.read_only())
            .unwrap_or(false)
        {
            "文件较大，已以只读方式打开，不能编辑".to_string()
        } else {
            return;
        };
        self.show_info(msg);
    }

    /// 底部提示条追加一条信息（保留已有 warnings，不覆盖）。
    fn show_info(&mut self, msg: String) {
        match self.save_notice.as_mut() {
            Some(notice) => {
                if notice.info.as_deref() != Some(msg.as_str()) {
                    notice.info = Some(msg);
                    self.repaint_pending = true;
                }
            }
            None => {
                self.save_notice = Some(SaveNotice::from_info(msg));
                self.repaint_pending = true;
            }
        }
    }

    /// 处理表格本帧的单击 / 双击。点走即提交由 `EditState::select` 负责。
    fn handle_table_clicks(&mut self) {
        if let Some(col) = self.table.take_filter_click() {
            self.open_filter(col);
            return;
        }
        if let Some(col) = self.table.take_header_click() {
            self.sort = view::toggle_sort(self.sort, col);
            self.rebuild_view();
            self.refresh_edit_dimensions();
            return;
        }
        if let Some((row, col)) = self.table.take_double_click() {
            if !self.edit_enabled() {
                self.show_edit_blocked();
                return;
            }
            // 编辑中双击另一格：先提交旧格的 TextEdit 文本，再进入新格
            self.commit_editing_text();
            let action = self.edit.select(row, col);
            self.apply_edit_action(action);
            let current = self.cell_display_value(row, col);
            let action = self.edit.on_double_click(&current);
            self.apply_edit_action(action);
            return;
        }
        if let Some((row, col)) = self.table.take_click() {
            // 同格单击保持编辑态（与 Excel 一致）
            if self.edit.is_editing() && (row, col) == self.edit.selection() {
                return;
            }
            self.commit_editing_text();
            let action = self.edit.select(row, col);
            self.apply_edit_action(action);
        }
    }

    fn refresh_edit_dimensions(&mut self) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let rows = self.display_row_count();
        let ncols = doc.col_count();
        self.edit.set_dimensions(rows, ncols);
        sync_edit_view(&self.edit, &mut self.table);
    }

    /// 保存成功后刷新数据源：xlsx 必须重开 Doc（remap 不重新解析）。
    fn after_save_ok(&mut self) {
        if self
            .doc
            .as_ref()
            .map(|doc| doc.is_workbook())
            .unwrap_or(false)
        {
            self.reload_doc();
        } else {
            self.reload_sheet = None;
            self.undo_cells.clear();
            self.rebuild_view();
            self.refresh_edit_dimensions();
        }
    }

    /// 重开当前文件，保留表头/冻结/列宽/滚动与选中格。
    /// 重开文件后，等后台解析出 sheet 列表，恢复到保存前的 active sheet。
    fn apply_pending_sheet(&mut self) {
        let Some(index) = self.pending_sheet else {
            return;
        };
        if self.is_scanning() || self.is_scan_failed() {
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            self.pending_sheet = None;
            return;
        };
        if index >= doc.sheets().len() {
            self.pending_sheet = None;
            return;
        }
        let _ = self.doc.as_mut().unwrap().select_sheet(index);
        self.pending_sheet = None;
        self.search.invalidate();
        self.view = None;
        self.rebuild_view();
        self.edit = edit::EditState::new(0, 0);
        self.edit_text.clear();
        self.edit_focus = false;
        self.undo_cells.clear();
        self.table.sync_selection((0, 0));
        self.table.pending_row = Some(0);
        self.table.pending_col = Some(0);
        let cols = self.doc.as_ref().map(|doc| doc.col_count()).unwrap_or(0);
        self.table.ensure_cols(cols);
        self.refresh_edit_dimensions();
        self.repaint_pending = true;
    }

    fn reload_doc(&mut self) {
        let Some(path) = self.doc.as_ref().map(|doc| doc.path().to_path_buf()) else {
            return;
        };
        self.reload_path(path);
    }

    /// 重开到指定路径（另存为成功后切换过去）。
    fn reload_path(&mut self, path: PathBuf) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let (sel_row, sel_col) = self.edit.selection();
        // 保存/另存为重开后恢复保存前的 active sheet，别跳回 sheet0。
        // unmap 会清零 active sheet，所以优先用 save_now 记下的值。
        let old_sheet = self
            .reload_sheet
            .take()
            .unwrap_or_else(|| self.doc.as_ref().map(|doc| doc.active_sheet()).unwrap_or(0));
        match Doc::open(&path) {
            Ok(mut doc) => {
                // xlsx 的 sheet 名可能要等后台解析；就绪前先记下目标，下一帧再恢复
                let restored = old_sheet > 0
                    && old_sheet < doc.sheets().len()
                    && doc.select_sheet(old_sheet).is_ok();
                self.pending_sheet = if old_sheet > 0 && !restored {
                    Some(old_sheet)
                } else {
                    None
                };
                self.ext = ext;
                let ncols = doc.col_count();
                let rows = table::display_rows(doc.row_count(), self.header_row);
                self.doc = Some(doc);
                self.session = None;
                self.edit = edit::EditState::new(rows, ncols);
                self.undo_cells.clear();
                if rows > 0 && ncols > 0 {
                    self.edit
                        .select(sel_row.min(rows - 1), sel_col.min(ncols - 1));
                }
                self.table.ensure_cols(ncols);
                self.rebuild_view();
                sync_edit_view(&self.edit, &mut self.table);
                self.search.invalidate();
                self.error = None;
                self.repaint_pending = true;
            }
            Err(err) => self.error = Some(err.to_string()),
        }
    }

    /// 标题：文件名 + 未保存标记 `*`（REQ-062）。
    fn title_text(&self) -> String {
        match self.doc.as_ref() {
            None => "csv-reader".to_string(),
            Some(doc) => {
                let name = doc
                    .path()
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "未命名".to_string());
                let dirty = self.session.as_ref().map(|s| s.dirty()).unwrap_or(false);
                if dirty {
                    format!("* {name} - csv-reader")
                } else {
                    format!("{name} - csv-reader")
                }
            }
        }
    }

    /// 底部复制提示：浮层，不参与布局（避免出现/消失时挤动表格）。
    fn copy_toast_bar(&mut self, ui: &mut egui::Ui) {
        let Some((text, error, until)) = self
            .copy_toast
            .as_ref()
            .map(|toast| (toast.text.clone(), toast.error, toast.until))
        else {
            return;
        };
        let now = ui.ctx().input(|i| i.time);
        if now >= until {
            self.copy_toast = None;
            return;
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64((until - now).max(0.05)));

        // 直接在屏幕底部画浮层：不参与布局（不挤动表格），也避免 Area 的层级开销
        let color = if error {
            ERR_COLOR
        } else {
            ui.visuals().text_color()
        };
        let galley = ui.painter().layout_no_wrap(
            text,
            egui::FontId::proportional(14.0),
            color,
        );
        let padding = egui::vec2(14.0, 6.0);
        let size = galley.size() + padding * 2.0;
        let screen = ui.ctx().viewport_rect();
        let rect = egui::Rect::from_center_size(
            egui::pos2(screen.center().x, screen.bottom() - 36.0),
            size,
        );
        let painter = ui.painter();
        painter.rect_filled(rect, egui::CornerRadius::same(6), ui.visuals().extreme_bg_color);
        painter.galley(rect.min + padding, galley, color);
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let title = self.title_text();
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
    }

    /// 全部追加/文档行数（未筛选），工具栏显示「视图 N / 共 M 行」用。
    fn total_display_rows(&self) -> usize {
        self.doc
            .as_ref()
            .map(|doc| table::display_rows(doc.row_count(), self.header_row))
            .unwrap_or(0)
            + self
                .session
                .as_ref()
                .map(|session| session.appended_rows().len())
                .unwrap_or(0)
    }

    /// 打开某列的筛选弹窗：先扫一遍该列的值（有上限），再按现有筛选预填。
    fn open_filter(&mut self, col: usize) {
        // 打开弹窗前先把正在编辑的单元格提交，别让字符继续留在那里
        self.commit_editing_text();
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let first = usize::from(self.header_row);
        let (values, capped) = distinct_column_values(doc, col, first, 50_000, 200);
        let existing = self.filters.get(col).cloned();
        let mut dialog = FilterDialog {
            col,
            mode: FilterMode::Values,
            values: values
                .into_iter()
                .map(|value| {
                    let checked = matches!(
                        &existing,
                        Some(Filter::Values(values)) if values.iter().any(|v| v == &value)
                    );
                    (value, checked)
                })
                .collect(),
            contains: String::new(),
            cmp: Cmp::Eq,
            operand: String::new(),
            capped,
            error: None,
        };
        match existing {
            Some(Filter::Contains(text)) => {
                dialog.mode = FilterMode::Contains;
                dialog.contains = text;
            }
            Some(Filter::Compare(cmp, operand)) => {
                dialog.mode = FilterMode::Compare;
                dialog.cmp = cmp;
                dialog.operand = operand;
            }
            Some(Filter::Values(_)) | None => {}
        }
        self.filter_focus = dialog.mode != FilterMode::Values;
        self.filter_dialog = Some(dialog);
    }

    /// 点「打开文件」：**先提交正在编辑的单元格**，再走平台分支。
    ///
    /// 合并说明：这里同时保留了两条修复——
    /// - 来自 PR #3：`commit_editing_text()` 必须在**任何**打开路径之前调用，
    ///   否则用户正在编辑的内容会随着文件切换被丢弃；
    /// - 来自 PR #4：Windows 用系统原生文件浏览器，其它平台回退到零依赖路径输入框。
    fn open_open_dialog(&mut self) {
        // PR #3：打开任何文件前先把编辑缓冲落进会话，避免丢改动。
        self.commit_editing_text();

        #[cfg(windows)]
        {
            // rfd 的 pick_file 是阻塞调用：Windows 上原生对话框自带消息循环，
            // 直接调用可接受（本次开发机无法目视验证拖动窗口的表现）。
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("表格文件", &["csv", "tsv", "txt", "xlsx", "xls", "ods"])
                .pick_file()
            {
                if let Err(message) = self.open_path(&path.to_string_lossy()) {
                    // 打开失败：self.error 已由 load 写好（现有错误提示）；
                    // 同时把路径框打开，方便用户改路径。
                    self.open_dialog = Some(path.display().to_string());
                    self.open_focus = true;
                    self.open_error = Some(message);
                }
            }
        }

        #[cfg(not(windows))]
        {
            self.open_dialog = Some(String::new());
            self.open_focus = true;
            self.open_error = None;
        }
    }

    /// 「打开文件」路径弹窗（零依赖，替代系统文件对话框）。
    fn open_window(&mut self, ui: &mut egui::Ui) {
        let Some(mut path) = self.open_dialog.clone() else {
            return;
        };
        let mut open = false;
        let mut cancel = false;
        egui::Window::new("打开文件")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ui.ctx(), |ui| {
                ui.label("输入文件路径（支持 csv / tsv / txt / xlsx / xls / ods）：");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut path)
                        .desired_width(440.0)
                        .hint_text("例如 C:\\data\\a.csv"),
                );
                if self.open_focus {
                    resp.request_focus();
                    self.open_focus = false;
                }
                if resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter)) {
                    open = true;
                }
                ui.horizontal(|ui| {
                    if ui.button("打开").clicked() {
                        open = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
                if let Some(err) = &self.open_error {
                    ui.colored_label(ERR_COLOR, err);
                }
            });
        self.open_dialog = Some(path.clone());
        if cancel {
            self.open_dialog = None;
            self.open_error = None;
            return;
        }
        if open {
            match self.open_path(&path) {
                Ok(()) => {
                    self.open_dialog = None;
                    self.open_error = None;
                }
                Err(message) => self.open_error = Some(message),
            }
        }
    }

    /// 从路径打开文件；错误返回中文文案（同时 `load` 会写进 `self.error`）。
    fn open_path(&mut self, raw: &str) -> Result<(), String> {
        let path = raw.trim();
        if path.is_empty() {
            return Err("请输入文件路径".to_string());
        }
        self.load(path.to_string());
        match &self.error {
            Some(err) => Err(err.clone()),
            None => Ok(()),
        }
    }

    fn filter_window(&mut self, ui: &mut egui::Ui) {
        let Some(mut dialog) = self.filter_dialog.take() else {
            return;
        };
        let column_name = self
            .column_titles()
            .get(dialog.col)
            .cloned()
            .unwrap_or_default();
        let mut apply = false;
        let mut clear = false;
        let mut cancel = false;
        egui::Window::new(format!("筛选：{column_name}"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut dialog.mode, FilterMode::Values, "勾选值");
                    ui.radio_value(&mut dialog.mode, FilterMode::Contains, "包含");
                    ui.radio_value(&mut dialog.mode, FilterMode::Compare, "比较");
                });
                match dialog.mode {
                    FilterMode::Values => {
                        if dialog.values.is_empty() {
                            ui.label("这一列没有可筛选的值");
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("filter_values")
                            .max_height(220.0)
                            .show(ui, |ui| {
                                for (value, checked) in &mut dialog.values {
                                    ui.checkbox(checked, value.as_str());
                                }
                            });
                        if dialog.capped {
                            ui.weak("值太多，只列出前 200 个；可用「包含」筛选全表");
                        }
                    }
                    FilterMode::Contains => {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut dialog.contains)
                                .hint_text("包含文本（不区分大小写）")
                                .desired_width(260.0),
                        );
                        if self.filter_focus {
                            resp.request_focus();
                            self.filter_focus = false;
                        }
                    }
                    FilterMode::Compare => {
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("filter_cmp")
                                .selected_text(cmp_label(dialog.cmp))
                                .show_ui(ui, |ui| {
                                    for cmp in
                                        [Cmp::Eq, Cmp::Ne, Cmp::Lt, Cmp::Le, Cmp::Gt, Cmp::Ge]
                                    {
                                        ui.selectable_value(&mut dialog.cmp, cmp, cmp_label(cmp));
                                    }
                                });
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut dialog.operand)
                                    .hint_text("操作数")
                                    .desired_width(160.0),
                            );
                            if self.filter_focus {
                                resp.request_focus();
                                self.filter_focus = false;
                            }
                        });
                    }
                }
                if let Some(err) = &dialog.error {
                    ui.colored_label(ERR_COLOR, err);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("应用").clicked() {
                        apply = true;
                    }
                    if ui.button("清除此列筛选").clicked() {
                        clear = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
            });

        if cancel {
            return;
        }
        if clear {
            self.filters.clear(dialog.col);
            self.rebuild_view();
            self.refresh_edit_dimensions();
            return;
        }
        if apply {
            match build_filter(&dialog) {
                Ok(filter) => {
                    self.filters.set(dialog.col, filter);
                    self.rebuild_view();
                    self.refresh_edit_dimensions();
                    return;
                }
                Err(message) => dialog.error = Some(message),
            }
        }
        self.filter_dialog = Some(dialog);
    }

    /// 打开/聚焦搜索框（Ctrl+F）。
    fn open_search(&mut self) {
        self.commit_editing_text();
        self.search_open = true;
        self.search_focus = true;
        self.search.set_query(&self.search_input);
        self.search_jump_pending = true;
        self.repaint_pending = true;
    }

    fn close_search(&mut self) {
        self.search_open = false;
        self.search.reset();
        self.search_jump_pending = false;
    }

    /// 每帧推进一帧搜索预算（REQ-050；百万行不同步扫）。
    fn advance_search(&mut self, ctx: &egui::Context) {
        if !self.search_open {
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        if matches!(
            doc.scan(),
            ScanState::Scanning { .. } | ScanState::Failed(_)
        ) {
            return;
        }
        if self.search_current_col {
            self.search
                .set_scope_current_column_only(Some(self.edit.selection().1));
        } else {
            self.search.set_scope_current_column_only(None);
        }
        // 每帧预算 4096 行（Search::DEFAULT_BUDGET_ROWS），百万行不同步扫完
        let more = self.search.advance(doc, 4096);
        if more {
            ctx.request_repaint();
        }
        if self.search_jump_pending && (!self.search.is_scanning() || self.search.count() > 0) {
            self.search_jump_pending = false;
            self.jump_search();
        }
    }

    /// 命中行 → 显示行（表头不计）。命中在表头里返回 None。
    fn display_row_for_doc_row(&self, doc_row: usize) -> Option<usize> {
        let doc = self.doc.as_ref()?;
        if doc_row >= doc.row_count() {
            return None;
        }
        let first = usize::from(self.header_row);
        if doc_row < first {
            return None;
        }
        match &self.view {
            Some(view) if view.active => view.doc_rows.iter().position(|&row| row == doc_row),
            _ => Some(doc_row - first),
        }
    }

    /// 跳到当前命中：选中并滚到可视区；命中的是表头行则跳过。
    ///
    /// 命中行可能被列筛选藏起来：这时先清筛选，否则会跳到看不见的行（接线要求 3）。
    fn jump_search(&mut self) {
        if self.search.count() == 0 {
            return;
        }
        if self.filters.is_active() {
            if let Some((doc_row, _)) = self.search.current() {
                if self.display_row_for_doc_row(doc_row).is_none() {
                    self.filters.clear_all();
                    self.rebuild_view();
                    self.refresh_edit_dimensions();
                    // 清筛选不能静默：否则用户的筛选条件会莫名其妙消失
                    self.show_info("已清除筛选，以显示搜索命中".to_string());
                }
            }
        }
        let count = self.search.count();
        for _ in 0..count.max(1) {
            let Some((doc_row, col)) = self.search.current() else {
                return;
            };
            if let Some(display_row) = self.display_row_for_doc_row(doc_row) {
                self.commit_editing_text();
                let _ = self.edit.select(display_row, col);
                sync_edit_view(&self.edit, &mut self.table);
                // 只把命中滚进可视区；已经可见就别整表跳位（否则点一次闪一次）
                self.table.reveal(display_row, col);
                return;
            }
            self.search.next();
        }
    }

    fn search_bar(&mut self, ui: &mut egui::Ui) {
        if !self.search_open {
            return;
        }
        // Esc 关闭搜索（搜索框是当前文本输入，优先于单元格 Esc）
        if ui
            .ctx()
            .input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.close_search();
            return;
        }
        let mut close = false;
        let mut next = false;
        let mut prev = false;
        let mut query_changed = false;
        let mut case_changed = false;
        egui::Panel::top("search_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("搜索");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.search_input)
                        .desired_width(220.0)
                        .hint_text("关键字"),
                );
                if self.search_focus {
                    resp.request_focus();
                    self.search_focus = false;
                }
                if resp.changed() {
                    query_changed = true;
                }
                if resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter)) {
                    if ui.ctx().input(|i| i.modifiers.shift) {
                        prev = true;
                    } else {
                        next = true;
                    }
                }
                if ui.checkbox(&mut self.search_case, "区分大小写").changed() {
                    case_changed = true;
                }
                ui.checkbox(&mut self.search_current_col, "仅当前列");
                ui.separator();
                // 固定宽度的计数：位数变化不再挤动后面的按钮（避免整条栏跳动）
                let counter = if self.search.is_scanning() {
                    format!(
                        "搜索中… {}/{}",
                        self.search.scanned_rows(),
                        self.search.total_rows()
                    )
                } else {
                    format!(
                        "第 {} / 共 {} 个",
                        self.search.current_index(),
                        self.search.count()
                    )
                };
                ui.add_sized(
                    [190.0, ui.spacing().interact_size.y],
                    egui::Label::new(counter),
                );
                if ui.button("上一个").clicked() {
                    prev = true;
                }
                if ui.button("下一个").clicked() {
                    next = true;
                }
                if ui.button("关闭").clicked() {
                    close = true;
                }
            });
        });
        if query_changed {
            self.search.set_query(&self.search_input);
            self.search_jump_pending = true;
        }
        if case_changed {
            self.search.set_case_sensitive(self.search_case);
            self.search_jump_pending = true;
        }
        if close {
            self.close_search();
            return;
        }
        if prev {
            self.search.prev();
            self.search_jump_pending = false;
            self.jump_search();
        }
        if next {
            self.search.next();
            self.search_jump_pending = false;
            self.jump_search();
        }
    }

    /// 有多个 sheet 才显示标签栏；单 sheet（csv 等）不凭空长出一条栏。
    fn has_sheet_tabs(&self) -> bool {
        if self.is_scanning() || self.is_scan_failed() {
            return false;
        }
        self.doc
            .as_ref()
            .map(|doc| doc.sheets().len() > 1)
            .unwrap_or(false)
    }

    fn sheet_tabs(&mut self, ui: &mut egui::Ui) {
        if !self.has_sheet_tabs() {
            return;
        }
        let (active, names) = {
            let Some(doc) = self.doc.as_ref() else {
                return;
            };
            (
                doc.active_sheet(),
                doc.sheets()
                    .iter()
                    .map(|sheet| sheet.name.clone())
                    .collect::<Vec<_>>(),
            )
        };
        let mut clicked = None;
        egui::Panel::top("sheet_tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                for (index, name) in names.iter().enumerate() {
                    if ui.selectable_label(index == active, name).clicked() && index != active {
                        clicked = Some(index);
                    }
                }
            });
        });
        if let Some(index) = clicked {
            self.switch_sheet(index);
        }
    }

    /// 切 sheet：提交当前编辑 → 切 Doc → 同步会话 → 搜索失效/重建视图 →
    /// 重置筛选/排序/选中/滚动（V1 不做 per-sheet 视图状态，切换即重置且会提示）。
    fn switch_sheet(&mut self, index: usize) {
        let Some(current) = self.doc.as_ref().map(|doc| doc.active_sheet()) else {
            return;
        };
        if current == index {
            return;
        }
        // 1) 先把正在编辑的单元格提交；切之前关掉残留的筛选弹窗
        //    （否则旧 sheet 的条件会被套到新 sheet 上）
        self.commit_editing_text();
        self.filter_dialog = None;
        self.filter_focus = false;
        // 2) 切换 Doc
        let select_result = match self.doc.as_mut() {
            Some(doc) => doc.select_sheet(index),
            None => return,
        };
        if let Err(err) = select_result {
            self.show_info(err.to_string());
            return;
        }
        let (rows, cols) = match self.doc.as_ref() {
            Some(doc) => (doc.row_count(), doc.col_count()),
            None => return,
        };
        // 3) 同步编辑会话。每个非 0 sheet 首次进入都必须 set_sheet；
        //    rows 只能传 doc.row_count()，绝不能传 session.row_count()（含追加行，
        //    会把基准撑大、保存时写出重复行）。
        //    撤销栈是会话级的：每次 set_sheet 成功后都 clear_undo（幂等），
        //    否则在 sheet B 按 Ctrl+Z 会静默撤销 sheet A 的编辑。
        let mut effective_cols = cols;
        if let Some(session) = self.session.as_mut() {
            if let Err(err) = session.set_sheet(index, rows, cols) {
                // 回滚 Doc，避免后续编辑写到错误的 sheet
                if let Some(doc) = self.doc.as_mut() {
                    let _ = doc.select_sheet(current);
                }
                self.show_info(err.to_string());
                return;
            }
            session.clear_undo();
            // appended_rows() 是当前 sheet 的，必须在第一次 set_sheet 之后再算
            let max_cols = session
                .appended_rows()
                .iter()
                .map(Vec::len)
                .max()
                .unwrap_or(0)
                .max(cols);
            effective_cols = max_cols;
            if let Err(err) = session.set_sheet(index, rows, max_cols) {
                // 第一次已成功，会话已指向新 sheet；不回滚 Doc，只提示
                self.show_info(err.to_string());
            } else {
                session.clear_undo();
            }
        }
        // 4) 视图/搜索失效，重建视图
        self.search.invalidate();
        let had_view_state = self.filters.is_active() || self.sort.is_some();
        self.filters.clear_all();
        self.sort = None;
        self.view = None;
        self.rebuild_view();
        // 5) 每个 sheet 从干净状态开始：选中、滚动、编辑缓冲、UI 撤销映射
        self.edit =
            edit::EditState::new(table::display_rows(rows, self.header_row), effective_cols);
        self.edit_text.clear();
        self.edit_focus = false;
        let had_undo = !self.undo_cells.is_empty();
        self.undo_cells.clear();
        self.table.sync_selection((0, 0));
        self.table.pending_row = Some(0);
        self.table.pending_col = Some(0);
        self.table.ensure_cols(effective_cols);
        self.refresh_edit_dimensions();
        // refresh 会按 doc.col_count() 重置列数；追加行可能更宽，取 max
        let (display_rows, _) = self.edit.dimensions();
        self.edit.set_dimensions(display_rows, effective_cols);
        self.search_jump_pending = false;
        // 6) 筛选/排序/撤销历史被重置必须让用户看见（图标也会随状态熄灭）
        if had_view_state || had_undo {
            let mut message = String::from("已切换工作表");
            if had_view_state {
                message.push_str("，筛选/排序已清除");
            }
            if had_undo {
                message.push_str("，撤销历史已清除");
            }
            self.show_info(message);
        }
        self.repaint_pending = true;
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut append_clicked = false;
        let mut clear_filters = false;
        let mut open_clicked = false;
        let mut clear_sort = false;
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("csv-reader");
                if ui.button("打开文件…").clicked() {
                    open_clicked = true;
                }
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
                                let rows = self.display_row_count();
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
                        self.commit_editing_text();
                        self.goto.open();
                    }
                });
                ui.separator();
                if ui
                    .add_enabled(self.edit_enabled(), egui::Button::new("追加行"))
                    .clicked()
                {
                    append_clicked = true;
                }
                if self.filters.is_active() {
                    if ui.button("清除筛选").clicked() {
                        clear_filters = true;
                    }
                }
                if let Some(sort) = self.sort {
                    let name = self
                        .column_titles()
                        .get(sort.col)
                        .cloned()
                        .unwrap_or_default();
                    ui.label(format!(
                        "排序：{name} {}",
                        if sort.desc { "降序" } else { "升序" }
                    ));
                    if ui.button("清除排序").clicked() {
                        clear_sort = true;
                    }
                }
                if self.filters.is_active() || self.sort.is_some() {
                    ui.label(format!(
                        "视图 {} / 共 {} 行",
                        self.display_row_count(),
                        self.total_display_rows()
                    ));
                }
                if let Some(msg) = &self.config_warn {
                    ui.colored_label(WARN_COLOR, msg);
                }
            });

            // 打开阶段失败（doc 还没建立）仍用这一行兜底；已打开文件的
            // 重开失败由 reload_error_banner 显示，避免同一条错误出现两遍。
            if self.doc.is_none() {
                if let Some(err) = &self.error {
                    ui.colored_label(ERR_COLOR, err);
                }
            }
        });
        if open_clicked {
            self.open_open_dialog();
        }
        if append_clicked {
            self.append_row();
        }
        if clear_filters {
            self.filters.clear_all();
            self.rebuild_view();
            self.refresh_edit_dimensions();
        }
        if clear_sort {
            self.sort = None;
            self.rebuild_view();
            self.refresh_edit_dimensions();
        }
        if changed {
            self.persist_prefs();
            self.rebuild_view();
            self.refresh_edit_dimensions();
        }
    }

    /// 重开失败提示条：保存后重开 / 另存为后切换失败时，doc 仍是旧值，
    /// 表格照常可画，错误只写在 `self.error` 里。此时改动**已经写入文件**，
    /// 底部的「已保存」也是真的；提示条要说清「看到的是旧视图，不是没存上」。
    fn reload_error_banner(&mut self, ui: &mut egui::Ui) {
        if self.doc.is_none() {
            return;
        }
        let Some(err) = self.error.as_ref() else {
            return;
        };
        egui::Panel::top("reload_error_banner").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(ERR_COLOR, "保存已写入文件，但重新打开失败：");
                ui.label(format!(
                    "{err}。当前表格显示的是上次成功载入的内容（可能不是刚保存的文件）；请重新打开文件查看最新内容后再继续编辑。"
                ));
            });
        });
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
            ScanUi::Blank => self.blank_state(ui),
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
            ScanUi::Ready => {
                self.draw_table(ui);
                self.handle_table_clicks();
            }
        }

        if std::mem::take(&mut self.cancel_requested) {
            self.doc = None;
        }
    }

    fn draw_table(&mut self, ui: &mut egui::Ui) {
        // 视图缓存过期（文档尺寸变了 / 扫描完成 / remap 后）就重算一次
        let stale = match (self.view.as_ref(), self.doc.as_ref()) {
            (Some(view), Some(doc)) => view.rows != doc.row_count() || view.cols != doc.col_count(),
            (None, Some(_)) => true,
            _ => false,
        };
        if stale {
            self.rebuild_view();
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let row_count = doc.row_count();
        let ncols = doc.col_count();
        if ncols == 0 || row_count == 0 {
            ui.label("文件没有可显示的内容");
            return;
        }
        let rows = self.display_row_count();
        if rows == 0 {
            // 表头仍然要显示，只是没有数据行（REQ-021）
            ui.label("文件只有表头，没有数据行");
        }
        if self.edit.dimensions() != (rows, ncols) {
            self.edit.set_dimensions(rows, ncols);
        }
        sync_edit_view(&self.edit, &mut self.table);
        let titles = self.column_titles();
        let session = self.session.as_ref();
        let appended = session
            .map(|session| session.appended_rows())
            .unwrap_or(&[]);
        let view = self.view.as_ref();
        let doc_view = view.and_then(|view| view.active.then_some(view.doc_rows.as_slice()));
        let appended_indices = view.map(|view| view.appended.as_slice()).unwrap_or(&[]);
        let filter_active: Vec<bool> = (0..ncols)
            .map(|col| self.filters.is_active_for(col))
            .collect();
        let sort_indicator = self.sort.map(|sort| (sort.col, sort.desc));
        let hits: &[(usize, usize)] = if self.search_open {
            self.search.hits()
        } else {
            &[]
        };
        let current_hit = if self.search_open {
            self.search.current()
        } else {
            None
        };
        self.table.ui(
            ui,
            doc,
            self.header_row,
            &titles,
            session,
            appended,
            doc_view,
            appended_indices,
            &filter_active,
            sort_indicator,
            if self.edit.is_editing() {
                Some(self.edit.selection())
            } else {
                None
            },
            hits,
            current_hit,
        );
        self.draw_cell_editor(ui);
    }

    /// 在选中格上放一个真正的 `egui::TextEdit`：IME 中文、光标闪烁、选区、
    /// 原生复制粘贴都由它提供；键位状态机只负责何时进入/退出与提交键。
    fn draw_cell_editor(&mut self, ui: &mut egui::Ui) {
        if !self.edit.is_editing() {
            return;
        }
        let (row, col) = self.edit.selection();
        let Some(rect) = self.table.cell_screen_rect(row, col) else {
            return;
        };
        let clip = self.table.body_clip_rect().intersect(rect);
        if clip.width() <= 1.0 || clip.height() <= 1.0 {
            return;
        }
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("cell_editor_ui")
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.set_clip_rect(clip);
        let response = child.add(
            egui::TextEdit::singleline(&mut self.edit_text)
                .id_salt("cell_editor")
                .desired_width(rect.width())
                .font(egui::FontId::monospace(12.0))
                .frame(egui::Frame::NONE),
        );
        if self.edit_focus {
            response.request_focus();
            self.edit_focus = false;
        }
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
        let total_rows = self.display_row_count();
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

/// 扫一列（跳过表头）的去重值，供筛选弹窗勾选。
///
/// 有上限：最多看 `max_rows` 行、收 `max_values` 个值——这是弹窗打开时的一次性
/// 扫描，不能为百万行文件全表扫（超出的部分提示用「包含/比较」筛选）。
fn distinct_column_values(
    doc: &Doc,
    col: usize,
    first_data_row: usize,
    max_rows: usize,
    max_values: usize,
) -> (Vec<String>, bool) {
    let total = doc.row_count();
    let mut values = std::collections::BTreeSet::new();
    let mut pos = first_data_row.min(total);
    let mut capped = false;
    let start = pos;
    while pos < total && pos - start < max_rows {
        let want = 4096.min(total - pos);
        let page = doc.page(pos, want);
        if page.is_empty() {
            break;
        }
        let got = page.len();
        for cells in &page {
            if let Some(cell) = cells.get(col) {
                values.insert(cell.clone());
                if values.len() > max_values {
                    capped = true;
                    break;
                }
            }
        }
        pos += got;
        if capped {
            break;
        }
    }
    (values.into_iter().collect(), capped)
}

fn build_filter(dialog: &FilterDialog) -> Result<Filter, String> {
    match dialog.mode {
        FilterMode::Values => {
            let values: Vec<String> = dialog
                .values
                .iter()
                .filter(|(_, checked)| *checked)
                .map(|(value, _)| value.clone())
                .collect();
            if values.is_empty() {
                Err("请至少勾选一个值".to_string())
            } else {
                Ok(Filter::Values(values))
            }
        }
        FilterMode::Contains => {
            let text = dialog.contains.trim();
            if text.is_empty() {
                Err("请输入要包含的文本".to_string())
            } else {
                Ok(Filter::Contains(text.to_string()))
            }
        }
        FilterMode::Compare => {
            let operand = dialog.operand.trim();
            if operand.is_empty() {
                Err("请输入比较操作数".to_string())
            } else {
                Ok(Filter::Compare(dialog.cmp, operand.to_string()))
            }
        }
    }
}

fn cmp_label(cmp: Cmp) -> &'static str {
    match cmp {
        Cmp::Eq => "等于",
        Cmp::Ne => "不等于",
        Cmp::Lt => "小于",
        Cmp::Le => "小于等于",
        Cmp::Gt => "大于",
        Cmp::Ge => "大于等于",
    }
}

/// 把文本写进系统剪贴板；非 Windows 或失败返回 false（UI 负责提示）。
fn copy_to_clipboard(text: &str) -> bool {
    #[cfg(windows)]
    {
        use clipboard_win::{formats, Clipboard, Setter};
        Clipboard::new()
            .and_then(|_| formats::Unicode.write_clipboard(&text))
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}

/// 把状态机的选中格同步到表格绘制层（只同步，不滚动）。
fn sync_edit_view(state: &edit::EditState, table: &mut TableView) {
    table.sync_selection(state.selection());
}

/// 只读时也要拦下的「进入编辑 / 改动内容」按键；导航键放行。
fn is_edit_entry_key(key: edit::Key) -> bool {
    matches!(
        key,
        edit::Key::Char(_) | edit::Key::F2 | edit::Key::Delete | edit::Key::Backspace
    )
}

/// 本帧 egui 事件 → 逻辑按键。字符走 `Event::Text`（输入法提交后才来），
/// 键位只做「窗口事件 → edit::Key」的翻译，不判断业务。
fn collect_edit_keys(ctx: &egui::Context) -> Vec<edit::Key> {
    let mut keys = Vec::new();
    ctx.input(|input| {
        for event in &input.events {
            match event {
                egui::Event::Text(text) => {
                    for ch in text.chars() {
                        if !ch.is_control() {
                            keys.push(edit::Key::Char(ch));
                        }
                    }
                }
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    let mapped = match key {
                        egui::Key::Enter => Some(if modifiers.shift {
                            edit::Key::ShiftEnter
                        } else {
                            edit::Key::Enter
                        }),
                        egui::Key::Tab => Some(if modifiers.shift {
                            edit::Key::ShiftTab
                        } else {
                            edit::Key::Tab
                        }),
                        egui::Key::Escape => Some(edit::Key::Esc),
                        egui::Key::F2 => Some(edit::Key::F2),
                        egui::Key::Backspace => Some(edit::Key::Backspace),
                        egui::Key::Delete => Some(edit::Key::Delete),
                        egui::Key::ArrowUp if !modifiers.command => Some(edit::Key::Up),
                        egui::Key::ArrowDown if !modifiers.command => Some(edit::Key::Down),
                        egui::Key::ArrowLeft if !modifiers.command => Some(edit::Key::Left),
                        egui::Key::ArrowRight if !modifiers.command => Some(edit::Key::Right),
                        egui::Key::Home => Some(if modifiers.command {
                            edit::Key::CtrlHome
                        } else {
                            edit::Key::Home
                        }),
                        egui::Key::End => Some(if modifiers.command {
                            edit::Key::CtrlEnd
                        } else {
                            edit::Key::End
                        }),
                        egui::Key::Z if modifiers.command => Some(edit::Key::CtrlZ),
                        egui::Key::S if modifiers.command => Some(edit::Key::CtrlS),
                        _ => None,
                    };
                    if let Some(key) = mapped {
                        keys.push(key);
                    }
                }
                _ => {}
            }
        }
    });
    keys
}

impl App {
    /// 空白状态：必须有一个能点的「打开文件」入口（REQ-011）。
    fn blank_state(&mut self, ui: &mut egui::Ui) {
        let mut open = false;
        ui.vertical_centered(|ui| {
            ui.add_space(120.0);
            ui.heading("csv-reader");
            ui.label("没有打开的文件");
            if ui.button("打开文件…").clicked() {
                open = true;
            }
            ui.label("也可以把文件路径作为命令行参数，或把 csv 放到 exe 同目录并命名为 sample.csv");
        });
        if open {
            self.open_open_dialog();
        }
    }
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

    /// 跑一帧并注入「窗口 ×」事件，返回完整输出（用来检查 CancelClose 命令）。
    fn run_close_frame(ctx: &egui::Context, app: &mut App) -> egui::FullOutput {
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                events: vec![egui::ViewportEvent::Close],
                ..Default::default()
            },
        );
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 720.0),
            )),
            viewports,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.ui(ui))
    }

    fn cancelled_close(output: &egui::FullOutput) -> bool {
        output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|viewport| {
                viewport
                    .commands
                    .iter()
                    .any(|command| matches!(command, egui::ViewportCommand::CancelClose))
            })
            .unwrap_or(false)
    }

    /// 用同一个 Context 跑一帧（编辑框焦点是 per-Context 的，必须复用）。
    fn run_frame(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) -> Vec<String> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 720.0),
            )),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| app.ui(ui));
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                texts.push(text.galley.text().to_string());
            }
        }
        output.drop_without_applying_deltas();
        texts
    }

    /// 发一个「窗口 ×」事件跑一帧（测关窗拦截）。
    fn frame_with_close(app: &mut App) {
        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::default());
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                events: vec![egui::ViewportEvent::Close],
                ..Default::default()
            },
        );
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 720.0),
            )),
            viewports,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| app.ui(ui));
        output.drop_without_applying_deltas();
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
    fn 编辑提交撤销与保存() {
        let path = temp_csv("edit", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        assert_eq!(app.edit.dimensions(), (1, 2));
        assert_eq!(app.edit.selection(), (0, 0));

        // 直接打字 = 覆盖原值；提交前不算未保存
        app.feed_key(edit::Key::Char('9'));
        assert!(app.edit.is_editing());
        assert_eq!(app.edit.buffer(), "9");
        assert!(!app.title_text().contains('*'), "提交前不该有 *");

        // Enter 提交并移动（只有一行，夹紧在原格）
        app.feed_key(edit::Key::Enter);
        assert_eq!(
            app.session.as_ref().unwrap().edited_cell(1, 0),
            Some("9"),
            "显示行 0 + 表头偏移 1 = 文档行 1"
        );
        assert!(app.title_text().contains('*'), "提交后标题应有 *");

        // Ctrl+Z 撤销
        app.feed_key(edit::Key::CtrlZ);
        assert!(app.session.as_ref().unwrap().edited_cell(1, 0).is_none());
        assert!(!app.title_text().contains('*'), "撤销后 * 应消失");

        // 再改一次，Ctrl+S 保存（编辑态先提交再保存）
        app.feed_key(edit::Key::Char('8'));
        app.feed_key(edit::Key::CtrlS);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("8,2"), "保存后的文件内容：{text:?}");
        assert!(!app.title_text().contains('*'), "保存后 * 应消失");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 编辑中点别处提交_同格不退出() {
        let path = temp_csv("click", "a,b\n1,2\n3,4\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        assert_eq!(app.edit.dimensions(), (2, 2));

        app.feed_key(edit::Key::Char('7'));
        assert!(app.edit.is_editing());

        // 同格单击：保持编辑态，不提交
        app.table.push_click(0, 0);
        app.handle_table_clicks();
        assert!(app.edit.is_editing(), "同格单击应留在编辑态");
        assert!(app.session.is_none(), "同格单击不该提交");

        // 点别格：把 (0,0) 的新值提交，选中移到 (0,1)
        app.table.push_click(0, 1);
        app.handle_table_clicks();
        assert!(!app.edit.is_editing());
        assert_eq!(app.edit.selection(), (0, 1));
        assert_eq!(app.session.as_ref().unwrap().edited_cell(1, 0), Some("7"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn esc丢弃编辑缓冲() {
        let path = temp_csv("esc", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        app.feed_key(edit::Key::F2);
        assert_eq!(app.edit_text, "1", "F2 应保留原值");
        app.feed_key(edit::Key::Char('x'));
        assert_eq!(app.edit_text, "1x", "编辑文本由 TextEdit 持有");
        app.feed_key(edit::Key::Esc);
        assert!(!app.edit.is_editing());
        assert!(
            app.session
                .as_ref()
                .map(|s| s.edited_cell(1, 0).is_none())
                .unwrap_or(true),
            "Esc 不应产生任何提交"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 只读文件不能编辑但能导航() {
        // 200_001 行 → 触发只读阈值（REQ-065）
        let mut body = String::new();
        for _ in 0..=200_000 {
            body.push_str("x\n");
        }
        let path = temp_csv("readonly", &body);
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = false;
        assert!(app.doc.as_ref().unwrap().read_only());
        app.refresh_edit_dimensions();

        app.feed_key(edit::Key::Char('z'));
        assert!(!app.edit.is_editing(), "只读文件不应进入编辑");
        assert!(app.session.is_none(), "只读文件不应建编辑会话");
        let info = app
            .save_notice
            .as_ref()
            .and_then(|n| n.info.as_deref())
            .unwrap_or("");
        assert!(
            info.contains("只读") || info.contains("不能编辑"),
            "应给只读中文原因：{info}"
        );

        // 导航（非编辑）仍然可用
        app.feed_key(edit::Key::Down);
        assert_eq!(app.edit.selection(), (1, 0));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 编辑缓冲画在单元格里() {
        let path = temp_csv("render-edit", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        app.feed_key(edit::Key::F2);
        app.feed_key(edit::Key::Char('Z'));
        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(
            texts.iter().any(|t| t == "1Z"),
            "编辑缓冲应画在格子里：{texts:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 追加行可见可编辑可撤销() {
        let path = temp_csv("append", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        assert_eq!(app.edit.dimensions(), (1, 2));

        app.append_row();
        assert_eq!(app.session.as_ref().unwrap().appended_rows().len(), 1);
        assert_eq!(app.edit.dimensions(), (2, 2), "追加后应多一行");
        assert!(app.edit.is_editing(), "追加后应直接进入编辑");

        app.feed_key(edit::Key::Char('p'));
        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        assert!(
            texts.iter().any(|t| t == "p"),
            "追加行里输入的内容应画出来：{texts:?}"
        );

        app.feed_key(edit::Key::Tab); // 提交 p，右移
        app.feed_key(edit::Key::Char('q'));
        app.feed_key(edit::Key::Enter); // 提交 q
        assert_eq!(app.session.as_ref().unwrap().edited_cell(2, 0), Some("p"));
        assert_eq!(app.session.as_ref().unwrap().edited_cell(2, 1), Some("q"));

        // 撤销顺序：q、p、追加行
        app.feed_key(edit::Key::CtrlZ);
        app.feed_key(edit::Key::CtrlZ);
        assert_eq!(
            app.session.as_ref().unwrap().appended_rows().len(),
            1,
            "撤销编辑不应撤掉追加行"
        );
        app.feed_key(edit::Key::CtrlZ);
        assert_eq!(app.session.as_ref().unwrap().appended_rows().len(), 0);
        assert_eq!(app.edit.dimensions(), (1, 2), "撤销追加后行数应恢复");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 追加行保存后落盘() {
        let path = temp_csv("append-save", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        app.append_row();
        app.feed_key(edit::Key::Char('p'));
        app.feed_key(edit::Key::Tab);
        app.feed_key(edit::Key::Char('q'));
        app.feed_key(edit::Key::Enter);
        app.feed_key(edit::Key::CtrlS);

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("p,q"), "追加行应落盘：{text:?}");
        assert_eq!(
            app.session.as_ref().unwrap().appended_rows().len(),
            0,
            "保存后追加缓冲应清空"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 关窗有改动时拦截并弹三选一() {
        let path = temp_csv("close", "a,b\n1,2\n");

        // 没有改动：直接放行
        let mut clean = App::default();
        clean.load(path.to_string_lossy().into_owned());
        clean.header_row = true;
        clean.refresh_edit_dimensions();
        frame_with_close(&mut clean);
        assert!(!clean.close_confirm, "无改动不该弹窗");
        assert!(clean.allow_close, "无改动应放行关闭");

        // 有已提交改动：CancelClose + 弹窗
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::Char('9'));
        app.feed_key(edit::Key::Enter);
        assert!(app.is_dirty());
        frame_with_close(&mut app);
        assert!(app.close_confirm, "有改动应弹三选一");
        assert!(!app.allow_close, "弹窗时不能放行关闭");

        // 「保存并关闭」：先落盘，再放行
        let ctx = egui::Context::default();
        app.resolve_close(CloseChoice::Save, &ctx);
        assert!(app.allow_close, "保存成功后应放行关闭");
        assert!(!app.close_confirm);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("9,2"), "关窗保存应落盘：{text:?}");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 编辑框能接收文本事件并提交() {
        let path = temp_csv("editor-text", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::F2);
        assert!(app.edit.is_editing());

        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::default());
        // 第一帧：把 TextEdit 建出来并请求焦点
        run_frame(&ctx, &mut app, Vec::new());
        // 第二帧：模拟输入法提交的文本事件（IME commit 就是 Event::Text）
        run_frame(&ctx, &mut app, vec![egui::Event::Text("中".to_string())]);
        assert_eq!(app.edit_text, "1中", "TextEdit 应收到文本事件");
        assert!(app.edit.is_editing(), "输入文本不应退出编辑");

        // Enter 由状态机抢下并提交
        run_frame(
            &ctx,
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(!app.edit.is_editing(), "Enter 应提交并退出编辑");
        assert_eq!(
            app.session.as_ref().unwrap().edited_cell(1, 0),
            Some("1中"),
            "提交值应来自 TextEdit 的文本"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 打开跳转框前提交编辑() {
        let path = temp_csv("goto-commit", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::Char('9'));
        assert!(app.edit.is_editing());

        frame_with_key(&mut app, egui::Key::G, egui::Modifiers::COMMAND);
        assert!(app.goto.visible, "Ctrl+G 应打开跳转框");
        assert!(!app.edit.is_editing(), "打开跳转框前应提交编辑");
        assert_eq!(app.session.as_ref().unwrap().edited_cell(1, 0), Some("9"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 关窗前提交编辑() {
        let path = temp_csv("close-commit", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::Char('9'));
        assert!(app.edit.is_editing());

        frame_with_close(&mut app);
        assert!(app.close_confirm, "有改动应弹三选一");
        assert!(!app.edit.is_editing(), "关窗前应提交编辑");
        assert_eq!(app.session.as_ref().unwrap().edited_cell(1, 0), Some("9"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 关窗弹窗开着时再点叉仍要拦截() {
        let path = temp_csv("close-twice", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::Char('9'));
        app.feed_key(edit::Key::Enter);
        assert!(app.is_dirty());

        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::default());

        let first = run_close_frame(&ctx, &mut app);
        assert!(cancelled_close(&first), "第一次点 × 必须 CancelClose");
        first.drop_without_applying_deltas();
        assert!(app.close_confirm);
        assert!(!app.allow_close);

        // 弹窗已开，再点一次 ×：仍必须 CancelClose（REJECT 的复现 A）
        let second = run_close_frame(&ctx, &mut app);
        assert!(
            cancelled_close(&second),
            "弹窗开着时再点 × 仍必须 CancelClose，否则 eframe 直接关窗丢改动"
        );
        second.drop_without_applying_deltas();
        assert!(!app.allow_close);
        assert!(app.close_confirm, "弹窗应仍然开着");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 关窗取消与不保存() {
        let path = temp_csv("close2", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::Char('9'));
        app.feed_key(edit::Key::Enter);

        let ctx = egui::Context::default();
        let before = std::fs::read_to_string(&path).unwrap();

        // 取消：窗口留下，不放行
        app.close_confirm = true;
        app.resolve_close(CloseChoice::Cancel, &ctx);
        assert!(!app.close_confirm);
        assert!(!app.allow_close);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        // 不保存：放行关闭，文件一字节不动
        app.close_confirm = true;
        app.resolve_close(CloseChoice::Discard, &ctx);
        assert!(app.allow_close);
        assert!(!app.close_confirm);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 正在编辑的缓冲也算未保存() {
        let path = temp_csv("close3", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        assert!(!app.is_dirty());

        app.feed_key(edit::Key::F2); // 进入编辑但没改
        assert!(!app.is_dirty(), "F2 后原值未变，不算脏");

        app.feed_key(edit::Key::Char('x'));
        assert!(app.is_dirty(), "编辑缓冲有改动应算未保存");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 另存为不改原文件且新文件有改动() {
        let path = temp_csv("saveas", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::Char('9'));
        app.feed_key(edit::Key::Enter);

        let original = std::fs::read(&path).unwrap();
        let mut target = std::env::temp_dir();
        target.push(format!(
            "csv-reader-f3-saveas-out-{}.csv",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&target);

        app.save_as_to(target.to_string_lossy().as_ref());
        assert!(
            app.save_as_error.is_none(),
            "另存为应成功：{:?}",
            app.save_as_error
        );
        // REQ-064 核心：原文件一字节不动
        assert_eq!(
            std::fs::read(&path).unwrap(),
            original,
            "另存为绝不能修改原文件"
        );
        // 新文件是改后的内容
        let text = std::fs::read_to_string(&target).unwrap();
        assert!(text.contains("9,2"), "新文件应包含改动：{text:?}");
        // 会话切到新文件
        assert_eq!(app.doc.as_ref().unwrap().path(), target.as_path());
        assert!(app.session.is_none());

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&target);
    }

    #[test]
    fn 另存为校验路径与扩展名() {
        let path = temp_csv("saveas-bad", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::Char('9'));
        app.feed_key(edit::Key::Enter);
        let original = std::fs::read(&path).unwrap();

        // 空路径
        app.save_as_to("   ");
        assert!(app.save_as_error.as_deref().unwrap_or("").contains("路径"));

        // 扩展名不一致：拒绝，且原文件不动
        app.save_as_to("/tmp/csv-reader-f3-saveas-x.tsv");
        let err = app.save_as_error.clone().unwrap_or_default();
        assert!(err.contains("扩展名"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), original);

        // 写盘失败（目录不存在）：错误保留，原文件不动
        app.save_as_to("/nonexistent-dir-csv-reader/out.csv");
        assert!(app.save_as_error.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), original);

        let _ = std::fs::remove_file(&path);
    }

    fn scan_search_to_end(app: &mut App) {
        let ctx = egui::Context::default();
        for _ in 0..10_000 {
            app.advance_search(&ctx);
            if !app.search.is_scanning() {
                break;
            }
        }
        assert!(!app.search.is_scanning(), "搜索应在预算内扫完");
    }

    #[test]
    fn 搜索计数与跳转() {
        let path = temp_csv("search", "城市,备注\n北京,1\n上海,2\n北京,3\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        app.open_search();
        app.search_input = "北京".to_string();
        app.search.set_query("北京");
        scan_search_to_end(&mut app);

        assert_eq!(app.search.count(), 2, "数据行里 2 处「北京」");
        assert_eq!(app.search.current_index(), 1);
        // 关键字变化后自动跳到第一个命中（显示行 0，列 0）
        assert_eq!(app.edit.selection(), (0, 0));

        // 下一个命中
        app.search.next();
        app.jump_search();
        assert_eq!(app.edit.selection(), (2, 0), "显示行 2 是第二个「北京」");
        // 现在只把命中滚进可视区，不再无条件滚到顶部（避免点一次闪一次）

        // 上一个回到第一个
        app.search.prev();
        app.jump_search();
        assert_eq!(app.edit.selection(), (0, 0));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 搜索跳过表头命中() {
        let path = temp_csv("search-header", "城市,备注\n北京,1\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.edit.select(0, 1);
        // load 会预置 pending_row=Some(0)；这里清掉，才能验证表头命中不滚动
        app.table.pending_row = None;

        app.open_search();
        app.search.set_query("城市");
        scan_search_to_end(&mut app);
        assert_eq!(app.search.count(), 1, "表头里有一处「城市」");

        app.jump_search();
        // 命中在表头行（doc row 0），不可显示 → 不选中、不滚动
        assert_eq!(app.edit.selection(), (0, 1), "表头命中不应改选中");
        assert_eq!(app.table.pending_row, None);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 编辑后搜索失效重扫() {
        let path = temp_csv("search-edit", "a\nx\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        app.open_search();
        app.search.set_query("new");
        scan_search_to_end(&mut app);
        assert_eq!(app.search.count(), 0);

        // 把数据格改成 new（提交时 commit_cell 会 search.invalidate）
        app.edit.select(0, 0);
        app.feed_key(edit::Key::Char('n'));
        app.feed_key(edit::Key::Char('e'));
        app.feed_key(edit::Key::Char('w'));
        app.feed_key(edit::Key::Enter);
        // 搜索只读 Doc：未保存的编辑要等落盘后才会被搜到
        app.save_now();
        assert!(app.session.as_ref().map(|s| s.dirty()).unwrap_or(false) == false);

        scan_search_to_end(&mut app);
        assert_eq!(app.search.count(), 1, "保存后必须重扫出新的命中");
        assert_eq!(app.search.current(), Some((1, 0)));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 搜索框显示计数且_ctrl_f_能打开() {
        let path = temp_csv("search-ui", "a\n北京\n上海\n北京\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        frame_with_key(&mut app, egui::Key::F, egui::Modifiers::COMMAND);
        assert!(app.search_open, "Ctrl+F 应打开搜索框");

        app.search_input = "北京".to_string();
        app.search.set_query("北京");
        scan_search_to_end(&mut app);
        let (_, texts) = frame(&mut app, egui::vec2(1200.0, 720.0));
        assert!(
            texts.iter().any(|t| t == "第 1 / 共 2 个"),
            "搜索框应显示计数：{texts:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 筛选只改视图不删行() {
        let path = temp_csv("filter", "城市,备注\n北京,1\n上海,2\n北京,3\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        assert_eq!(app.display_row_count(), 3);

        app.filters.set(0, Filter::Values(vec!["北京".to_string()]));
        app.rebuild_view();
        assert_eq!(app.doc.as_ref().unwrap().row_count(), 4, "文档行数不变");
        assert_eq!(app.display_row_count(), 2, "视图只剩 2 行");
        assert_eq!(app.doc_row_at_view(0), Some(1));
        assert_eq!(app.doc_row_at_view(1), Some(3));
        assert_eq!(app.cell_display_value(0, 0), "北京");
        assert_eq!(app.cell_display_value(1, 0), "北京");

        // 渲染：上海不出现，北京恰好两处
        let (_, texts) = frame(&mut app, egui::vec2(1200.0, 720.0));
        assert!(!texts.iter().any(|t| t == "上海"), "{texts:?}");
        assert_eq!(
            texts.iter().filter(|t| t.as_str() == "北京").count(),
            2,
            "{texts:?}"
        );

        // 清除筛选后恢复
        app.filters.clear_all();
        app.rebuild_view();
        assert_eq!(app.display_row_count(), 3);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 筛选视图里编辑落到正确的文档行() {
        let path = temp_csv("filter-edit", "城市,备注\n北京,1\n上海,2\n北京,3\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.filters.set(0, Filter::Values(vec!["北京".to_string()]));
        app.rebuild_view();
        app.refresh_edit_dimensions();

        // 显示行 1 = 文档行 3
        app.edit.select(1, 0);
        app.feed_key(edit::Key::Char('X'));
        app.feed_key(edit::Key::Enter);
        let session = app.session.as_ref().unwrap();
        assert_eq!(session.edited_cell(3, 0), Some("X"));
        assert_eq!(session.edited_cell(1, 0), None);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 筛选后搜索跳转会清掉筛选() {
        let path = temp_csv("filter-search", "城市,备注\n北京,1\n上海,2\n北京,3\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.filters.set(0, Filter::Values(vec!["北京".to_string()]));
        app.rebuild_view();
        app.refresh_edit_dimensions();

        app.open_search();
        app.search.set_query("上海");
        scan_search_to_end(&mut app);
        assert_eq!(app.search.count(), 1);
        app.jump_search();
        assert!(!app.filters.is_active(), "命中被筛掉时必须清筛选");
        assert_eq!(app.edit.selection(), (1, 0), "清筛选后上海在显示行 1");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 仅当前列搜索命中只落在该列_ac21() {
        let path = temp_csv("search-scope", "a,b\n北京,x\n北京,北京\nx,北京\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        app.open_search();
        app.search.set_query("北京");
        app.search_current_col = false;
        scan_search_to_end(&mut app);
        assert_eq!(app.search.count(), 4, "全表 4 处命中");

        // 选中第 0 列，开「仅当前列」
        app.edit.select(0, 0);
        app.search_current_col = true;
        scan_search_to_end(&mut app);
        assert_eq!(app.search.count(), 2, "第 0 列 2 处");
        assert!(
            app.search.hits().iter().all(|(_, col)| *col == 0),
            "命中必须全在第 0 列：{:?}",
            app.search.hits()
        );

        // 换到第 1 列：作用域变化后应重扫
        app.edit.select(0, 1);
        scan_search_to_end(&mut app);
        assert_eq!(app.search.count(), 2, "第 1 列 2 处");
        assert!(
            app.search.hits().iter().all(|(_, col)| *col == 1),
            "命中必须全在第 1 列：{:?}",
            app.search.hits()
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 数值列排序_ac23() {
        let path = temp_csv("sort-num", "v\n9\n10\n100\nabc\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        // 升序：9, 10, 100, abc（数值优先、按数值大小）
        app.table.push_header_click(0);
        app.handle_table_clicks();
        let values: Vec<String> = (0..4).map(|row| app.cell_display_value(row, 0)).collect();
        assert_eq!(values, vec!["9", "10", "100", "abc"]);

        // 降序：abc, 100, 10, 9
        app.table.push_header_click(0);
        app.handle_table_clicks();
        let values: Vec<String> = (0..4).map(|row| app.cell_display_value(row, 0)).collect();
        assert_eq!(values, vec!["abc", "100", "10", "9"]);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 筛选值去重跳过表头() {
        let path = temp_csv("filter-values", "城市\n北京\n上海\n北京\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        let doc = app.doc.as_ref().unwrap();
        let (values, capped) = distinct_column_values(doc, 0, 1, 50_000, 200);
        assert!(!capped);
        assert_eq!(values, vec!["上海".to_string(), "北京".to_string()]);
        assert!(!values.iter().any(|v| v == "城市"), "表头不应进值列表");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 筛选条件校验() {
        let dialog = |mode: FilterMode| FilterDialog {
            col: 0,
            mode,
            values: Vec::new(),
            contains: String::new(),
            cmp: Cmp::Eq,
            operand: String::new(),
            capped: false,
            error: None,
        };

        // 勾选值：一个都没勾 → 拒绝
        let mut d = dialog(FilterMode::Values);
        assert!(build_filter(&d).is_err());
        d.values.push(("北京".to_string(), true));
        d.values.push(("上海".to_string(), false));
        assert_eq!(
            build_filter(&d).unwrap(),
            Filter::Values(vec!["北京".to_string()])
        );

        // 包含：空文本拒绝
        let mut d = dialog(FilterMode::Contains);
        assert!(build_filter(&d).is_err());
        d.contains = "北".to_string();
        assert_eq!(
            build_filter(&d).unwrap(),
            Filter::Contains("北".to_string())
        );

        // 比较：空操作数拒绝
        let mut d = dialog(FilterMode::Compare);
        assert!(build_filter(&d).is_err());
        d.operand = "9".to_string();
        assert_eq!(
            build_filter(&d).unwrap(),
            Filter::Compare(Cmp::Eq, "9".to_string())
        );
    }

    #[test]
    fn 点击表头三态排序() {
        let path = temp_csv("sort-cycle", "v\nbanana\napple\ncherry\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        app.table.push_header_click(0);
        app.handle_table_clicks();
        assert_eq!(app.sort, Some(Sort::new(0)), "第一次点击升序");
        assert_eq!(app.cell_display_value(0, 0), "apple");
        assert_eq!(app.cell_display_value(1, 0), "banana");
        assert_eq!(app.cell_display_value(2, 0), "cherry");

        app.table.push_header_click(0);
        app.handle_table_clicks();
        assert_eq!(
            app.sort,
            Some(Sort { col: 0, desc: true }),
            "第二次点击降序"
        );
        assert_eq!(app.cell_display_value(0, 0), "cherry");
        assert_eq!(app.cell_display_value(2, 0), "apple");

        app.table.push_header_click(0);
        app.handle_table_clicks();
        assert_eq!(app.sort, None, "第三次点击取消排序");
        assert_eq!(app.cell_display_value(0, 0), "banana", "恢复原始行序");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 排序后编辑落到正确的文档行() {
        let path = temp_csv("sort-edit", "v\nbanana\napple\ncherry\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.table.push_header_click(0);
        app.handle_table_clicks();

        // 升序后显示行 0 = 文档行 2（apple）
        assert_eq!(app.doc_row_at_view(0), Some(2));
        app.edit.select(0, 0);
        app.feed_key(edit::Key::Char('X'));
        app.feed_key(edit::Key::Enter);
        let session = app.session.as_ref().unwrap();
        assert_eq!(session.edited_cell(2, 0), Some("X"));
        assert_eq!(session.edited_cell(1, 0), None);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 筛选与排序叠加且在界面按顺序渲染() {
        let path = temp_csv("filter-sort", "v\nbanana\napple\ncherry\ndate\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        // 只保留含 'a' 的值（banana/apple/date），再按降序
        app.filters.set(0, Filter::Contains("a".to_string()));
        app.rebuild_view();
        app.sort = Some(Sort { col: 0, desc: true });
        app.rebuild_view();
        app.refresh_edit_dimensions();

        assert_eq!(app.display_row_count(), 3);
        assert_eq!(app.cell_display_value(0, 0), "date");
        assert_eq!(app.cell_display_value(1, 0), "banana");
        assert_eq!(app.cell_display_value(2, 0), "apple");

        let (_, texts) = frame(&mut app, egui::vec2(1200.0, 720.0));
        let order: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|t| ["date", "banana", "apple"].contains(t))
            .collect();
        assert_eq!(order, vec!["date", "banana", "apple"], "{texts:?}");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 复制值_普通格日期与追加行() {
        let path = temp_csv("copy-cell", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        assert_eq!(app.copy_text_for(0, 0).as_deref(), Some("1"));
        assert_eq!(app.copy_text_for(0, 1).as_deref(), Some("2"));
        assert_eq!(app.copy_text_for(9, 0), None, "越界不复制");

        // 追加行 + 编辑覆盖：走 session.edited_cell
        app.append_row();
        app.feed_key(edit::Key::Char('R'));
        app.feed_key(edit::Key::Enter);
        let last = app.display_row_count() - 1;
        assert_eq!(app.copy_text_for(last, 0).as_deref(), Some("R"));

        // 追加行字段（未经编辑）：走 session.appended_rows
        app.session
            .as_mut()
            .unwrap()
            .append_row(vec!["P".to_string()])
            .unwrap();
        app.rebuild_appended_view();
        app.refresh_edit_dimensions();
        let last = app.display_row_count() - 1;
        assert_eq!(app.copy_text_for(last, 0).as_deref(), Some("P"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 复制值_日期显示值() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "csv-reader-f3-copy-date-{}.xlsx",
            std::process::id()
        ));
        make_date_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = false;
        wait_scan_done(&app);
        app.refresh_edit_dimensions();
        assert_eq!(
            app.copy_text_for(0, 2).as_deref(),
            Some("2026-01-08"),
            "复制显示值而不是 46030"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 复制值_筛选排序映射到Doc原始行() {
        let mut text = String::from("v\n");
        for i in 1..=900 {
            let value = match i {
                1 => "hit-a".to_string(),
                2 => "hit-b".to_string(),
                900 => "hit-c".to_string(),
                _ => format!("row{i}"),
            };
            text.push_str(&value);
            text.push('\n');
        }
        let path = temp_csv("copy-filter-sort", &text);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);
        app.filters.set(0, Filter::Contains("hit".to_string()));
        app.rebuild_view();
        app.sort = Some(Sort::new(0)); // 升序
        app.rebuild_view();
        app.refresh_edit_dimensions();

        assert_eq!(app.display_row_count(), 3, "筛选后 3 个命中");
        assert_eq!(app.copy_text_for(0, 0).as_deref(), Some("hit-a"));
        assert_eq!(app.copy_text_for(1, 0).as_deref(), Some("hit-b"));
        assert_eq!(
            app.copy_text_for(2, 0).as_deref(),
            Some("hit-c"),
            "显示第 3 行应对应 Doc 第 900 行，不能错行"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[cfg(not(windows))]
    #[test]
    fn ctrl_c导航态提示平台不支持() {
        let path = temp_csv("copy-ctrl-c", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.edit.select(0, 0);

        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::default());
        let texts = run_frame(
            &ctx,
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::C,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
        );
        let toast = app.copy_toast.as_ref().expect("复制应有提示");
        assert!(toast.error);
        assert_eq!(toast.text, "当前平台不支持复制");
        assert!(app.session.is_none(), "复制不应创建编辑会话");
        assert!(!app.edit.is_editing());
        assert!(
            texts.iter().any(|t| t.contains("当前平台不支持复制")),
            "{texts:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ctrl_c编辑态不抢() {
        let path = temp_csv("copy-editing", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.feed_key(edit::Key::F2);
        assert!(app.edit.is_editing());

        frame_with_key(&mut app, egui::Key::C, egui::Modifiers::COMMAND);
        assert!(app.copy_toast.is_none(), "编辑态复制应交给 TextEdit");
        assert!(app.edit.is_editing());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 撤销后光标跟随被撤销的格() {
        let path = temp_csv("undo-cursor", "a,b\n1,2\n3,4\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        app.edit.select(0, 0);
        app.feed_key(edit::Key::Char('9'));
        app.feed_key(edit::Key::Enter); // 提交后选中格下移
        app.edit.select(1, 1); // 再点去别处
        assert_eq!(app.edit.selection(), (1, 1));

        app.feed_key(edit::Key::CtrlZ);
        assert_eq!(
            app.edit.selection(),
            (0, 0),
            "撤销后光标应回到被撤销的单元格"
        );
        assert!(app
            .session
            .as_ref()
            .map(|s| s.edited_cell(1, 0).is_none())
            .unwrap_or(true));

        let _ = std::fs::remove_file(&path);
    }

    fn make_multisheet_xlsx(path: &std::path::Path) {
        use rust_xlsxwriter::Workbook;
        let mut wb = Workbook::new();
        let ws0 = wb.add_worksheet();
        ws0.set_name("数据").unwrap();
        ws0.write_string(0, 0, "h").unwrap();
        ws0.write_string(1, 0, "a").unwrap();
        ws0.write_string(2, 0, "b").unwrap();
        let ws1 = wb.add_worksheet();
        ws1.set_name("汇总").unwrap();
        ws1.write_string(0, 0, "h1").unwrap();
        ws1.write_string(0, 1, "h2").unwrap();
        ws1.write_string(1, 0, "x").unwrap();
        ws1.write_string(1, 1, "y").unwrap();
        ws1.write_string(2, 0, "z").unwrap();
        let ws2 = wb.add_worksheet();
        ws2.set_name("第三张").unwrap();
        ws2.write_string(0, 0, "q").unwrap();
        ws2.write_string(0, 1, "r").unwrap();
        ws2.write_string(0, 2, "s").unwrap();
        wb.save(path).unwrap();
    }

    #[test]
    fn 多sheet标签与切换行列() {
        let mut path = std::env::temp_dir();
        path.push(format!("csv-reader-f3-sheets-{}.xlsx", std::process::id()));
        make_multisheet_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);
        {
            let doc = app.doc.as_ref().unwrap();
            let names: Vec<String> = doc.sheets().iter().map(|s| s.name.clone()).collect();
            assert_eq!(names, vec!["数据", "汇总", "第三张"]);
            assert!(app.has_sheet_tabs(), "多 sheet 应显示标签栏");
        }

        let (_, texts) = frame(&mut app, egui::vec2(1200.0, 720.0));
        for name in ["数据", "汇总", "第三张"] {
            assert!(
                texts.iter().any(|t| t == name),
                "缺少标签 {name}：{texts:?}"
            );
        }

        app.switch_sheet(1);
        {
            let doc = app.doc.as_ref().unwrap();
            assert_eq!(doc.active_sheet(), 1);
            assert_eq!(doc.row_count(), 3);
            assert_eq!(doc.col_count(), 2);
        }
        assert_eq!(app.edit.dimensions(), (2, 2), "表头外 2 行 2 列");
        assert_eq!(app.edit.selection(), (0, 0));

        app.switch_sheet(2);
        assert_eq!(app.doc.as_ref().unwrap().row_count(), 1);
        assert_eq!(app.doc.as_ref().unwrap().col_count(), 3);
        assert_eq!(app.edit.dimensions(), (0, 3));

        app.switch_sheet(0);
        assert_eq!(app.doc.as_ref().unwrap().active_sheet(), 0);
        assert_eq!(app.edit.dimensions(), (2, 1));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 切sheet编辑互相独立() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "csv-reader-f3-sheets-edit-{}.xlsx",
            std::process::id()
        ));
        make_multisheet_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);
        app.refresh_edit_dimensions();

        app.edit.select(0, 0);
        app.feed_key(edit::Key::Char('X'));
        app.feed_key(edit::Key::Enter);
        assert_eq!(app.session.as_ref().unwrap().sheet(), 0);
        assert_eq!(app.session.as_ref().unwrap().edited_cell(1, 0), Some("X"));

        app.switch_sheet(1);
        assert_eq!(app.session.as_ref().unwrap().sheet(), 1);
        assert_eq!(app.cell_display_value(0, 0), "x");
        app.edit.select(0, 0);
        app.feed_key(edit::Key::Char('Y'));
        app.feed_key(edit::Key::Enter);
        assert_eq!(app.session.as_ref().unwrap().edited_cell(1, 0), Some("Y"));

        app.switch_sheet(0);
        assert_eq!(app.session.as_ref().unwrap().sheet(), 0);
        assert_eq!(app.cell_display_value(0, 0), "X");
        assert_eq!(app.session.as_ref().unwrap().edited_cell(1, 0), Some("X"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 切sheet追加行基准不翻倍() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "csv-reader-f3-sheets-append-{}.xlsx",
            std::process::id()
        ));
        make_multisheet_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);

        app.append_row();
        assert_eq!(app.session.as_ref().unwrap().row_count(), 4, "3 + 1");
        app.switch_sheet(1);
        app.switch_sheet(0);
        assert_eq!(app.session.as_ref().unwrap().sheet(), 0);
        assert_eq!(app.doc.as_ref().unwrap().row_count(), 3);
        assert_eq!(
            app.session.as_ref().unwrap().row_count(),
            4,
            "基准不能被 session.row_count() 撑大，否则保存会多出重复行"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 切sheet重置筛选并提示() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "csv-reader-f3-sheets-filter-{}.xlsx",
            std::process::id()
        ));
        make_multisheet_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);

        app.filters.set(0, Filter::Contains("a".to_string()));
        app.rebuild_view();
        assert!(app.filters.is_active());
        app.open_filter(0);
        assert!(app.filter_dialog.is_some());

        app.switch_sheet(1);
        assert!(
            app.filter_dialog.is_none(),
            "切 sheet 必须关掉残留的筛选弹窗"
        );
        assert!(!app.filters.is_active(), "切 sheet 应清除筛选");
        assert!(app.sort.is_none(), "切 sheet 应清除排序");
        let info = app
            .save_notice
            .as_ref()
            .and_then(|notice| notice.info.as_deref())
            .unwrap_or("");
        assert!(info.contains("筛选"), "应提示筛选被清除：{info}");

        app.switch_sheet(0);
        assert!(!app.filters.is_active());
        assert!(app.sort.is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 切sheet后首次编辑保存落到正确sheet() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "csv-reader-f3-sheets-first-{}.xlsx",
            std::process::id()
        ));
        make_multisheet_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);
        app.refresh_edit_dimensions();

        // 不点任何格子、不先编辑，直接切到「汇总」
        app.switch_sheet(1);
        assert!(app.session.is_none(), "还没编辑，会话应仍是懒创建");

        app.edit.select(0, 0);
        app.feed_key(edit::Key::Char('Z'));
        app.feed_key(edit::Key::Enter);
        {
            let session = app.session.as_ref().unwrap();
            assert_eq!(session.sheet(), 1, "首次编辑必须落在当前 sheet");
            assert_eq!(session.edited_cell(1, 0), Some("Z"));
        }

        app.save_now();
        wait_scan_done(&app);
        // 真机上重开是后台解析，下一帧才恢复；这里用一帧模拟
        frame(&mut app, egui::vec2(1200.0, 720.0));
        assert_eq!(
            app.doc.as_ref().unwrap().active_sheet(),
            1,
            "保存后应停在保存前的工作表"
        );

        // 重新打开文件核对落盘：sheet0 的 a 不能被写，汇总的 x 变 Z
        let mut check = Doc::open(&path).unwrap();
        let _ = check.wait_ready();
        check.select_sheet(0).unwrap();
        assert_eq!(check.page(1, 1)[0][0], "a", "sheet0 A2 不能被写");
        check.select_sheet(1).unwrap();
        assert_eq!(check.page(1, 1)[0][0], "Z", "汇总的 x 应变成 Z");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 切sheet清撤销历史() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "csv-reader-f3-sheets-undo-{}.xlsx",
            std::process::id()
        ));
        make_multisheet_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);
        app.refresh_edit_dimensions();

        app.switch_sheet(1);
        app.edit.select(0, 0);
        app.feed_key(edit::Key::Char('X'));
        app.feed_key(edit::Key::Enter);
        assert_eq!(app.session.as_ref().unwrap().edited_cell(1, 0), Some("X"));

        app.switch_sheet(2);
        let info = app
            .save_notice
            .as_ref()
            .and_then(|notice| notice.info.as_deref())
            .unwrap_or("");
        assert!(info.contains("撤销历史"), "应提示撤销历史已清除：{info}");

        // 在 sheet2 按 Ctrl+Z：历史已清，不能撤掉 sheet1 的编辑
        app.feed_key(edit::Key::CtrlZ);
        app.switch_sheet(1);
        assert_eq!(
            app.session.as_ref().unwrap().edited_cell(1, 0),
            Some("X"),
            "切 sheet 后 Ctrl+Z 不得静默撤销另一个 sheet 的编辑"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 追加行保存重开只出现一次() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "csv-reader-f3-sheets-append-save-{}.xlsx",
            std::process::id()
        ));
        make_multisheet_xlsx(&path);

        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        wait_scan_done(&app);
        app.refresh_edit_dimensions();

        app.append_row();
        app.feed_key(edit::Key::Char('P'));
        app.feed_key(edit::Key::Enter);
        app.switch_sheet(1);
        app.switch_sheet(0);
        app.save_now();
        wait_scan_done(&app);

        let mut check = Doc::open(&path).unwrap();
        let _ = check.wait_ready();
        check.select_sheet(0).unwrap();
        assert_eq!(check.row_count(), 4, "3 行 + 追加 1 行");
        assert_eq!(check.page(3, 1)[0][0], "P", "追加内容只出现一次");
        assert_eq!(check.page(1, 1)[0][0], "a", "原数据不能被写坏");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 单sheet不显示标签栏() {
        let path = temp_csv("single-sheet", "a,b\n1,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.refresh_edit_dimensions();
        assert!(!app.has_sheet_tabs(), "csv 不应出现标签栏");
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(not(windows))]
    #[test]
    fn 非windows打开文件回退到路径弹窗() {
        let mut app = App::default();
        app.open_open_dialog();
        assert!(app.open_dialog.is_some(), "非 Windows 应回退到路径输入框");
        assert!(app.open_focus);
        assert!(app.open_error.is_none());
    }

    #[test]
    fn 筛选弹窗输入不落到单元格() {
        let path = temp_csv("filter-focus", "城市,备注\n北京,1\n上海,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();

        // 正在编辑时打开筛选：应先提交，不能让字符继续留在单元格
        app.edit.select(0, 0);
        app.feed_key(edit::Key::Char('9'));
        assert!(app.edit.is_editing());
        app.open_filter(0);
        assert!(!app.edit.is_editing(), "打开筛选应先提交编辑");
        assert_eq!(app.session.as_ref().unwrap().edited_cell(1, 0), Some("9"));

        // 切到「包含」并聚焦输入框，发字符：应进弹窗，不进单元格
        if let Some(dialog) = app.filter_dialog.as_mut() {
            dialog.mode = FilterMode::Contains;
        }
        app.filter_focus = true;
        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::default());
        run_frame(&ctx, &mut app, Vec::new());
        run_frame(&ctx, &mut app, vec![egui::Event::Text("北".to_string())]);
        let dialog = app.filter_dialog.as_ref().expect("筛选弹窗应还在");
        assert_eq!(dialog.contains, "北", "字符应进入筛选输入框");
        assert!(!app.edit.is_editing(), "字符不能触发单元格编辑");
        assert_eq!(
            app.cell_display_value(0, 0),
            "9",
            "单元格内容不应被字符改写"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 搜索上下跳不强制滚动() {
        let path = temp_csv("search-scroll", "a\n北京\n北京\n北京\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        app.header_row = true;
        app.refresh_edit_dimensions();
        app.open_search();
        app.search_input = "北京".to_string();
        app.search.set_query("北京");
        scan_search_to_end(&mut app);

        // 渲染一帧，让表格记下可视行；同时消耗自动跳转留下的 pending_row
        frame(&mut app, egui::vec2(1200.0, 720.0));
        app.table.pending_row = None;

        app.search.next();
        app.jump_search();
        assert_eq!(app.edit.selection(), (1, 0), "第二个命中在显示行 1");
        assert!(
            app.table.pending_row.is_none(),
            "命中已在可视区时不该强制把表滚到顶部（点一次闪一次）"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn 打开文件入口与路径校验() {
        // 空白界面必须有可点的「打开文件」
        let mut blank = App::default();
        let (_, texts) = frame(&mut blank, egui::vec2(1100.0, 720.0));
        assert!(
            texts.iter().any(|t| t.contains("打开文件")),
            "空白窗口应有打开文件入口：{texts:?}"
        );

        assert!(blank.open_path("   ").is_err(), "空路径应报错");
        let err = blank.open_path("/definitely/not/here.csv").unwrap_err();
        assert!(!err.is_empty(), "不存在应给中文原因：{err}");
        assert!(blank.doc.is_none());

        let path = temp_csv("open", "a,b\n1,2\n");
        assert!(blank.open_path(path.to_string_lossy().as_ref()).is_ok());
        assert!(blank.doc.is_some());
        assert_eq!(blank.doc.as_ref().unwrap().row_count(), 2);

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

        // xlsx 保存后必须重开 Doc：remap 不重解析，否则「文件已改、界面没变」
        assert!(app.session.is_none(), "xlsx 保存后应丢弃旧会话");
        wait_scan_done(&app);
        let row = app
            .doc
            .as_ref()
            .unwrap()
            .page(0, 1)
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(
            row.get(2).map(String::as_str),
            Some("明天"),
            "重开后界面数据必须是刚保存的新值"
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

    #[test]
    fn 保存后重开失败要同时显示已保存与旧视图提示() {
        // 旧视图里放一个可断言的单元格，证明重开失败后表格没有被清空/替换。
        let path = temp_csv("reload-fail", "a,b\n旧数据,2\n");
        let mut app = App::default();
        app.load(path.to_string_lossy().into_owned());
        assert!(app.doc.is_some());
        wait_scan_done(&app);

        // 模拟 save 成功后的现场：底部已经有一条「已保存」报告，
        // 紧接着 reload_path 失败（xlsx 保存后重开 / 另存为后切换）。
        app.save_notice = Some(SaveNotice::from_report(SaveReport {
            target: path.clone(),
            backup: None,
            rows_written: 1,
            warnings: Vec::new(),
        }));
        app.reload_path(PathBuf::from("/definitely/not/here.csv"));
        assert!(app.doc.is_some(), "重开失败时旧 doc 仍在（要兜底的场景）");
        assert!(app.error.is_some());

        let (_, texts) = frame(&mut app, egui::vec2(1100.0, 720.0));
        // 旧数据仍然画着，且「已保存」没有被横幅顶掉：两者必须同时可见。
        assert!(
            texts.iter().any(|t| t.contains("旧数据")),
            "重开失败后仍应显示旧表格：{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("已保存")),
            "保存成功的提示不能被错误横幅顶掉：{texts:?}"
        );
        // 文案必须与事实一致：改动已落盘，只是视图没更新。
        let banner_count = texts
            .iter()
            .filter(|t| t.contains("保存已写入文件，但重新打开失败"))
            .count();
        assert_eq!(banner_count, 1, "错误横幅只应出现一次：{texts:?}");
        assert!(
            texts.iter().any(|t| t.contains("上次成功载入的内容")),
            "必须说明当前显示的是旧视图：{texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("可能尚未生效")),
            "改动已经写入文件，不能再写「可能尚未生效」：{texts:?}"
        );

        let _ = std::fs::remove_file(&path);
    }
}
