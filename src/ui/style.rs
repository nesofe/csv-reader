//! 视觉规范：字号、间距、状态色、表格度量集中在这里。
//!
//! 本文件只放**度量与颜色**，不含布局逻辑。`mod.rs` / `table.rs` 里不再写
//! `Color32::from_rgb(...)` 或裸数字；要调外观，改这里一处即可。
//!
//! 颜色分深色 / 浅色两套（`egui` 可能跟随系统主题），状态色都按「在对应
//! 背景上可读」选取，不假设当前一定是深色。表格的斑马纹、搜索命中也是
//! 以当前面板底色为基准做 mix，因此两种主题下都不会变成刺眼的纯黄。

use eframe::egui::{self, Color32, FontId, TextStyle};

// ---------------------------------------------------------------------------
// 字号层级（pt）
// ---------------------------------------------------------------------------

/// 表头
pub const FONT_TABLE_HEADER: f32 = 13.0;
/// 单元格正文（等宽）
pub const FONT_CELL: f32 = 13.0;
/// 行号（比正文弱一级）
pub const FONT_ROW_NUM: f32 = 11.0;
/// 状态栏 / 工具栏信息
pub const FONT_STATUS: f32 = 12.0;
/// 错误提示
pub const FONT_ERROR: f32 = 13.0;
/// 普通正文 / 按钮
pub const FONT_BODY: f32 = 13.0;
/// 空状态 / 错误状态的大标题
pub const FONT_EMPTY_TITLE: f32 = 24.0;
/// 对话框标题
pub const FONT_DIALOG_TITLE: f32 = 15.0;
/// 表头里的筛选 / 排序小图标
pub const FONT_TABLE_ICON: f32 = 10.0;

// ---------------------------------------------------------------------------
// 表格度量（全部是 4 的倍数）
// ---------------------------------------------------------------------------

/// 每行高度。24 而不是 20：13pt 正文上下各有 4px 呼吸，滚 10 万行不挤。
pub const ROW_H: f32 = 24.0;
/// 表头高度。
pub const HEADER_H: f32 = 32.0;
/// 行号列宽度（始终冻结）。
pub const ROW_NUM_W: f32 = 64.0;
pub const COL_MIN: f32 = 40.0;
pub const COL_MAX: f32 = 800.0;
pub const COL_DEFAULT: f32 = 120.0;
/// 单元格左右内边距。
pub const CELL_PAD: f32 = 8.0;

// ---------------------------------------------------------------------------
// 间距（4 的倍数）
// ---------------------------------------------------------------------------

pub const SPACE_XS: f32 = 4.0;
pub const SPACE_S: f32 = 8.0;
pub const SPACE_M: f32 = 12.0;
pub const SPACE_L: f32 = 16.0;
pub const SPACE_XL: f32 = 24.0;

/// 面板内边距（上下 4、左右 8）。
pub const PANEL_MARGIN_X: i8 = 8;
pub const PANEL_MARGIN_Y: i8 = 4;

/// 控件圆角 / 卡片与窗口圆角。
pub const RADIUS_CONTROL: u8 = 4;
pub const RADIUS_CARD: u8 = 8;

/// 提示条每行高度（保存警告等）。
pub const NOTICE_LINE_H: f32 = 24.0;
/// 提示条上下内边距之和。
pub const NOTICE_PAD: f32 = 12.0;

// ---------------------------------------------------------------------------
// 状态色（深色 / 浅色各一套）
// ---------------------------------------------------------------------------

/// 正常 / 正文（状态栏用）。
const NORMAL_DARK: Color32 = Color32::from_rgb(222, 222, 228);
const NORMAL_LIGHT: Color32 = Color32::from_rgb(32, 32, 36);

/// 错误：解析失败 / 保存失败。
const ERROR_DARK: Color32 = Color32::from_rgb(255, 132, 120);
const ERROR_LIGHT: Color32 = Color32::from_rgb(176, 24, 24);

/// 警告：只读、日期降级等「不是错误但要注意」。
const WARN_DARK: Color32 = Color32::from_rgb(244, 190, 96);
const WARN_LIGHT: Color32 = Color32::from_rgb(140, 80, 0);

