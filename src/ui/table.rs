//! 表格视图：虚拟滚动 + 常驻表头 + 列宽拖拽/双击自适应 + 首列冻结。
//!
//! 为什么不用 `egui_extras::Table`：它没有横向滚动（列宽超出面板时直接被
//! 裁掉），因此「首列冻结 + 横向滚动」无法实现。这里改为自绘：每帧只画
//! 可视区内的行（`ScrollArea::show_viewport` 给的 viewport），行号列与可选
//! 的首列作为浮层固定在最左侧，从而同时满足 REQ-042 / REQ-045。
//!
//! 与 egui 无关的几何/宽度计算都抽成自由函数并单测，见文末。

use eframe::egui::{
    self, pos2, vec2, Align, Color32, FontId, Painter, Pos2, Rect, Sense, Stroke, Vec2,
};
use egui::text::LayoutJob;

use crate::core::Doc;
use crate::write::EditSession;

/// 每行高度（REQ-040：行高一致）。
pub const ROW_H: f32 = 20.0;
/// 表头高度。
pub const HEADER_H: f32 = 24.0;
/// 行号列宽度（始终冻结）。
pub const ROW_NUM_W: f32 = 64.0;
pub const COL_MIN: f32 = 40.0;
pub const COL_MAX: f32 = 800.0;
pub const COL_DEFAULT: f32 = 120.0;
/// 单元格左右内边距。
pub const CELL_PAD: f32 = 4.0;

/// 双击自适应时最多采样多少行（百万行全量测量会把 UI 卡住）。
const AUTOFIT_ROWS: usize = 500;
/// 测量一条内容时最多取多少字符（超长单元格没有意义，宽度本来就有上限）。
const AUTOFIT_CHARS: usize = 160;

struct ResizeDrag {
    col: usize,
    /// 按下那一帧的宽度，之后不再读当前宽度（否则会形成反馈环）。
    start_width: f32,
    /// 按下时的指针 x，之后只用它和当前 x 做绝对定位。
    press_x: f32,
}

pub struct TableView {
    widths: Vec<f32>,
    pub freeze_first: bool,
    /// `Ctrl+G` 跳列后高亮那一列的表头。
    pub selected_col: Option<usize>,
    /// 待滚动到的数据行（0-based 显示行）。
    pub pending_row: Option<usize>,
    /// 待滚动到的列（0-based）。
    pub pending_col: Option<usize>,
    drag: Option<ResizeDrag>,
    /// 上一帧实际画出的显示行范围，自适应采样用。
    visible_rows: (usize, usize),
    /// 上一帧可见的数据列范围（闭区间），键盘移动时滚动用。
    visible_cols: (usize, usize),
    /// 当前选中格（显示坐标，表头不计）。
    pub selection: (usize, usize),
    /// 是否在编辑态，以及要画在格子里的缓冲/光标（由 App 的 EditState 同步）。
    pub editing: bool,
    pub edit_buffer: String,
    pub edit_cursor: usize,
    /// 本帧单击/双击命中的显示坐标，由 App 取走处理。
    click: Option<(usize, usize)>,
    double_click: Option<(usize, usize)>,
    /// 本帧点了哪一列表头的筛选图标
    filter_click: Option<usize>,
    /// 本帧点了哪一列表头标题（排序）
    header_click: Option<usize>,
}

impl Default for TableView {
    fn default() -> Self {
        Self {
            widths: Vec::new(),
            freeze_first: false,
            selected_col: None,
            pending_row: None,
            pending_col: None,
            drag: None,
            visible_rows: (0, 0),
            visible_cols: (0, 0),
            selection: (0, 0),
            editing: false,
            edit_buffer: String::new(),
            edit_cursor: 0,
            click: None,
            double_click: None,
            filter_click: None,
            header_click: None,
        }
    }
}

impl TableView {
    /// 换文件时重置列宽与跳转状态。
    pub fn reset(&mut self, ncols: usize) {
        self.widths = vec![COL_DEFAULT; ncols];
        self.selected_col = None;
        self.pending_row = None;
        self.pending_col = None;
        self.drag = None;
        self.visible_rows = (0, 0);
        self.visible_cols = (0, 0);
        self.selection = (0, 0);
        self.editing = false;
        self.edit_buffer.clear();
        self.edit_cursor = 0;
        self.click = None;
        self.double_click = None;
        self.filter_click = None;
        self.header_click = None;
    }

    /// 同步选中格与编辑缓冲（App 每帧调用）。
    pub fn sync_edit_view(
        &mut self,
        selection: (usize, usize),
        editing: bool,
        buffer: String,
        cursor: usize,
    ) {
        self.selection = selection;
        self.editing = editing;
        self.edit_buffer = buffer;
        self.edit_cursor = cursor;
    }

    /// 本帧单击命中的显示坐标（取走即清空）。
    pub fn take_click(&mut self) -> Option<(usize, usize)> {
        self.click.take()
    }

    /// 本帧双击命中的显示坐标（取走即清空）。
    pub fn take_double_click(&mut self) -> Option<(usize, usize)> {
        self.double_click.take()
    }

    /// 本帧点了哪一列的筛选图标（取走即清空）。
    pub fn take_filter_click(&mut self) -> Option<usize> {
        self.filter_click.take()
    }

    /// 本帧点了哪一列表头标题（排序，取走即清空）。
    pub fn take_header_click(&mut self) -> Option<usize> {
        self.header_click.take()
    }

    #[cfg(test)]
    pub fn push_header_click(&mut self, col: usize) {
        self.header_click = Some(col);
    }

