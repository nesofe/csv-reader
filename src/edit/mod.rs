//! edit：编辑态与键位状态机（不含 egui、暂不依赖 write）。归属 `dev-edit`。
//!
//! 输入是按键与当前选中格，输出是动作（进入编辑 / 提交 / 移动 / 清空 / 撤销）。
//! 真正的写盘由 `dev-view` 接线时交给 `write::EditSession`。
//!
//! 边界（REQ-068）：不做插入/删除中间行、不做多选区、不做填充柄。
//!
//! # 键位表（REQ-061 / REQ-069）
//!
//! | 按键 | 导航态（未编辑） | 编辑态 |
//! | --- | --- | --- |
//! | 单击 | `select()` 选格 | —— |
//! | 双击 / `F2` | `StartEdit`，缓冲 = 原值 | `F2` 无动作（防重复进入） |
//! | `Char(c)` | `StartEditOverwrite`，缓冲 = `c` | 在光标处插入 `c` |
//! | `Enter` | 下移 | 提交并下移 |
//! | `Shift+Enter` | 上移 | 提交并上移 |
//! | `Tab` | 右移 | 提交并右移 |
//! | `Shift+Tab` | 左移 | 提交并左移 |
//! | `Esc` | 无动作 | `Cancel`，丢弃缓冲（不产生 `Commit`，原值不变） |
//! | `Delete` | `ClearCell`（空格子无动作） | 删除光标后一个字符 |
//! | `Backspace` | 无动作（见下） | 删除光标前一个字符 |
//! | 方向键 | 移动选中格 | 左右移光标；上下提交并移动（同 Excel 单元格内编辑） |
//! | `Home` / `End` | 本行首列 / 末列 | 光标移到缓冲首 / 尾 |
//! | `Ctrl+Home` / `Ctrl+End` | 首格 / 末格 | 光标移到缓冲首 / 尾 |
//! | `Ctrl+Z` | `Undo` | 无动作（不打断正在编辑的文本） |
//! | `Ctrl+S` | `RequestSave` | `CommitThenSave`（无改动则 `RequestSave`） |
//!
//! # 已定的行为选择（REQ-061 的边界，行为自定但必须一致）
//!
//! - 移动一律**夹紧**在表内：末行 `Enter` 停在末行，末列 `Tab` 停在末列；
//!   首行 `Shift+Enter` / 首列 `Shift+Tab` 同理，不环绕、不越界。
//! - 0 行或 0 列的空白表：`on_key` 一律返回 [`Action::None`]，不 panic。
//! - 越界坐标：`select()` 夹紧到合法范围；表为空时选中固定为 `(0, 0)`。
//! - 导航态 `Backspace` 无动作。REQ-069 只要求 `Delete` 清空；Excel 的
//!   `Backspace` 语义介于「清空」和「进入编辑」之间，这里不做，避免误删。
//! - 编辑后提交的值与原值相同（例如 `F2` 后直接 `Enter`）时不产生
//!   [`Action::Commit`]，只移动；避免无改动却产生未保存标记。
//! - 单击另一格 = **点走即提交**（Excel 行为）：[`EditState::select`] 返回
//!   [`Action::Commit`]（值有变化时），不会静默丢弃输入。
//!
//! # 调用约定
//!
//! - [`Action::StartEdit`] / [`Action::StartEditOverwrite`] 之后，文本已经在
//!   [`EditState::buffer`] 里，UI 不要再把触发按键的字符插一遍。
//! - 编辑态的普通输入（字符 / 退格 / 移动光标）返回 [`Action::None`]，但状态已改变；
//!   UI 直接读 `buffer()` / `cursor()` 重绘即可。
//! - [`Action::Commit`] 的 `row` / `col` 是**提交前**的格，`selection()` 是**提交后**的格。
//! - [`Action::CommitThenSave`] 必须**先落值、再保存**；不能只保存不落值。
//! - 鼠标单击统一走 [`EditState::select`]（会返回待提交的改动）；不要直接改坐标。

#![allow(dead_code)]