/// 正常成功：保存完成。
const OK_DARK: Color32 = Color32::from_rgb(118, 214, 150);
const OK_LIGHT: Color32 = Color32::from_rgb(22, 112, 58);

/// 未保存（标题栏 `*` 的应用内对应色）。
const DIRTY_DARK: Color32 = Color32::from_rgb(255, 200, 100);
const DIRTY_LIGHT: Color32 = Color32::from_rgb(150, 88, 0);

/// 搜索普通命中。深色下用暗金而不是亮黄：亮黄配浅色文字对比度不够；
/// 浅色下用浅黄，黑字仍然清楚。
const HIT_DARK: Color32 = Color32::from_rgb(150, 122, 24);
const HIT_LIGHT: Color32 = Color32::from_rgb(255, 228, 128);

/// 当前搜索命中（与普通命中区分开）。
const HIT_CURRENT_DARK: Color32 = Color32::from_rgb(52, 120, 200);
const HIT_CURRENT_LIGHT: Color32 = Color32::from_rgb(96, 160, 240);

const CARD_DARK: Color32 = Color32::from_rgb(32, 34, 38);
const CARD_LIGHT: Color32 = Color32::from_rgb(248, 248, 250);
const ERROR_CARD_DARK: Color32 = Color32::from_rgb(56, 30, 30);
const ERROR_CARD_LIGHT: Color32 = Color32::from_rgb(255, 240, 238);
const WARN_CARD_DARK: Color32 = Color32::from_rgb(56, 46, 28);
const WARN_CARD_LIGHT: Color32 = Color32::from_rgb(255, 248, 230);

pub fn normal(dark: bool) -> Color32 {
    if dark {
        NORMAL_DARK
    } else {
        NORMAL_LIGHT
    }
}

pub fn error(dark: bool) -> Color32 {
    if dark {
        ERROR_DARK
    } else {
        ERROR_LIGHT
    }
}

pub fn warning(dark: bool) -> Color32 {
    if dark {
        WARN_DARK
    } else {
        WARN_LIGHT
    }
}

pub fn ok(dark: bool) -> Color32 {
    if dark {
        OK_DARK
    } else {
        OK_LIGHT
    }
}

pub fn dirty(dark: bool) -> Color32 {
    if dark {
        DIRTY_DARK
    } else {
        DIRTY_LIGHT
    }
}

pub fn card_fill(dark: bool) -> Color32 {
    if dark {
        CARD_DARK
    } else {
        CARD_LIGHT
    }
}

pub fn error_card_fill(dark: bool) -> Color32 {
    if dark {
        ERROR_CARD_DARK
    } else {
        ERROR_CARD_LIGHT
    }
}

pub fn warn_card_fill(dark: bool) -> Color32 {
    if dark {
        WARN_CARD_DARK
    } else {
        WARN_CARD_LIGHT
    }
}

// ---------------------------------------------------------------------------
// 表格用色：都基于当前面板底色，深/浅主题都成立
// ---------------------------------------------------------------------------

/// 斑马纹：深色下提亮 6%，浅色下压暗 5%。
pub fn zebra(panel_fill: Color32, dark: bool) -> Color32 {
    if dark {
        mix(panel_fill, Color32::WHITE, 0.06)
    } else {
        mix(panel_fill, Color32::BLACK, 0.05)
    }
}

/// 表头顶色：比斑马纹再重一点，和表体分层。
pub fn table_header_bg(panel_fill: Color32, dark: bool) -> Color32 {
    if dark {
        mix(panel_fill, Color32::WHITE, 0.12)
    } else {
        mix(panel_fill, Color32::BLACK, 0.08)
    }
}