    /// 键盘移动选中格后，若目标不在可视区就把表滚过去。
    ///
    /// 行/列范围来自上一帧的绘制结果；还没画过时不动，避免首帧乱跳。
    pub fn reveal(&mut self, row: usize, col: usize) {
        let (v0, v1) = self.visible_rows;
        if v1 > v0 && (row < v0 || row >= v1) {
            self.pending_row = Some(row);
        }
        let (c0, c1) = self.visible_cols;
        if v1 > v0 && (col < c0 || col > c1) {
            self.pending_col = Some(col);
        }
    }

    /// 测试用：注入一次单击命中（正常由 `handle_clicks` 产生）。
    #[cfg(test)]
    pub fn push_click(&mut self, row: usize, col: usize) {
        self.click = Some((row, col));
    }

    /// 测试用：注入一次双击命中。
    #[cfg(test)]
    pub fn push_double_click(&mut self, row: usize, col: usize) {
        self.double_click = Some((row, col));
    }

    /// 上一帧实际画出的显示行范围（仅测试用，验证虚拟滚动没有全量渲染）。
    #[cfg(test)]
    pub fn visible_rows(&self) -> (usize, usize) {
        self.visible_rows
    }

    /// 列数和当前记录的宽度不一致时补齐（一般不发生，防御用）。
    pub fn ensure_cols(&mut self, ncols: usize) {
        if self.widths.len() != ncols {
            self.widths.resize(ncols, COL_DEFAULT);
        }
    }

