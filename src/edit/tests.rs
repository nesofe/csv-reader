//! `edit` 状态机单测。覆盖 REQ-061 的逐条键位与 REQ-061 的全部边界。
//!
//! 坐标约定：`(row, col)` 从 0 开始，故 B7 = `(6, 1)`，C3 = `(2, 2)`，D5 = `(4, 3)`。

use super::*;

fn commit(row: usize, col: usize, value: &str) -> Action {
    Action::Commit {
        row,
        col,
        value: value.to_string(),
    }
}

fn move_to(row: usize, col: usize) -> Action {
    Action::MoveTo { row, col }
}

const ALL_KEYS: [Key; 20] = [
    Key::Char('x'),
    Key::Backspace,
    Key::Delete,
    Key::Enter,
    Key::Tab,
    Key::ShiftEnter,
    Key::ShiftTab,
    Key::Esc,
    Key::F2,
    Key::Up,
    Key::Down,
    Key::Left,
    Key::Right,
    Key::Home,
    Key::End,
    Key::CtrlHome,
    Key::CtrlEnd,
    Key::CtrlZ,
    Key::CtrlS,
    Key::Char('中'),
];

#[test]
fn new_state_defaults() {
    let st = EditState::new(10, 5);
    assert_eq!(st.dimensions(), (10, 5));
    assert_eq!(st.selection(), (0, 0));
    assert!(!st.is_editing());
    assert_eq!(st.buffer(), "");
    assert_eq!(st.cursor(), 0);
}

#[test]
fn select_clamps_out_of_bounds() {
    let mut st = EditState::new(10, 5);
    st.select(6, 1); // B7
    assert_eq!(st.selection(), (6, 1));

    st.select(999, 999);
    assert_eq!(st.selection(), (9, 4));

    st.select(usize::MAX, usize::MAX);
    assert_eq!(st.selection(), (9, 4));
}

#[test]
fn select_on_empty_table_stays_at_origin() {
    let mut st = EditState::new(0, 0);
    st.select(3, 4);
    assert_eq!(st.selection(), (0, 0));
    assert!(!st.is_editing());

    let mut only_cols = EditState::new(0, 7);
    only_cols.select(2, 2);
    assert_eq!(only_cols.selection(), (0, 0));
}

#[test]
fn double_click_enters_edit_and_keeps_value() {
    let mut st = EditState::new(10, 5);
    st.select(2, 2); // C3
    assert_eq!(st.on_double_click("原值"), Action::StartEdit);
    assert!(st.is_editing());
    assert_eq!(st.buffer(), "原值");
    assert_eq!(st.cursor(), "原值".len());
}

#[test]
fn double_click_on_empty_table_is_noop() {
    let mut st = EditState::new(0, 3);
    assert_eq!(st.on_double_click("x"), Action::None);
    assert!(!st.is_editing());
}

#[test]
fn f2_enters_edit_and_keeps_value() {
    let mut st = EditState::new(10, 5);
    st.select(0, 1);
    assert_eq!(st.on_key(Key::F2, "abc"), Action::StartEdit);
    assert!(st.is_editing());
    assert_eq!(st.buffer(), "abc");
}

#[test]
fn f2_twice_does_not_duplicate() {
    let mut st = EditState::new(10, 5);
    st.select(0, 1);
    assert_eq!(st.on_key(Key::F2, "abc"), Action::StartEdit);
    assert_eq!(st.on_key(Key::F2, "abc"), Action::None);
    assert!(st.is_editing());
    assert_eq!(st.buffer(), "abc");
    assert_eq!(st.cursor(), 3);
}

#[test]
fn double_click_while_editing_does_not_restart() {
    let mut st = EditState::new(10, 5);
    st.select(1, 1);
    st.on_key(Key::F2, "abc");
    st.on_key(Key::Char('X'), "abc");
    assert_eq!(st.buffer(), "abcX");
    assert_eq!(st.on_double_click("abc"), Action::None);
    assert_eq!(st.buffer(), "abcX");
}

#[test]
fn typing_starts_edit_and_overwrites_value() {
    let mut st = EditState::new(10, 5);
    st.select(1, 2);
    assert_eq!(
        st.on_key(Key::Char('9'), "旧值"),
        Action::StartEditOverwrite
    );
    assert!(st.is_editing());
    assert_eq!(st.buffer(), "9");
    assert_eq!(st.cursor(), 1);
}

