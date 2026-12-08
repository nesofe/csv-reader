//! 列筛选：勾选具体值 / 包含文本 / 数值或字典序比较。
//!
//! 筛选只决定"哪些行进入视图"，**从不删除行**（REQ-052 / REQ-054）。
//! 被筛掉的行仍在 `Doc` 里，`clear` 后行数立刻恢复。

use std::collections::BTreeMap;

use super::{compare_values, contains_ci};

/// 比较运算。数值两边都能解析时按数值，否则按字典序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    fn accepts(self, ord: std::cmp::Ordering) -> bool {
        use std::cmp::Ordering::*;
        match self {
            Cmp::Eq => ord == Equal,
            Cmp::Ne => ord != Equal,
            Cmp::Lt => ord == Less,
            Cmp::Le => ord != Greater,
            Cmp::Gt => ord == Greater,
            Cmp::Ge => ord != Less,
        }
    }
}

/// 单列筛选条件。
#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    /// 勾选具体值：单元格必须与其中之一**完全相等**（与界面上看到的文本一致）。
    Values(Vec<String>),
    /// 包含文本，不区分大小写（与搜索默认一致）。
    Contains(String),
    /// 与操作数做数值或字典序比较。
    Compare(Cmp, String),
}

impl Filter {
    pub fn matches(&self, cell: &str) -> bool {
        match self {
            Filter::Values(values) => values.iter().any(|v| v == cell),
            Filter::Contains(needle) => contains_ci(cell, needle),
            Filter::Compare(cmp, operand) => cmp.accepts(compare_values(cell, operand)),
        }
    }
}

/// 列号 → 筛选条件。空 = 未筛选。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filters {
    map: BTreeMap<usize, Filter>,
}

impl Filters {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, col: usize, f: Filter) {
        self.map.insert(col, f);
    }

    /// 清除某一列的筛选（行数随之恢复）。
    pub fn clear(&mut self, col: usize) {
        self.map.remove(&col);
    }

    pub fn clear_all(&mut self) {
        self.map.clear();
    }

    pub fn is_active(&self) -> bool {
        !self.map.is_empty()
    }

    /// 该列是否有筛选（表头筛选图标激活态用）。
    pub fn is_active_for(&self, col: usize) -> bool {
        self.map.contains_key(&col)
    }

    pub fn get(&self, col: usize) -> Option<&Filter> {
        self.map.get(&col)
    }

    /// 按列号升序遍历。
    pub fn iter(&self) -> impl Iterator<Item = (&usize, &Filter)> {
        self.map.iter()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 一行是否通过全部筛选（多列取交集）。
    ///
    /// 行比筛选项短时，缺失的格按空串处理（与 `page()` 的显示语义一致）。
    pub fn row_matches(&self, row: &[String]) -> bool {
        self.map.iter().all(|(&col, filter)| {
            let cell = row.get(col).map(String::as_str).unwrap_or("");
            filter.matches(cell)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{open, Temp};
    use super::*;
    use crate::view::{visible_rows, visible_rows_from};

    fn data_csv(temp: &Temp) -> std::path::PathBuf {
        temp.write_text("data.csv", "值,备注\n9,甲\n10,乙\n100,丙\nabc,丁\n,戊\n")
    }

    #[test]
    fn values_filter_reduces_visible_rows_but_not_doc_rows() {
        let temp = Temp::new();
        let path = temp.write_text("v.csv", "值\n甲\n乙\n甲\n丙\n乙\n");
        let doc = open(&path);
        let before = doc.row_count();
        assert_eq!(before, 6); // 表头 + 5 数据行

        let mut filters = Filters::new();
        filters.set(0, Filter::Values(vec!["甲".into(), "丙".into()]));
        assert!(filters.is_active());
        assert!(filters.is_active_for(0));
        assert!(!filters.is_active_for(1));

        let rows = visible_rows_from(&doc, &filters, None, 1);
        assert_eq!(rows, vec![1, 3, 4], "甲、甲、丙");
        // 被筛掉的行没有删除：Doc 的行数不变。
        assert_eq!(doc.row_count(), before);

        filters.clear(0);
        assert!(!filters.is_active());
        let rows = visible_rows_from(&doc, &filters, None, 1);
        assert_eq!(rows.len(), 5, "清除后行数恢复原值");
        assert_eq!(doc.row_count(), before);
    }

    #[test]
    fn contains_is_case_insensitive() {
        let temp = Temp::new();
        let path = temp.write_text("c.csv", "v\nBeijing\nbeijing\n上海\nBEIJING\n");
        let doc = open(&path);
        let mut filters = Filters::new();
        filters.set(0, Filter::Contains("beijing".into()));
        assert_eq!(visible_rows_from(&doc, &filters, None, 1), vec![1, 2, 4]);
    }

    #[test]
    fn contains_non_ascii_case_insensitive() {
        let temp = Temp::new();
        let path = temp.write_text("ci.csv", "v\ncafé\nCAFÉ\ncafe\n");
        let doc = open(&path);
        let mut filters = Filters::new();
        filters.set(0, Filter::Contains("café".into()));
        assert_eq!(visible_rows_from(&doc, &filters, None, 1), vec![1, 2]);
    }

    #[test]
    fn compare_uses_numeric_when_both_sides_are_numbers() {
        let temp = Temp::new();
        let doc = open(&data_csv(&temp));
        let mut filters = Filters::new();
        filters.set(0, Filter::Compare(Cmp::Gt, "9".into()));
        // 10、100 数值大于 9；"abc" 与 "9" 走字典序，"abc" > "9" 也算匹配。
        // 空串与 "9" 字典序更小，不匹配。
        assert_eq!(visible_rows_from(&doc, &filters, None, 1), vec![2, 3, 4]);
    }

    #[test]
    fn compare_eq_matches_numeric_equivalents() {
        let temp = Temp::new();
        let path = temp.write_text("n.csv", "v\n9\n9.0\n10\n");
        let doc = open(&path);
        let mut filters = Filters::new();
        filters.set(0, Filter::Compare(Cmp::Eq, "9".into()));
        assert_eq!(visible_rows_from(&doc, &filters, None, 1), vec![1, 2]);
    }

    #[test]
    fn multiple_filters_are_intersection() {
        let temp = Temp::new();
        let path = temp.write_text("m.csv", "城市,数量\n北京,9\n上海,10\n北京,100\n");
        let doc = open(&path);
        let mut filters = Filters::new();
        filters.set(0, Filter::Values(vec!["北京".into()]));
        filters.set(1, Filter::Compare(Cmp::Ge, "100".into()));
        assert_eq!(visible_rows_from(&doc, &filters, None, 1), vec![3]);
        assert_eq!(filters.len(), 2);

        filters.clear_all();
        assert!(!filters.is_active());
        assert_eq!(visible_rows(&doc, &filters, None), vec![0, 1, 2, 3]);
    }

    #[test]
    fn empty_values_list_filters_everything_out() {
        let temp = Temp::new();
        let doc = open(&data_csv(&temp));
        let mut filters = Filters::new();
        filters.set(0, Filter::Values(Vec::new()));
        assert!(visible_rows_from(&doc, &filters, None, 1).is_empty());
    }
}
