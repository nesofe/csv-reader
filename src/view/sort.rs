//! 排序：点表头在「升序 / 降序 / 取消」三态间切换。
//!
//! 排序只排视图（由 [`crate::view::visible_rows`] 产出索引序列），不改文件。

/// 当前排序状态。`None`（没有 `Sort`）= 未排序，恢复原始行序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub col: usize,
    pub desc: bool,
}

impl Sort {
    /// 该列升序。
    pub fn new(col: usize) -> Self {
        Sort { col, desc: false }
    }

    /// 同一列切换方向，换列则从升序开始；第三种状态是取消（返回 `None`）。
    ///
    /// 与 REQ-053 的「点表头切换升序/降序/取消」一一对应。
    pub fn click(current: Option<Sort>, col: usize) -> Option<Sort> {
        match current {
            Some(s) if s.col == col => {
                if s.desc {
                    None
                } else {
                    Some(Sort { col, desc: true })
                }
            }
            _ => Some(Sort::new(col)),
        }
    }
}

/// [`Sort::click`] 的自由函数版本，方便 UI 直接接线。
pub fn toggle_sort(current: Option<Sort>, col: usize) -> Option<Sort> {
    Sort::click(current, col)
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{open, Temp};
    use super::*;
    use crate::view::{visible_rows_from, Filters};

    #[test]
    fn header_click_cycles_asc_desc_none() {
        let mut sort = None;
        sort = toggle_sort(sort, 2);
        assert_eq!(
            sort,
            Some(Sort {
                col: 2,
                desc: false
            }),
            "第一次点击升序"
        );
        sort = toggle_sort(sort, 2);
        assert_eq!(sort, Some(Sort { col: 2, desc: true }), "第二次点击降序");
        sort = toggle_sort(sort, 2);
        assert_eq!(sort, None, "第三次点击取消");
    }

    #[test]
    fn clicking_another_column_starts_ascending() {
        let current = Some(Sort { col: 0, desc: true });
        assert_eq!(toggle_sort(current, 1), Some(Sort::new(1)));
    }

    #[test]
    fn text_column_sorts_lexicographically() {
        let temp = Temp::new();
        let path = temp.write_text("t.csv", "v\nbanana\napple\ncherry\n");
        let doc = open(&path);
        let rows = visible_rows_from(&doc, &Filters::new(), Some(&Sort::new(0)), 1);
        let values: Vec<String> = rows
            .iter()
            .map(|&r| doc.cell_raw(r, 0).unwrap_or_default())
            .collect();
        assert_eq!(values, vec!["apple", "banana", "cherry"]);
    }
}