#[test]
fn typing_after_overwrite_appends() {
    let mut st = EditState::new(10, 5);
    st.select(1, 2);
    st.on_key(Key::Char('9'), "旧值");
    assert_eq!(st.on_key(Key::Char('1'), "旧值"), Action::None);
    assert_eq!(st.buffer(), "91");
}

#[test]
fn acceptance_b7_type_9_enter() {
    // 选中 B7 输入 9 按 Enter → B7 = 9 且选中格移到 B8。
    let mut st = EditState::new(20, 5);
    st.select(6, 1);
    assert_eq!(st.on_key(Key::Char('9'), ""), Action::StartEditOverwrite);
    assert_eq!(st.on_key(Key::Enter, ""), commit(6, 1, "9"));
    assert!(!st.is_editing());
    assert_eq!(st.selection(), (7, 1)); // B8
}

#[test]
fn enter_commits_and_moves_down() {
    let mut st = EditState::new(10, 3);
    st.select(3, 2);
    st.on_key(Key::F2, "old");
    st.on_key(Key::Char('!'), "old");
    assert_eq!(st.on_key(Key::Enter, "old"), commit(3, 2, "old!"));
    assert_eq!(st.selection(), (4, 2));
    assert_eq!(st.buffer(), "");
}

#[test]
fn enter_on_last_row_clamps() {
    let mut st = EditState::new(10, 3);
    st.select(9, 1); // 末行
    st.on_key(Key::Char('x'), "");
    assert_eq!(st.on_key(Key::Enter, ""), commit(9, 1, "x"));
    assert_eq!(st.selection(), (9, 1)); // 不越界
}

#[test]
fn shift_enter_commits_and_moves_up() {
    let mut st = EditState::new(10, 3);
    st.select(5, 2);
    st.on_key(Key::Char('x'), "");
    assert_eq!(st.on_key(Key::ShiftEnter, ""), commit(5, 2, "x"));
    assert_eq!(st.selection(), (4, 2));
}

#[test]
fn shift_enter_on_first_row_clamps() {
    let mut st = EditState::new(10, 3);
    st.select(0, 2);
    st.on_key(Key::Char('x'), "");
    assert_eq!(st.on_key(Key::ShiftEnter, ""), commit(0, 2, "x"));
    assert_eq!(st.selection(), (0, 2));
}

#[test]
fn tab_commits_and_moves_right() {
    let mut st = EditState::new(10, 3);
    st.select(2, 0);
    st.on_key(Key::Char('x'), "");
    assert_eq!(st.on_key(Key::Tab, ""), commit(2, 0, "x"));
    assert_eq!(st.selection(), (2, 1));
}

#[test]
fn tab_on_last_col_clamps() {
    let mut st = EditState::new(10, 3);
    st.select(2, 2); // 末列
    st.on_key(Key::Char('x'), "");
    assert_eq!(st.on_key(Key::Tab, ""), commit(2, 2, "x"));
    assert_eq!(st.selection(), (2, 2)); // 不越界
}

#[test]
fn shift_tab_commits_and_moves_left() {
    let mut st = EditState::new(10, 3);
    st.select(2, 2);
    st.on_key(Key::Char('x'), "");
    assert_eq!(st.on_key(Key::ShiftTab, ""), commit(2, 2, "x"));
    assert_eq!(st.selection(), (2, 1));
}

#[test]
fn shift_tab_on_first_col_clamps() {
    let mut st = EditState::new(10, 3);
    st.select(2, 0);
    st.on_key(Key::Char('x'), "");
    assert_eq!(st.on_key(Key::ShiftTab, ""), commit(2, 0, "x"));
    assert_eq!(st.selection(), (2, 0));
}

#[test]
fn acceptance_c3_double_click_esc_keeps_value() {
    // 双击 C3 后按 Esc → C3 原值不变（状态机不产生 Commit，缓冲被丢弃）。
    let mut st = EditState::new(10, 5);
    st.select(2, 2);
    assert_eq!(st.on_double_click("原值"), Action::StartEdit);
    assert_eq!(st.buffer(), "原值");
    assert_eq!(st.on_key(Key::Char('X'), "原值"), Action::None);
    assert_eq!(st.buffer(), "原值X");
    assert_eq!(st.on_key(Key::Esc, "原值"), Action::Cancel);
    assert!(!st.is_editing());
    assert_eq!(st.buffer(), "");
    assert_eq!(st.selection(), (2, 2));
}

#[test]
fn esc_in_navigation_is_noop() {
    let mut st = EditState::new(10, 5);
    st.select(1, 1);
    assert_eq!(st.on_key(Key::Esc, "abc"), Action::None);
    assert!(!st.is_editing());
    assert_eq!(st.selection(), (1, 1));
    assert_eq!(st.buffer(), "");
}