    /// 画出整张表（表头 + 表体）。只要求 `doc` 可用（不在扫描中）。
    ///
    /// * `header_row`：首行是否作为表头（决定数据行从哪一行开始）。
    /// * `titles`：列标题，长度 >= `doc.col_count()`。
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Doc,
        header_row: bool,
        titles: &[String],
        session: Option<&EditSession>,
        appended: &[Vec<String>],
        doc_view: Option<&[usize]>,
        appended_indices: &[usize],
        filter_active: &[bool],
        sort: Option<(usize, bool)>,
        hits: &[(usize, usize)],
        current_hit: Option<(usize, usize)>,
    ) {
        self.click = None;
        self.double_click = None;
        self.filter_click = None;
        self.header_click = None;
        let ncols = doc.col_count().max(titles.len());
        self.ensure_cols(ncols);
        if ncols == 0 {
            return;
        }
        // rows 可以为 0（只有表头）：表头照画，表体为空（REQ-021）。
        // 追加行（未保存）排在 Doc 的数据行后面，一起算进可视区。
        let doc_rows = doc_view
            .map(|rows| rows.len())
            .unwrap_or_else(|| display_rows(doc.row_count(), header_row));
        let rows = doc_rows + appended_indices.len();
        let header_off = doc_row_of(0, header_row);

        // 本帧使用一份宽度快照，避免绘制闭包里再借 &mut self。
        let widths = self.widths.clone();
        let freeze = self.freeze_first;
        let total_w = total_width(&widths);
        let frozen_w = if freeze && !widths.is_empty() {
            widths[0]
        } else {
            0.0
        };

        let visuals = ui.visuals();
        let dark = visuals.dark_mode;
        let panel_fill = visuals.panel_fill;
        let stripe = mix(
            panel_fill,
            if dark { Color32::WHITE } else { Color32::BLACK },
            0.045,
        );
        let header_bg = mix(
            panel_fill,
            if dark { Color32::WHITE } else { Color32::BLACK },
            0.10,
        );
        let text_color = visuals.text_color();
        let weak = visuals.weak_text_color();
        let line = visuals.widgets.noninteractive.bg_stroke.color;
        let accent = visuals.selection.bg_fill;

        let body_font = FontId::monospace(12.0);
        let num_font = FontId::monospace(11.0);
        let head_font = FontId::proportional(13.0);

        let avail = ui.available_rect_before_wrap();
        if avail.width() < COL_MIN + ROW_NUM_W || avail.height() < HEADER_H + ROW_H {
            return;
        }
        let header_rect = Rect::from_min_size(avail.min, vec2(avail.width(), HEADER_H));
        let body_rect = Rect::from_min_max(pos2(avail.min.x, avail.min.y + HEADER_H), avail.max);

        let mut scroll = egui::ScrollArea::both()
            .id_salt("csv_table_scroll")
            .auto_shrink([false, false]);
        if let Some(row) = self.pending_row.take() {
            // 目标行贴住可视区顶部（REQ-044）。
            scroll = scroll.vertical_scroll_offset(row as f32 * ROW_H);
        }
        if let Some(col) = self.pending_col.take() {
            scroll = scroll.horizontal_scroll_offset(h_offset_for_col(&widths, freeze, col));
        }

        let mut body_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(body_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );

        let mut h_used = 0.0f32;
        let mut v_used = 0.0f32;
        let mut visible = (0usize, 0usize);
        let mut visible_cols = (0usize, 0usize);
        let sel = self.selection;
        let editing = self.editing;
        let edit_buffer = self.edit_buffer.clone();
        let edit_cursor = self.edit_cursor;

        let out = scroll.show_viewport(&mut body_ui, |ui, viewport| {
            h_used = viewport.min.x;
            v_used = viewport.min.y;
            let content_h = rows as f32 * ROW_H;
            ui.set_min_size(vec2(total_w.max(viewport.width()), content_h));
            let origin = ui.max_rect().min;

            let first = ((viewport.min.y / ROW_H).floor().max(0.0) as usize).min(rows);
            let last = (((viewport.max.y / ROW_H).ceil() as usize) + 1).min(rows);
            visible = (first, last);
            if first >= last {
                return;
            }

            // 未过滤/排序时按块取数；过滤/排序后行不连续，只能逐行取。
            let (first_doc, page) = if doc_view.is_none() {
                let fd = first.min(doc_rows);
                let ld = last.min(doc_rows);
                let page = if ld > fd {
                    doc.page(header_off + fd, ld - fd)
                } else {
                    Vec::new()
                };
                (fd, page)
            } else {
                (0, Vec::new())
            };
            let painter = ui.painter();
            let vx0 = viewport.min.x;
            let vx1 = viewport.max.x;
            let frozen_zone = ROW_NUM_W + frozen_w;

            // 本帧可见的数据列（冻结首列恒可见），键盘移动时用来判断要不要横滚。
            let mut vc0 = usize::MAX;
            let mut vc1 = 0usize;
            if freeze && !widths.is_empty() {
                vc0 = 0;
            }
            for c in scroll_start(freeze)..ncols {
                let cx = col_x(&widths, c);
                if cx + widths[c] > vx0 && cx < vx1 {
                    vc0 = vc0.min(c);
                    vc1 = vc1.max(c);
                }
            }
            visible_cols = if vc0 == usize::MAX {
                (0, 0)
            } else {
                (vc0, vc1)
            };

            for i in first..last {
                let y = origin.y + i as f32 * ROW_H;
                let bg = if i % 2 == 1 { stripe } else { panel_fill };
                painter.rect_filled(
                    Rect::from_min_size(pos2(origin.x + vx0, y), vec2(vx1 - vx0, ROW_H)),
                    0.0,
                    bg,
                );

                // 追加行的绝对行号以会话的 appended_start() 为准（不自己算起点）
                let appended_start = session
                    .map(|s| s.appended_start())
                    .unwrap_or_else(|| doc.row_count());
                let doc_row = if i < doc_rows {
                    Some(match doc_view {
                        Some(view_rows) => view_rows[i],
                        None => header_off + i,
                    })
                } else {
                    None
                };
                let cells_owned: Option<Vec<String>> = match doc_row {
                    Some(row) if doc_view.is_some() => doc.page(row, 1).into_iter().next(),
                    _ => None,
                };
                let cells: Option<&[String]> = match doc_row {
                    Some(_) if doc_view.is_some() => cells_owned.as_deref(),
                    Some(_) => page.get(i - first_doc).map(|cells| cells.as_slice()),
                    None => None,
                };
                let appended_index = if i < doc_rows {
                    None
                } else {
                    appended_indices.get(i - doc_rows).copied()
                };
                let appended_row = appended_index.and_then(|k| appended.get(k));
                let abs_row = match (doc_row, appended_index) {
                    (Some(row), _) => row,
                    (None, Some(k)) => appended_start + k,
                    (None, None) => header_off + i,
                };
                // 搜索命中：hits 按 (行, 列) 升序，二分查找；Some(true)=当前命中
                let hit_at = |c: usize| -> Option<bool> {
                    hits.binary_search(&(abs_row, c))
                        .ok()
                        .map(|_| current_hit == Some((abs_row, c)))
                };
                let cell_at = |c: usize| -> &str {
                    session
                        .and_then(|s| s.edited_cell(abs_row, c))
                        .or_else(|| cells.and_then(|v| v.get(c)).map(String::as_str))
                        .or_else(|| appended_row.and_then(|v| v.get(c)).map(String::as_str))
                        .unwrap_or("")
                };
                // 可横向滚动的列
                for c in scroll_start(freeze)..ncols {
                    let cx = col_x(&widths, c);
                    let cw = widths[c];
                    if cx + cw <= vx0 || cx >= vx1 {
                        continue;
                    }
                    let rect = Rect::from_min_size(pos2(origin.x + cx, y), vec2(cw, ROW_H));
                    let is_sel = i == sel.0 && c == sel.1;
                    if let Some(is_current) = hit_at(c) {
                        painter.rect_filled(rect, 0.0, hit_color(bg, is_current, accent));
                    }
                    if is_sel {
                        painter.rect_filled(rect, 0.0, mix(bg, accent, 0.45));
                    }
                    let text = cell_at(c);
                    if is_sel && editing {
                        paint_edit_cell(
                            painter,
                            rect,
                            &edit_buffer,
                            edit_cursor,
                            &body_font,
                            text_color,
                            accent,
                        );
                    } else {
                        paint_clipped_text(painter, rect, text, &body_font, text_color, Align::Min);
                    }
                    if is_sel {
                        painter.rect_stroke(
                            rect,
                            0.0,
                            Stroke::new(1.5, accent),
                            egui::StrokeKind::Inside,
                        );
                    }
                }

                // 浮层：行号列（+ 冻结首列）。用不透明底色盖住滚过去的单元格。
                let fz = Rect::from_min_size(pos2(origin.x + vx0, y), vec2(frozen_zone, ROW_H));
                painter.rect_filled(fz, 0.0, bg);
                let num_rect = Rect::from_min_size(pos2(origin.x + vx0, y), vec2(ROW_NUM_W, ROW_H));
                paint_clipped_text(
                    painter,
                    num_rect,
                    &(i + 1).to_string(),
                    &num_font,
                    weak,
                    Align::Max,
                );
                if freeze {
                    let rect = Rect::from_min_size(
                        pos2(origin.x + vx0 + ROW_NUM_W, y),
                        vec2(widths[0], ROW_H),
                    );
                    let is_sel = i == sel.0 && sel.1 == 0;
                    if let Some(is_current) = hit_at(0) {
                        painter.rect_filled(rect, 0.0, hit_color(bg, is_current, accent));
                    }
                    if is_sel {
                        painter.rect_filled(rect, 0.0, mix(bg, accent, 0.45));
                    }
                    let text = cell_at(0);
                    if is_sel && editing {
                        paint_edit_cell(
                            painter,
                            rect,
                            &edit_buffer,
                            edit_cursor,
                            &body_font,
                            text_color,
                            accent,
                        );
                    } else {
                        paint_clipped_text(painter, rect, text, &body_font, text_color, Align::Min);
                    }
                    if is_sel {
                        painter.rect_stroke(
                            rect,
                            0.0,
                            Stroke::new(1.5, accent),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
                painter.vline(
                    origin.x + vx0 + frozen_zone - 0.5,
                    y..=(y + ROW_H),
                    Stroke::new(1.0, line),
                );
            }
        });

        self.visible_rows = visible;
        self.visible_cols = visible_cols;
        self.handle_clicks(
            ui,
            out.inner_rect,
            &widths,
            freeze,
            h_used,
            v_used,
            rows,
            ncols,
        );

        // 表头画在滚动区之外，所以纵向滚动时它不会走（REQ-042）。
        self.paint_header(
            ui,
            header_rect,
            &widths,
            titles,
            ncols,
            h_used,
            frozen_w,
            header_bg,
            text_color,
            line,
            accent,
            filter_active,
            sort,
            &head_font,
        );
        self.handle_header_clicks(ui, header_rect, &widths, ncols, h_used, frozen_w);
        self.handle_resize(
            ui,
            doc,
            header_rect,
            &widths,
            titles,
            h_used,
            frozen_w,
            ncols,
            header_off,
            rows,
            line,
            accent,
        );
    }

    /// 表头筛选图标点击（排序的标题点击下一步再加）。
    fn handle_header_clicks(
        &mut self,
        ui: &mut egui::Ui,
        header_rect: Rect,
        widths: &[f32],
        ncols: usize,
        h: f32,
        frozen_w: f32,
    ) {
        let frozen = self.freeze_first;
        let frozen_right = header_rect.left() + ROW_NUM_W + frozen_w;
        for c in 0..ncols {
            let screen_right = if frozen && c == 0 {
                frozen_right
            } else {
                header_rect.left() + col_x(widths, c) + widths[c] - h
            };
            if screen_right > header_rect.right() {
                continue;
            }
            // 被冻结区盖住的列不响应
            if !(frozen && c == 0) && screen_right - 6.0 <= frozen_right {
                continue;
            }
            let icon = Rect::from_min_max(
                pos2(screen_right - 22.0, header_rect.top()),
                pos2(screen_right - 6.0, header_rect.bottom()),
            );
            if ui
                .interact(icon, ui.scope_id().with(("col_filter", c)), Sense::click())
                .clicked()
            {
                self.filter_click = Some(c);
            }
            // 标题区（图标左边）点击 = 排序
            let screen_left = if frozen && c == 0 {
                header_rect.left() + ROW_NUM_W
            } else {
                header_rect.left() + col_x(widths, c) - h
            };
            let title_left = screen_left.max(frozen_right);
            let title_right = (screen_right - 24.0).min(header_rect.right());
            if title_right > title_left + 8.0 {
                let title = Rect::from_min_max(
                    pos2(title_left, header_rect.top()),
                    pos2(title_right, header_rect.bottom()),
                );
                if ui
                    .interact(title, ui.scope_id().with(("col_sort", c)), Sense::click())
                    .clicked()
                {
                    self.header_click = Some(c);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_header(
        &self,
        ui: &egui::Ui,
        rect: Rect,
        widths: &[f32],
        titles: &[String],
        ncols: usize,
        h: f32,
        frozen_w: f32,
        bg: Color32,
        text_color: Color32,
        line: Color32,
        accent: Color32,
        filter_active: &[bool],
        sort: Option<(usize, bool)>,
        font: &FontId,
    ) {
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, bg);

        // 先画会滚动的列，再用不透明底色盖住被冻结区压住的部分。
        for c in scroll_start(self.freeze_first)..ncols {
            let cx = rect.left() + col_x(widths, c) - h;
            let cw = widths[c];
            if cx + cw <= rect.left() + ROW_NUM_W + frozen_w || cx >= rect.right() {
                continue;
            }
            let cell = Rect::from_min_size(pos2(cx, rect.top()), vec2(cw, HEADER_H));
            if self.selected_col == Some(c) {
                painter.rect_filled(cell, 0.0, mix(bg, accent, 0.35));
            }
            let title = titles.get(c).map(String::as_str).unwrap_or("");
            paint_clipped_text(painter, cell, title, font, text_color, Align::Min);
            let active = filter_active.get(c).copied().unwrap_or(false);
            paint_filter_icon(painter, cell, active, accent, text_color);
            if sort.map(|(col, _)| col) == Some(c) {
                paint_sort_icon(
                    painter,
                    cell,
                    sort.map(|(_, desc)| desc).unwrap_or(false),
                    accent,
                );
            }
        }

        // 冻结区：行号列表头（#）+ 冻结首列
        let fz = Rect::from_min_size(rect.min, vec2(ROW_NUM_W + frozen_w, HEADER_H));
        painter.rect_filled(fz, 0.0, bg);
        let num_cell = Rect::from_min_size(rect.min, vec2(ROW_NUM_W, HEADER_H));
        paint_clipped_text(painter, num_cell, "#", font, text_color, Align::Min);
        if self.freeze_first && frozen_w > 0.0 {
            let cell = Rect::from_min_size(
                pos2(rect.left() + ROW_NUM_W, rect.top()),
                vec2(frozen_w, HEADER_H),
            );
            if self.selected_col == Some(0) {
                painter.rect_filled(cell, 0.0, mix(bg, accent, 0.35));
            }
            let title = titles.first().map(String::as_str).unwrap_or("");
            paint_clipped_text(painter, cell, title, font, text_color, Align::Min);
            let active = filter_active.first().copied().unwrap_or(false);
            paint_filter_icon(painter, cell, active, accent, text_color);
            if sort.map(|(col, _)| col) == Some(0) {
                paint_sort_icon(
                    painter,
                    cell,
                    sort.map(|(_, desc)| desc).unwrap_or(false),
                    accent,
                );
            }
        }
        painter.vline(
            rect.left() + ROW_NUM_W + frozen_w - 0.5,
            rect.y_range(),
            Stroke::new(1.0, line),
        );
        // 底边最后画：否则会被冻结区的底色盖掉
        painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, line));
    }

    /// 列边界：拖动改宽度（REQ-041），双击按内容自适应。
    #[allow(clippy::too_many_arguments)]
    fn handle_resize(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Doc,
        header_rect: Rect,
        widths: &[f32],
        titles: &[String],
        h: f32,
        frozen_w: f32,
        ncols: usize,
        header_off: usize,
        rows: usize,
        line: Color32,
        accent: Color32,
    ) {
        let frozen = self.freeze_first;
        let painter = ui.painter().clone();
        let frozen_right = header_rect.left() + ROW_NUM_W + frozen_w;

        for c in 0..ncols {
            let screen_x = if frozen && c == 0 {
                // 冻结列的右边界不随横向滚动移动
                frozen_right
            } else {
                header_rect.left() + col_x(widths, c) + widths[c] - h
            };
            if screen_x < frozen_right - 1.0 || screen_x > header_rect.right() {
                continue;
            }
            let hit = Rect::from_min_max(
                pos2(screen_x - 3.0, header_rect.top()),
                pos2(screen_x + 3.0, header_rect.bottom()),
            );
            let resp = ui.interact(
                hit,
                ui.scope_id().with(("col_edge", c)),
                Sense::click_and_drag(),
            );
            let hot = resp.hovered() || resp.dragged();
            if hot {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            painter.vline(
                screen_x,
                header_rect.y_range(),
                Stroke::new(if hot { 2.0 } else { 1.0 }, if hot { accent } else { line }),
            );

            if resp.drag_started() && !matches!(&self.drag, Some(d) if d.col == c) {
                // 只在这一帧读一次当前宽度；press_x 也固定下来。
                // 之后宽度完全由「按下帧基准 + 指针总位移」决定，不再碰当前宽度。
                let press_x = ui
                    .ctx()
                    .input(|i| {
                        i.pointer
                            .press_origin()
                            .or_else(|| i.pointer.interact_pos())
                            .map(|p| p.x)
                    })
                    .unwrap_or(screen_x);
                self.drag = Some(ResizeDrag {
                    col: c,
                    start_width: widths[c],
                    press_x,
                });
            }
            if resp.dragged() {
                if let Some(d) = &self.drag {
                    if d.col == c {
                        let now_x = ui.ctx().input(|i| {
                            i.pointer
                                .interact_pos()
                                .or_else(|| i.pointer.latest_pos())
                                .map(|p| p.x)
                        });
                        if let Some(now_x) = now_x {
                            let w = resize_width(d.start_width, d.press_x, now_x, COL_MIN, COL_MAX);
                            if let Some(slot) = self.widths.get_mut(c) {
                                *slot = w;
                            }
                        }
                    }
                }
            }
            if resp.drag_stopped() && matches!(&self.drag, Some(d) if d.col == c) {
                self.drag = None;
            }
            if resp.double_clicked() {
                let w = self.autofit(ui, doc, header_off, rows, c, titles);
                if let Some(slot) = self.widths.get_mut(c) {
                    *slot = w;
                }
            }
        }
    }

    /// 表体点击 → 显示坐标。命中的 viewport 不含滚动条，避免点滚动条被当成选格。
    #[allow(clippy::too_many_arguments)]
    fn handle_clicks(
        &mut self,
        ui: &mut egui::Ui,
        viewport: Rect,
        widths: &[f32],
        freeze: bool,
        offset_x: f32,
        offset_y: f32,
        rows: usize,
        ncols: usize,
    ) {
        let resp = ui.interact(viewport, ui.scope_id().with("table_cells"), Sense::click());
        if !(resp.clicked() || resp.double_clicked()) {
            return;
        }
        let Some(pos) = resp.interact_pointer_pos() else {
            return;
        };
        let Some((row, col)) = hit_cell(
            widths,
            freeze,
            pos,
            viewport,
            vec2(offset_x, offset_y),
            rows,
        ) else {
            return;
        };
        if col >= ncols {
            return;
        }
        if resp.double_clicked() {
            self.double_click = Some((row, col));
        } else {
            self.click = Some((row, col));
        }
    }

    /// 按内容算一列的目标宽度：采样文件前若干行 + 当前可视行。
    fn autofit(
        &self,
        ui: &egui::Ui,
        doc: &Doc,
        header_off: usize,
        rows: usize,
        col: usize,
        titles: &[String],
    ) -> f32 {
        let mut cells: Vec<String> = Vec::new();
        let head = rows.min(AUTOFIT_ROWS);
        if head > 0 {
            collect_column(doc.page(header_off, head), col, &mut cells);
        }
        let (v0, v1) = self.visible_rows;
        if v1 > head && v0 < rows {
            let start = head.max(v0);
            let len = (v1.min(rows) - start).min(AUTOFIT_ROWS);
            if len > 0 {
                collect_column(doc.page(header_off + start, len), col, &mut cells);
            }
        }

        let painter = ui.painter();
        let body_font = FontId::monospace(12.0);
        let head_font = FontId::proportional(13.0);
        let measure = |s: &str| {
            painter
                .layout_no_wrap(s.to_string(), body_font.clone(), Color32::WHITE)
                .size()
                .x
        };
        let padding = CELL_PAD * 2.0 + 2.0;
        // 正文按等宽字体量，标题按表头字体量，取两者最大。
        let width = autofit_width(measure, "", &cells, COL_MIN, COL_MAX, padding);
        let title = titles.get(col).map(String::as_str).unwrap_or("");
        let head_w = painter
            .layout_no_wrap(title.to_string(), head_font, Color32::WHITE)
            .size()
            .x
            + padding;
        width.max(head_w.clamp(COL_MIN, COL_MAX))
    }
}

// ---------------------------------------------------------------------------
// 与 egui 无关的纯函数：单测覆盖
// ---------------------------------------------------------------------------

/// 表格里的数据行数（表头开启时首行不参与）。
pub fn display_rows(doc_rows: usize, header_row: bool) -> usize {
    doc_rows.saturating_sub(usize::from(header_row))
}

/// 显示行下标 → `Doc` 的行下标（表头开启时偏移 1）。
pub fn doc_row_of(display_row: usize, header_row: bool) -> usize {
    display_row + usize::from(header_row)
}

/// 列标题：有表头且该格非空就用表头文字，否则「列N」（REQ-023）。
pub fn column_titles(header_cells: Option<&[String]>, ncols: usize) -> Vec<String> {
    (0..ncols)
        .map(|c| {
            let fallback = format!("列{}", c + 1);
            match header_cells.and_then(|h| h.get(c)) {
                Some(s) if !s.trim().is_empty() => s.trim().to_string(),
                _ => fallback,
            }
        })
        .collect()
}

/// 可滚动部分的起始列下标（冻结时首列不参与滚动）。
pub fn scroll_start(freeze_first: bool) -> usize {
    usize::from(freeze_first)
}

/// 第 `c` 列左边缘的内容坐标（不含横向滚动量）。行号列始终占 `ROW_NUM_W`。
pub fn col_x(widths: &[f32], c: usize) -> f32 {
    ROW_NUM_W + widths.iter().take(c).sum::<f32>()
}

/// 整张表的完整内容宽度。
pub fn total_width(widths: &[f32]) -> f32 {
    ROW_NUM_W + widths.iter().sum::<f32>()
}

/// 跳到第 `c` 列时的横向滚动量。
///
/// 冻结时首列不滚动（`h = 0` 即可见），其余列对齐到可滚动区左边缘。
pub fn h_offset_for_col(widths: &[f32], freeze_first: bool, c: usize) -> f32 {
    if freeze_first && c == 0 {
        return 0.0;
    }
    let start = scroll_start(freeze_first).min(c);
    widths[start..c.min(widths.len())].iter().sum()
}

/// 拖动列边界的宽度：**绝对定位，绝不累加增量**。
///
/// `start_width` 是按下那一帧的列宽，`press_x` 是按下时的指针 x，
/// `now_x` 是当前指针 x。结果只由这三个固定量决定，与调用次数、上一帧宽度
/// 都无关；指针单调移动时宽度必然单调，不会出现"宽度在抖"的反馈环。
pub fn resize_width(start_width: f32, press_x: f32, now_x: f32, min: f32, max: f32) -> f32 {
    (start_width + (now_x - press_x)).clamp(min, max)
}

/// 按内容算列宽：取标题与单元格里最宽的一条，加上内边距，再夹到上下限。
///
/// `measure` 由调用方注入真实字体测量，单测里注入字符数 × 固定宽度的假测量。
pub fn autofit_width(
    measure: impl Fn(&str) -> f32,
    title: &str,
    cells: &[String],
    min: f32,
    max: f32,
    padding: f32,
) -> f32 {
    let mut width = measure(title);
    for cell in cells {
        let w = measure(truncate_for_measure(cell));
        if w > width {
            width = w;
        }
    }
    (width + padding).clamp(min, max)
}

/// 超长内容只量前 `AUTOFIT_CHARS` 个字符（宽度上限本来就在，没必要全文排版）。
fn truncate_for_measure(s: &str) -> &str {
    match s.char_indices().nth(AUTOFIT_CHARS) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

fn collect_column(page: Vec<Vec<String>>, col: usize, out: &mut Vec<String>) {
    for row in page {
        if let Some(cell) = row.get(col) {
            if !cell.is_empty() {
                out.push(cell.clone());
            }
        }
    }
}

/// 屏幕坐标 → 显示坐标（0-based，表头不计）。点不中任何格子返回 `None`。
///
/// 冻结首列用屏幕坐标判定（它固定在最左侧），可滚动列用 `offset + 屏幕偏移`
/// 还原内容坐标。行号列不可选。
pub fn hit_cell(
    widths: &[f32],
    freeze_first: bool,
    pos: Pos2,
    viewport: Rect,
    offset: Vec2,
    rows: usize,
) -> Option<(usize, usize)> {
    if !viewport.contains(pos) {
        return None;
    }
    let sx = pos.x - viewport.left();
    let sy = pos.y - viewport.top() + offset.y;
    if sy < 0.0 {
        return None;
    }
    let row = (sy / ROW_H).floor() as usize;
    if row >= rows {
        return None;
    }
    if sx < ROW_NUM_W {
        return None;
    }
    // 冻结首列：固定在最左，不随横向滚动移动
    if freeze_first && !widths.is_empty() && sx < ROW_NUM_W + widths[0] {
        return Some((row, 0));
    }
    let cx = offset.x + sx;
    let start = scroll_start(freeze_first);
    for (c, width) in widths.iter().enumerate().skip(start) {
        let x0 = col_x(widths, c);
        if cx >= x0 && cx < x0 + width {
            return Some((row, c));
        }
    }
    None
}

/// 画编辑缓冲 + 光标（光标在缓冲中间时横向滚动，保证可见）。
fn paint_edit_cell(
    painter: &Painter,
    rect: Rect,
    buffer: &str,
    cursor: usize,
    font: &FontId,
    color: Color32,
    accent: Color32,
) {
    if rect.width() <= 2.0 * CELL_PAD {
        return;
    }
    let max_w = (rect.width() - 2.0 * CELL_PAD).max(1.0);
    let cursor = cursor.min(buffer.len());
    let prefix_w = painter
        .layout_no_wrap(buffer[..cursor].to_string(), font.clone(), color)
        .size()
        .x;
    let full_w = painter
        .layout_no_wrap(buffer.to_string(), font.clone(), color)
        .size()
        .x;
    // 光标超出可视区时把文本向左推，最多推到尾部对齐
    let shift = (prefix_w - max_w).clamp(0.0, (full_w - max_w).max(0.0));
    let clip = rect.shrink2(vec2(CELL_PAD * 0.5, 1.0));
    let painter = painter.with_clip_rect(clip);
    let text_x = rect.left() + CELL_PAD - shift;
    let mut job = LayoutJob::simple(buffer.to_string(), font.clone(), color, f32::INFINITY);
    job.break_on_newline = false;
    let galley = painter.layout_job(job);
    painter.galley(
        pos2(text_x, rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
    let cursor_x =
        (text_x + prefix_w).clamp(rect.left() + CELL_PAD * 0.5, rect.right() - CELL_PAD * 0.5);
    painter.vline(
        cursor_x,
        rect.shrink(2.0).y_range(),
        Stroke::new(1.0, accent),
    );
}

/// 单行文本 + 「…」截断，并裁到单元格内（REQ-040：长内容不撑破布局）。
fn paint_clipped_text(
    painter: &Painter,
    rect: Rect,
    text: &str,
    font: &FontId,
    color: Color32,
    halign: Align,
) {
    if rect.width() <= 2.0 * CELL_PAD || text.is_empty() {
        return;
    }
    let max_w = (rect.width() - 2.0 * CELL_PAD).max(1.0);
    let mut job = LayoutJob::simple(text.to_string(), font.clone(), color, max_w);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    job.halign = halign;
    let galley = painter.layout_job(job);
    // 右对齐时 galley 的锚点在文本右端（见 epaint 的 halign 实现），
    // 所以行号要贴单元格右边缘画，否则会跑到左边。
    let x = match halign {
        Align::Max => rect.right() - CELL_PAD,
        _ => rect.left() + CELL_PAD,
    };
    let pos = pos2(x, rect.center().y - galley.size().y * 0.5);
    painter
        .with_clip_rect(rect.shrink2(vec2(CELL_PAD * 0.5, 1.0)))
        .galley(pos, galley, color);
}

/// 表头右侧的筛选小三角（激活时用强调色）。
fn paint_filter_icon(
    painter: &Painter,
    cell: Rect,
    active: bool,
    accent: Color32,
    text_color: Color32,
) {
    painter.text(
        pos2(cell.right() - 11.0, cell.center().y),
        egui::Align2::CENTER_CENTER,
        "▼",
        FontId::proportional(9.0),
        if active { accent } else { text_color },
    );
}

/// 表头排序箭头（在筛选图标左边）。
fn paint_sort_icon(painter: &Painter, cell: Rect, desc: bool, accent: Color32) {
    painter.text(
        pos2(cell.right() - 28.0, cell.center().y),
        egui::Align2::CENTER_CENTER,
        if desc { "▼" } else { "▲" },
        FontId::proportional(9.0),
        accent,
    );
}

/// 搜索命中的底色：普通命中黄色，当前命中用强调色。
fn hit_color(bg: Color32, is_current: bool, accent: Color32) -> Color32 {
    if is_current {
        mix(bg, accent, 0.55)
    } else {
        mix(bg, Color32::from_rgb(255, 214, 64), 0.45)
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widths() -> Vec<f32> {
        vec![100.0, 50.0, 80.0]
    }

    #[test]
    fn 数据行数随表头开关变化() {
        assert_eq!(display_rows(10, true), 9);
        assert_eq!(display_rows(10, false), 10);
        assert_eq!(display_rows(0, true), 0);
        assert_eq!(display_rows(1, true), 0);
    }

    #[test]
    fn 显示行映射到文档行() {
        assert_eq!(doc_row_of(0, true), 1);
        assert_eq!(doc_row_of(0, false), 0);
        assert_eq!(doc_row_of(4, true), 5);
    }

    #[test]
    fn 表头关掉后列名回退为列号() {
        let titles = column_titles(None, 3);
        assert_eq!(titles, vec!["列1", "列2", "列3"]);

        let cells = vec!["名称".to_string(), "  ".to_string(), " 价格 ".to_string()];
        let titles = column_titles(Some(&cells), 4);
        assert_eq!(titles, vec!["名称", "列2", "价格", "列4"]);
    }

    #[test]
    fn 列起点与总宽度() {
        let w = widths();
        assert_eq!(col_x(&w, 0), ROW_NUM_W);
        assert_eq!(col_x(&w, 1), ROW_NUM_W + 100.0);
        assert_eq!(col_x(&w, 2), ROW_NUM_W + 150.0);
        assert_eq!(total_width(&w), ROW_NUM_W + 230.0);
        // 冻结与否不影响各列的内容坐标，只影响滚动量
        assert_eq!(total_width(&[]), ROW_NUM_W);
    }

    #[test]
    fn 跳列滚动量() {
        let w = widths();
        // 不冻结：目标列左边缘对齐行号列右边
        assert_eq!(h_offset_for_col(&w, false, 0), 0.0);
        assert_eq!(h_offset_for_col(&w, false, 1), 100.0);
        assert_eq!(h_offset_for_col(&w, false, 2), 150.0);
        // 冻结：首列固定，其余列从冻结列右边开始滚
        assert_eq!(h_offset_for_col(&w, true, 0), 0.0);
        assert_eq!(h_offset_for_col(&w, true, 1), 0.0);
        assert_eq!(h_offset_for_col(&w, true, 2), 50.0);
        // 越界不 panic
        assert_eq!(h_offset_for_col(&w, false, 9), 230.0);
    }

    #[test]
    fn 点击命中单元格() {
        let widths = vec![100.0f32, 50.0, 80.0];
        let viewport = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(500.0, 200.0));
        let zero = Vec2::ZERO;
        // 行号列不可选
        assert_eq!(
            hit_cell(&widths, false, Pos2::new(10.0, 10.0), viewport, zero, 5),
            None
        );
        // 第 0 行第 0 列
        assert_eq!(
            hit_cell(&widths, false, Pos2::new(70.0, 5.0), viewport, zero, 5),
            Some((0, 0))
        );
        // 第 1 行第 1 列（行高 20）
        assert_eq!(
            hit_cell(&widths, false, Pos2::new(170.0, 25.0), viewport, zero, 5),
            Some((1, 1))
        );
        // 行号超过总行数
        assert_eq!(
            hit_cell(&widths, false, Pos2::new(70.0, 1000.0), viewport, zero, 5),
            None
        );
        // 不冻结 + 横向滚 100：屏幕 x=70 → 内容 x=170 → 第 1 列
        assert_eq!(
            hit_cell(
                &widths,
                false,
                Pos2::new(70.0, 5.0),
                viewport,
                Vec2::new(100.0, 0.0),
                5
            ),
            Some((0, 1))
        );
        // 冻结 + 横向滚 100：冻结区（屏幕 64..164）恒为第 0 列
        assert_eq!(
            hit_cell(
                &widths,
                true,
                Pos2::new(100.0, 5.0),
                viewport,
                Vec2::new(100.0, 0.0),
                5
            ),
            Some((0, 0))
        );
        // 冻结 + 横向滚 100：内容 x=280 落在第 2 列
        assert_eq!(
            hit_cell(
                &widths,
                true,
                Pos2::new(180.0, 5.0),
                viewport,
                Vec2::new(100.0, 0.0),
                5
            ),
            Some((0, 2))
        );
        // 列右侧空白处不选中
        assert_eq!(
            hit_cell(&widths, false, Pos2::new(490.0, 5.0), viewport, zero, 5),
            None
        );
    }

    #[test]
    fn 拖动列宽随指针单调且用绝对基准() {
        let (start, press) = (120.0f32, 300.0f32);
        // 往右拖：x 单调递增 → 宽度单调不减
        let mut prev = resize_width(start, press, press, COL_MIN, COL_MAX);
        assert_eq!(prev, start);
        for x in [301.0, 305.0, 340.0, 399.0, 600.0, 900.0] {
            let w = resize_width(start, press, x, COL_MIN, COL_MAX);
            assert!(w >= prev, "x={x} width={w} prev={prev}");
            prev = w;
        }
        // 往左拖：x 单调递减 → 宽度单调不增
        let mut prev = resize_width(start, press, press, COL_MIN, COL_MAX);
        for x in [299.0, 280.0, 250.0, 100.0, 0.0] {
            let w = resize_width(start, press, x, COL_MIN, COL_MAX);
            assert!(w <= prev, "x={x} width={w} prev={prev}");
            prev = w;
        }
        // 同一组输入反复调用结果相同（不是增量累加）
        for _ in 0..5 {
            assert_eq!(resize_width(100.0, 50.0, 120.0, COL_MIN, COL_MAX), 170.0);
        }
    }

    #[test]
    fn 拖动列宽夹紧到上下限() {
        // 往右拖过头 → 上限
        assert_eq!(
            resize_width(100.0, 0.0, 10_000.0, COL_MIN, COL_MAX),
            COL_MAX
        );
        // 往左拖过头 → 下限
        assert_eq!(
            resize_width(100.0, 10_000.0, 0.0, COL_MIN, COL_MAX),
            COL_MIN
        );
        // 从右往左拖到中间：100 - 30 = 70
        assert_eq!(resize_width(100.0, 200.0, 170.0, COL_MIN, COL_MAX), 70.0);
    }

    #[test]
    fn 自适应贴合最长内容() {
        let measure = |s: &str| s.chars().count() as f32 * 7.0;
        let cells = vec!["abc".to_string(), "abcdefgh".to_string()];
        let w = autofit_width(measure, "标题", &cells, 20.0, 800.0, 8.0);
        assert!((w - (8.0 * 7.0 + 8.0)).abs() < 0.01, "w={w}");
    }

    #[test]
    fn 自适应被上下限夹住() {
        let measure = |s: &str| s.chars().count() as f32 * 7.0;
        // 内容太窄 → 取最小宽度
        let w = autofit_width(measure, "a", &["".to_string()], 40.0, 800.0, 8.0);
        assert_eq!(w, 40.0);
        // 内容太宽 → 取最大宽度
        let long = "x".repeat(1000);
        let w = autofit_width(measure, "", &[long], 40.0, 800.0, 8.0);
        assert_eq!(w, 800.0);
    }

    #[test]
    fn 自适应只量前若干字符() {
        // 1000 字符 × 7 = 7000，但只量前 160 字符 → 1120 + 8，仍超过上限 800
        let measure = |s: &str| s.chars().count() as f32 * 7.0;
        let long = "y".repeat(1000);
        let w = autofit_width(measure, "", &[long], 40.0, 2000.0, 8.0);
        assert!(
            (w - (AUTOFIT_CHARS as f32 * 7.0 + 8.0)).abs() < 0.01,
            "w={w}"
        );
    }

    #[test]
    fn 多字节内容按字符截断() {
        // 不能被 UTF-8 字节边界截断而 panic
        let s = "中文内容".repeat(100);
        let t = truncate_for_measure(&s);
        assert_eq!(t.chars().count(), AUTOFIT_CHARS);
        assert!(s.starts_with(t));
    }
}