/// 搜索命中底色。`is_current` 时用蓝色强调，普通命中用金色。
pub fn search_hit_bg(bg: Color32, dark: bool, is_current: bool) -> Color32 {
    let (tint, t) = if is_current {
        (
            if dark {
                HIT_CURRENT_DARK
            } else {
                HIT_CURRENT_LIGHT
            },
            0.55,
        )
    } else {
        (if dark { HIT_DARK } else { HIT_LIGHT }, 0.45)
    };
    mix(bg, tint, t)
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

// ---------------------------------------------------------------------------
// 字体与文本样式
// ---------------------------------------------------------------------------

pub fn cell_font() -> FontId {
    FontId::monospace(FONT_CELL)
}

pub fn row_num_font() -> FontId {
    FontId::monospace(FONT_ROW_NUM)
}

pub fn table_header_font() -> FontId {
    FontId::proportional(FONT_TABLE_HEADER)
}

pub fn status_font() -> FontId {
    FontId::proportional(FONT_STATUS)
}

/// 状态栏一行文本（文件信息、搜索计数、视图行数）。
pub fn status_text(ui: &egui::Ui, text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text)
        .font(status_font())
        .color(normal(ui.visuals().dark_mode))
}

/// 空状态 / 错误状态的大标题。
pub fn empty_title(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text)
        .font(FontId::proportional(FONT_EMPTY_TITLE))
        .strong()
}

/// 空状态 / 错误状态的说明正文。
pub fn body_text(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).font(FontId::proportional(FONT_BODY))
}

/// 对话框级标题（保存失败等）。
pub fn dialog_title(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text)
        .font(FontId::proportional(FONT_DIALOG_TITLE))
        .strong()
}

/// 工具栏 / 提示条面板的边框（上下 4、左右 8，统一到 4 的倍数）。
pub fn panel_frame(style: &egui::Style) -> egui::Frame {
    egui::Frame::side_top_panel(style)
        .inner_margin(egui::Margin::symmetric(PANEL_MARGIN_X, PANEL_MARGIN_Y))
}

/// 提示条面板最小高度（`rows` 行文本）。
pub fn notice_min_height(rows: usize) -> f32 {
    NOTICE_PAD + NOTICE_LINE_H * rows as f32
}

// ---------------------------------------------------------------------------
// 全局样式
// ---------------------------------------------------------------------------

/// 应用视觉规范。只需在拿到 `egui::Context` 后调用一次；深/浅两套样式
/// 都会被改写，因此之后切换主题也不会退回默认字号与间距。
pub fn apply(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        // 字号层级：所有默认文字都有名字，不在控件里写魔数。
        style
            .text_styles
            .insert(TextStyle::Heading, FontId::proportional(FONT_EMPTY_TITLE));
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(FONT_BODY));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(FONT_BODY));
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(FONT_STATUS));
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(FONT_CELL));

        // 间距：全部 4 的倍数。按钮 8×4，控件高 24，窗口边距 12。
        style.spacing.item_spacing = egui::vec2(SPACE_S, SPACE_XS);
        style.spacing.button_padding = egui::vec2(SPACE_S, SPACE_XS);
        style.spacing.interact_size = egui::vec2(48.0, 24.0);
        style.spacing.window_margin = egui::Margin::same(SPACE_M as i8);
        style.spacing.menu_margin = egui::Margin::same(SPACE_S as i8);
        style.spacing.indent = SPACE_L;
        style.spacing.icon_width = SPACE_L;
        style.spacing.icon_width_inner = SPACE_S;
        style.spacing.icon_spacing = SPACE_XS;
        style.spacing.extra_text_line_spacing = 0.0;

        // 圆角：控件 4、窗口 8，与卡片一致。
        style.visuals.window_corner_radius = egui::CornerRadius::same(RADIUS_CARD);
        style.visuals.menu_corner_radius = egui::CornerRadius::same(RADIUS_CARD);
        let widgets = &mut style.visuals.widgets;
        for widget in [
            &mut widgets.noninteractive,
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            widget.corner_radius = egui::CornerRadius::same(RADIUS_CONTROL);
        }

        // 内置控件的错误/警告色与状态色保持一致。
        let dark = style.visuals.dark_mode;
        style.visuals.error_fg_color = error(dark);
        style.visuals.warn_fg_color = warning(dark);
        style.visuals.hyperlink_color = if dark {
            Color32::from_rgb(120, 180, 255)
        } else {
            Color32::from_rgb(0, 90, 180)
        };
    });
}