#[test]
fn acceptance_d5_delete_clears_cell() {
    let mut st = EditState::new(10, 5);
    st.select(4, 3); // D5
    assert_eq!(
        st.on_key(Key::Delete, "abc"),
        Action::ClearCell { row: 4, col: 3 }
    );
    assert_eq!(st.selection(), (4, 3));
    assert!(!st.is_editing());
}

#[test]
fn delete_on_empty_cell_is_noop() {
    let mut st = EditState::new(10, 5);
    st.select(4, 3);
    assert_eq!(st.on_key(Key::Delete, ""), Action::None);
}

#[test]
fn backspace_in_navigation_is_noop() {
    let mut st = EditState::new(10, 5);
    st.select(4, 3);
    assert_eq!(st.on_key(Key::Backspace, "abc"), Action::None);
    assert_eq!(st.selection(), (4, 3));
    assert!(!st.is_editing());
}

#[test]
fn delete_in_edit_removes_char_after_cursor() {
    let mut st = EditState::new(3, 3);
    st.select(0, 0);
    st.on_key(Key::Char('a'), "");
    st.on_key(Key::Char('b'), "");
    st.on_key(Key::Char('c'), "");
    st.on_key(Key::Left, "abc"); // 光标在 b 后：a b | c
    assert_eq!(st.cursor(), 2);
    assert_eq!(st.on_key(Key::Delete, "abc"), Action::None);
    assert_eq!(st.buffer(), "ab");
    assert_eq!(st.cursor(), 2);
    // 光标已在末尾，再按 Delete 无动作也不 panic。
    assert_eq!(st.on_key(Key::Delete, "abc"), Action::None);
    assert_eq!(st.buffer(), "ab");
}

#[test]
fn backspace_in_edit_removes_char_before_cursor() {
    let mut st = EditState::new(3, 3);
    st.select(0, 0);
    st.on_key(Key::Char('a'), "");
    st.on_key(Key::Char('b'), "");
    // 光标在末尾
    assert_eq!(st.on_key(Key::Backspace, "ab"), Action::None);
    assert_eq!(st.buffer(), "a");
    assert_eq!(st.cursor(), 1);
    assert_eq!(st.on_key(Key::Backspace, "a"), Action::None);
    assert_eq!(st.buffer(), "");
    // 空缓冲再退格不 panic。
    assert_eq!(st.on_key(Key::Backspace, ""), Action::None);
    assert_eq!(st.cursor(), 0);
}

#[test]
fn backspace_on_utf8_is_char_boundary_safe() {
    let mut st = EditState::new(3, 3);
    st.select(0, 0);
    st.on_key(Key::F2, "中文");
    assert_eq!(st.on_key(Key::Backspace, "中文"), Action::None);
    assert_eq!(st.buffer(), "中");
    assert_eq!(st.cursor(), "中".len());
    assert_eq!(st.on_key(Key::Backspace, "中"), Action::None);
    assert_eq!(st.buffer(), "");
}

#[test]
fn unicode_typing_and_cursor_are_boundary_safe() {
    let mut st = EditState::new(3, 3);
    st.select(0, 0);
    st.on_key(Key::Char('🙂'), "");
    assert_eq!(st.buffer(), "🙂");
    st.on_key(Key::Char('中'), "🙂");
    assert_eq!(st.buffer(), "🙂中");
    assert_eq!(st.cursor(), "🙂中".len());
    st.on_key(Key::Left, "🙂中");
    assert_eq!(st.cursor(), "🙂".len());
    st.on_key(Key::Backspace, "🙂中");
    assert_eq!(st.buffer(), "中");
}

#[test]
fn arrows_move_selection_and_clamp() {
    let mut st = EditState::new(3, 3);
    st.select(1, 1);
    assert_eq!(st.on_key(Key::Up, ""), move_to(0, 1));
    assert_eq!(st.selection(), (0, 1));
    assert_eq!(st.on_key(Key::Up, ""), move_to(0, 1)); // 夹紧
    assert_eq!(st.on_key(Key::Left, ""), move_to(0, 0));
    assert_eq!(st.on_key(Key::Left, ""), move_to(0, 0)); // 夹紧
    assert_eq!(st.on_key(Key::Down, ""), move_to(1, 0));
    assert_eq!(st.on_key(Key::Right, ""), move_to(1, 1));
    assert_eq!(st.selection(), (1, 1));
}