/// 逻辑按键。与 egui 解耦，由 `dev-view` 把窗口事件翻译成这些值。
///
/// `ShiftEnter` / `ShiftTab` 单独成键，避免调用方再传修饰键状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// 输入一个字符（已处理输入法提交与修饰键）。
    Char(char),
    Backspace,
    Delete,
    Enter,
    Tab,
    ShiftEnter,
    ShiftTab,
    Esc,
    F2,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    CtrlHome,
    CtrlEnd,
    CtrlZ,
    /// `Ctrl+S`，对应 [`Action::RequestSave`]（编辑态为 [`Action::CommitThenSave`]）。
    CtrlS,
}

/// 状态机对外产出的动作。调用方负责执行（改值、移动、落盘等）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// 什么都不用做。编辑态下的文本修改也返回它（状态已变，读 `buffer()`）。
    None,
    /// 进入编辑态，缓冲 = 当前值（双击 / `F2`）。
    StartEdit,
    /// 进入编辑态并覆盖原值：缓冲已等于触发字符（直接打字）。
    StartEditOverwrite,
    /// 提交一个格子的新值。`row` / `col` 是提交前的选中格。
    Commit {
        row: usize,
        col: usize,
        value: String,
    },
    /// 编辑态按 `Ctrl+S`：先提交这个格子的新值，再保存。
    ///
    /// 调用方必须**先落值、再保存**。若缓冲与原值相同，则不会产生本动作，
    /// 而是直接返回 [`Action::RequestSave`]。
    CommitThenSave {
        row: usize,
        col: usize,
        value: String,
    },
    /// 取消本次编辑，恢复原值（UI 不需要写回任何东西，原值本就没动）。
    Cancel,
    /// 选中格移动（已夹紧在表内）。
    MoveTo { row: usize, col: usize },
    /// 清空当前格（`Delete`）。
    ClearCell { row: usize, col: usize },
    /// 请求撤销一次（撤销栈在 `write` 侧，REQ-068）。
    Undo,
    /// 请求保存（`Ctrl+S`）。
    RequestSave,
}

/// 编辑态 / 选中态状态机。
///
/// 只保存「当前选中格 + 编辑缓冲 + 光标」，不持有任何单元格数据；
/// 单元格的当前值由调用方通过 [`EditState::on_key`] 的 `current_value` 传入。
#[derive(Debug, Clone)]
pub struct EditState {
    rows: usize,
    cols: usize,
    row: usize,
    col: usize,
    editing: bool,
    buffer: String,
    /// 进入编辑时的原值，用于判断提交是否有实际改动。
    base: String,
    /// 光标位置，`buffer` 的字节下标，总落在字符边界上。
    cursor: usize,
}