#[test]
fn left_right_in_edit_move_cursor_without_committing() {
    let mut st = EditState::new(3, 3);
    st.select(0, 0);
    st.on_key(Key::Char('a'), "");
    st.on_key(Key::Char('b'), "");
    assert_eq!(st.on_key(Key::Left, "ab"), Action::None);
    assert_eq!(st.cursor(), 1);
    assert!(st.is_editing());
    assert_eq!(st.selection(), (0, 0));
    assert_eq!(st.on_key(Key::Left, "ab"), Action::None);
    assert_eq!(st.cursor(), 0);
    assert_eq!(st.on_key(Key::Left, "ab"), Action::None); // 夹紧
    assert_eq!(st.cursor(), 0);
    assert_eq!(st.on_key(Key::Right, "ab"), Action::None);
    assert_eq!(st.cursor(), 1);
}

#[test]
fn up_down_in_edit_commits_and_moves() {
    let mut st = EditState::new(5, 3);
    st.select(2, 1);
    st.on_key(Key::F2, "v");
    st.on_key(Key::Char('1'), "v");
    assert_eq!(st.on_key(Key::Up, "v"), commit(2, 1, "v1"));
    assert!(!st.is_editing());
    assert_eq!(st.selection(), (1, 1));

    st.on_key(Key::F2, "w");
    st.on_key(Key::Char('2'), "w");
    assert_eq!(st.on_key(Key::Down, "w"), commit(1, 1, "w2"));
    assert_eq!(st.selection(), (2, 1));
}

#[test]
fn home_end_in_navigation_go_to_row_edges() {
    let mut st = EditState::new(4, 5);
    st.select(2, 2);
    assert_eq!(st.on_key(Key::Home, ""), move_to(2, 0));
    assert_eq!(st.on_key(Key::End, ""), move_to(2, 4));
}

#[test]
fn home_end_in_edit_move_cursor() {
    let mut st = EditState::new(4, 5);
    st.select(0, 0);
    st.on_key(Key::F2, "abcdef");
    assert_eq!(st.on_key(Key::Home, "abcdef"), Action::None);
    assert_eq!(st.cursor(), 0);
    assert_eq!(st.on_key(Key::End, "abcdef"), Action::None);
    assert_eq!(st.cursor(), 6);
    assert_eq!(st.on_key(Key::CtrlHome, "abcdef"), Action::None);
    assert_eq!(st.cursor(), 0);
    assert_eq!(st.on_key(Key::CtrlEnd, "abcdef"), Action::None);
    assert_eq!(st.cursor(), 6);
}

#[test]
fn ctrl_home_end_jump_to_corners() {
    let mut st = EditState::new(100, 20);
    st.select(50, 10);
    assert_eq!(st.on_key(Key::CtrlHome, ""), move_to(0, 0));
    assert_eq!(st.on_key(Key::CtrlEnd, ""), move_to(99, 19));
}

#[test]
fn ctrl_z_emits_undo_in_navigation() {
    let mut st = EditState::new(3, 3);
    assert_eq!(st.on_key(Key::CtrlZ, ""), Action::Undo);
}

#[test]
fn ctrl_z_in_edit_is_ignored() {
    let mut st = EditState::new(3, 3);
    st.select(0, 0);
    st.on_key(Key::F2, "abc");
    assert_eq!(st.on_key(Key::CtrlZ, "abc"), Action::None);
    assert!(st.is_editing());
    assert_eq!(st.buffer(), "abc");
}

#[test]
fn ctrl_s_requests_save_in_navigation() {
    let mut st = EditState::new(3, 3);
    assert_eq!(st.on_key(Key::CtrlS, ""), Action::RequestSave);
}

#[test]
fn ctrl_s_in_edit_commits_then_saves() {
    // 编辑态 Ctrl+S：先落值、再保存，不会丢正在输入的内容。
    let mut st = EditState::new(3, 3);
    st.select(1, 1);
    st.on_key(Key::F2, "abc");
    st.on_key(Key::Char('X'), "abc");
    assert_eq!(
        st.on_key(Key::CtrlS, "abc"),
        Action::CommitThenSave {
            row: 1,
            col: 1,
            value: "abcX".to_string(),
        }
    );
    assert!(!st.is_editing());
    assert_eq!(st.buffer(), "");
    assert_eq!(st.selection(), (1, 1)); // 不移动
}

#[test]
fn ctrl_s_in_edit_without_change_just_requests_save() {
    let mut st = EditState::new(3, 3);
    st.select(1, 1);
    st.on_key(Key::F2, "abc");
    assert_eq!(st.on_key(Key::CtrlS, "abc"), Action::RequestSave);
    assert!(!st.is_editing());
    assert_eq!(st.buffer(), "");
    assert_eq!(st.selection(), (1, 1));
}

#[test]
fn empty_table_never_panics_on_any_key() {
    for &key in &ALL_KEYS {
        let mut st = EditState::new(0, 0);
        assert_eq!(st.on_key(key, "some value"), Action::None);
        assert!(!st.is_editing());
        assert_eq!(st.selection(), (0, 0));
        assert_eq!(st.buffer(), "");
    }
    for &key in &ALL_KEYS {
        let mut st = EditState::new(5, 0);
        assert_eq!(st.on_key(key, "some value"), Action::None);
        assert_eq!(st.selection(), (0, 0));
    }
    for &key in &ALL_KEYS {
        let mut st = EditState::new(0, 5);
        assert_eq!(st.on_key(key, "some value"), Action::None);
        assert_eq!(st.selection(), (0, 0));
    }
}

#[test]
fn shrinking_dimensions_clamps_selection_and_exits_edit() {
    let mut st = EditState::new(5, 5);
    st.select(4, 4);
    st.on_key(Key::F2, "abc");
    st.set_dimensions(2, 2);
    assert_eq!(st.dimensions(), (2, 2));
    assert_eq!(st.selection(), (1, 1));
    assert!(!st.is_editing());
    assert_eq!(st.buffer(), "");
    // 缩小后再按键不 panic。
    assert_eq!(st.on_key(Key::Enter, "abc"), move_to(1, 1));
}

#[test]
fn shrinking_to_empty_resets_selection() {
    let mut st = EditState::new(5, 5);
    st.select(4, 4);
    st.set_dimensions(0, 0);
    assert_eq!(st.selection(), (0, 0));
    for &key in &ALL_KEYS {
        assert_eq!(st.on_key(key, "x"), Action::None);
    }
}

#[test]
fn click_away_commits_pending_edit() {
    // 点走即提交：双击进入编辑、打字后点另一格，输入不会丢。
    let mut st = EditState::new(5, 5);
    st.select(2, 2);
    st.on_key(Key::F2, "abc");
    st.on_key(Key::Char('X'), "abc");
    assert_eq!(
        st.select(0, 1),
        Action::Commit {
            row: 2,
            col: 2,
            value: "abcX".to_string(),
        }
    );
    assert!(!st.is_editing());
    assert_eq!(st.buffer(), "");
    assert_eq!(st.selection(), (0, 1));
}

#[test]
fn click_away_without_change_does_not_commit() {
    let mut st = EditState::new(5, 5);
    st.select(2, 2);
    st.on_key(Key::F2, "abc");
    assert_eq!(st.select(0, 1), Action::None);
    assert!(!st.is_editing());
    assert_eq!(st.buffer(), "");
    assert_eq!(st.selection(), (0, 1));
}

#[test]
fn click_without_edit_returns_no_commit() {
    let mut st = EditState::new(5, 5);
    assert_eq!(st.select(2, 2), Action::None);
    assert_eq!(st.selection(), (2, 2));
}

#[test]
fn unchanged_commit_only_moves() {
    let mut st = EditState::new(5, 5);
    st.select(1, 1);
    assert_eq!(st.on_key(Key::F2, "same"), Action::StartEdit);
    assert_eq!(st.on_key(Key::Enter, "same"), move_to(2, 1));
    assert!(!st.is_editing());
}

#[test]
fn erasing_all_text_commits_empty_value() {
    let mut st = EditState::new(5, 5);
    st.select(1, 1);
    st.on_key(Key::F2, "x");
    assert_eq!(st.on_key(Key::Backspace, "x"), Action::None);
    assert_eq!(st.buffer(), "");
    assert_eq!(st.on_key(Key::Enter, "x"), commit(1, 1, ""));
    assert_eq!(st.selection(), (2, 1));
}

#[test]
fn enter_tab_in_navigation_move() {
    let mut st = EditState::new(5, 5);
    st.select(1, 1);
    assert_eq!(st.on_key(Key::Enter, ""), move_to(2, 1));
    assert_eq!(st.on_key(Key::Tab, ""), move_to(2, 2));
    assert_eq!(st.on_key(Key::ShiftEnter, ""), move_to(1, 2));
    assert_eq!(st.on_key(Key::ShiftTab, ""), move_to(1, 1));
}