impl EditState {
    /// 新建状态：选中 `(0, 0)`，不在编辑态。`rows` / `cols` 可以是 0。
    pub fn new(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            row: 0,
            col: 0,
            editing: false,
            buffer: String::new(),
            base: String::new(),
            cursor: 0,
        }
    }

    /// 当前表尺寸 `(行数, 列数)`。
    pub fn dimensions(&self) -> (usize, usize) {
        (self.rows, self.cols)
    }

    /// 当前选中格 `(行, 列)`。空白表的选中格固定为 `(0, 0)`。
    pub fn selection(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    /// 是否处于编辑态。
    pub fn is_editing(&self) -> bool {
        self.editing
    }

    /// 编辑缓冲。非编辑态时为空串。
    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    /// 编辑光标在 `buffer` 中的字节下标（总在 UTF-8 字符边界上）。
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// 鼠标单击选格。坐标越界时夹紧；表为空时固定为 `(0, 0)`。
    ///
    /// 若正在编辑，按 Excel 的「点走即提交」处理：值有变化时返回
    /// [`Action::Commit`]（`row` / `col` 是**点走前**的格，调用方先落值），
    /// 值没变化则返回 [`Action::None`]。**不会静默丢弃输入。**
    pub fn select(&mut self, row: usize, col: usize) -> Action {
        let action = if self.editing {
            let old_row = self.row;
            let old_col = self.col;
            let value = std::mem::take(&mut self.buffer);
            let base = std::mem::take(&mut self.base);
            self.editing = false;
            self.cursor = 0;
            if value == base {
                Action::None
            } else {
                Action::Commit {
                    row: old_row,
                    col: old_col,
                    value,
                }
            }
        } else {
            Action::None
        };
        self.row = row;
        self.col = col;
        self.clamp_selection();
        action
    }

    /// 表尺寸变化（打开新文件、重新解析等）时同步。
    ///
    /// 会退出编辑态并把选中格夹紧到新范围内；行/列变成 0 时选中固定为 `(0, 0)`。
    pub fn set_dimensions(&mut self, rows: usize, cols: usize) {
        self.rows = rows;
        self.cols = cols;
        self.abort_edit();
        self.clamp_selection();
    }

    /// 鼠标双击：进入编辑态并保留原值。已在编辑态或表为空时返回 [`Action::None`]。
    ///
    /// 效果与 `F2` 一致（REQ-061：F2 与双击等价）。
    pub fn on_double_click(&mut self, current_value: &str) -> Action {
        if !self.has_cell() {
            return Action::None;
        }
        if self.editing {
            return Action::None;
        }
        self.begin_edit(current_value)
    }

    /// 处理一个按键。
    ///
    /// `current_value` 是**当前选中格此刻的值**（显示值即可）。它用于：
    /// - 双击 / `F2` 时填充编辑缓冲；
    /// - 直接打字覆盖时记录原值，供提交时判断值是否真的变了；
    /// - `Delete` 时判断空格子是否需要产生清空动作。
    pub fn on_key(&mut self, key: Key, current_value: &str) -> Action {
        if !self.has_cell() {
            return Action::None;
        }
        // 防御：调用方可能直接改了尺寸或坐标，进来先夹紧一次。
        self.clamp_selection();

        if self.editing {
            self.on_key_editing(key)
        } else {
            self.on_key_navigation(key, current_value)
        }
    }

    // ---- 内部：状态 ----

    fn has_cell(&self) -> bool {
        self.rows > 0 && self.cols > 0
    }

    fn clamp_row(&self, row: usize) -> usize {
        if self.rows == 0 {
            0
        } else {
            row.min(self.rows - 1)
        }
    }

    fn clamp_col(&self, col: usize) -> usize {
        if self.cols == 0 {
            0
        } else {
            col.min(self.cols - 1)
        }
    }

    /// 夹紧整个选中坐标。任一维为 0 时整张表不可选，选中固定为 `(0, 0)`。
    fn clamp_selection(&mut self) {
        if self.has_cell() {
            self.row = self.row.min(self.rows - 1);
            self.col = self.col.min(self.cols - 1);
        } else {
            self.row = 0;
            self.col = 0;
        }
    }

    fn begin_edit(&mut self, current_value: &str) -> Action {
        self.editing = true;
        self.buffer.clear();
        self.buffer.push_str(current_value);
        self.base.clear();
        self.base.push_str(current_value);
        self.cursor = self.buffer.len();
        Action::StartEdit
    }

    fn abort_edit(&mut self) {
        self.editing = false;
        self.buffer.clear();
        self.base.clear();
        self.cursor = 0;
    }

    fn move_to(&mut self, row: usize, col: usize) -> Action {
        self.row = self.clamp_row(row);
        self.col = self.clamp_col(col);
        Action::MoveTo {
            row: self.row,
            col: self.col,
        }
    }

    // ---- 内部：导航态 ----

    fn on_key_navigation(&mut self, key: Key, current_value: &str) -> Action {
        match key {
            // 选中后直接打字 = 覆盖原值并进入编辑。缓冲里已经是这个字符，
            // 所以 Action 不需要再携带字符。
            Key::Char(c) => {
                self.editing = true;
                self.buffer.clear();
                self.buffer.push(c);
                self.base.clear();
                self.base.push_str(current_value);
                self.cursor = self.buffer.len();
                Action::StartEditOverwrite
            }
            Key::F2 => self.begin_edit(current_value),
            // REQ-069 只要求 Delete 清空；导航态 Backspace 不做动作。
            Key::Backspace => Action::None,
            Key::Delete => {
                if current_value.is_empty() {
                    Action::None
                } else {
                    Action::ClearCell {
                        row: self.row,
                        col: self.col,
                    }
                }
            }
            Key::Enter => self.move_to(self.row.saturating_add(1), self.col),
            Key::ShiftEnter | Key::Up => self.move_to(self.row.saturating_sub(1), self.col),
            Key::Tab => self.move_to(self.row, self.col.saturating_add(1)),
            Key::ShiftTab | Key::Left => self.move_to(self.row, self.col.saturating_sub(1)),
            Key::Down => self.move_to(self.row.saturating_add(1), self.col),
            Key::Right => self.move_to(self.row, self.col.saturating_add(1)),
            Key::Home => self.move_to(self.row, 0),
            Key::End => self.move_to(self.row, self.cols - 1),
            Key::CtrlHome => self.move_to(0, 0),
            Key::CtrlEnd => self.move_to(self.rows - 1, self.cols - 1),
            Key::Esc => Action::None,
            Key::CtrlZ => Action::Undo,
            Key::CtrlS => Action::RequestSave,
        }
    }

    // ---- 内部：编辑态 ----

    fn on_key_editing(&mut self, key: Key) -> Action {
        match key {
            Key::Char(c) => {
                self.buffer.insert(self.cursor, c);
                self.cursor += c.len_utf8();
                Action::None
            }
            Key::Backspace => {
                self.delete_backward();
                Action::None
            }
            Key::Delete => {
                self.delete_forward();
                Action::None
            }
            Key::Left => {
                self.cursor = self.prev_boundary();
                Action::None
            }
            Key::Right => {
                self.cursor = self.next_boundary();
                Action::None
            }
            Key::Home | Key::CtrlHome => {
                self.cursor = 0;
                Action::None
            }
            Key::End | Key::CtrlEnd => {
                self.cursor = self.buffer.len();
                Action::None
            }
            Key::Enter | Key::Down => self.finish_edit(1, 0),
            Key::ShiftEnter | Key::Up => self.finish_edit(-1, 0),
            Key::Tab => self.finish_edit(0, 1),
            Key::ShiftTab => self.finish_edit(0, -1),
            Key::Esc => {
                self.abort_edit();
                Action::Cancel
            }
            // Ctrl+S：先提交、再请求保存；值没变时只请求保存。
            Key::CtrlS => self.finish_edit_and_save(),
            // F2 第二次按下不产生重复行为；编辑中不抢 Ctrl+Z。
            Key::F2 | Key::CtrlZ => Action::None,
        }
    }

    /// 提交缓冲并移动选中格。值没变化时不产生 `Commit`，只移动。
    fn finish_edit(&mut self, drow: isize, dcol: isize) -> Action {
        let row = self.row;
        let col = self.col;
        let value = std::mem::take(&mut self.buffer);
        let base = std::mem::take(&mut self.base);
        self.editing = false;
        self.cursor = 0;

        let next_row = self.clamp_row(row.saturating_add_signed(drow));
        let next_col = self.clamp_col(col.saturating_add_signed(dcol));
        self.row = next_row;
        self.col = next_col;

        if value == base {
            Action::MoveTo {
                row: next_row,
                col: next_col,
            }
        } else {
            Action::Commit { row, col, value }
        }
    }

    /// `Ctrl+S` 专用：提交但不移动选中格，然后请求保存。
    fn finish_edit_and_save(&mut self) -> Action {
        let row = self.row;
        let col = self.col;
        let value = std::mem::take(&mut self.buffer);
        let base = std::mem::take(&mut self.base);
        self.editing = false;
        self.cursor = 0;
        if value == base {
            Action::RequestSave
        } else {
            Action::CommitThenSave { row, col, value }
        }
    }

    fn insert_guard(&self) -> usize {
        self.cursor.min(self.buffer.len())
    }

    fn prev_boundary(&self) -> usize {
        let cursor = self.insert_guard();
        self.buffer[..cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self) -> usize {
        let cursor = self.insert_guard();
        self.buffer[cursor..]
            .chars()
            .next()
            .map_or(cursor, |c| cursor + c.len_utf8())
    }

    fn delete_backward(&mut self) {
        let cursor = self.insert_guard();
        if cursor == 0 {
            self.cursor = 0;
            return;
        }
        let start = self.prev_boundary();
        self.buffer.replace_range(start..cursor, "");
        self.cursor = start;
    }

    fn delete_forward(&mut self) {
        let cursor = self.insert_guard();
        if cursor >= self.buffer.len() {
            self.cursor = self.buffer.len();
            return;
        }
        let end = self.next_boundary();
        self.buffer.replace_range(cursor..end, "");
        self.cursor = cursor;
    }
}

#[cfg(test)]
mod tests;
