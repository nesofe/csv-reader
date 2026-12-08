//! 搜索：全表 / 仅当前列、区分大小写可选、分帧增量扫描。
//!
//! 百万行不能一次扫完：`set_query` 只标脏，扫描由 [`Search::run`] /
//! [`Search::advance`] 按行预算推进，UI 每帧最多花几毫秒。
//! `run` 是"一帧"（默认 [`DEFAULT_BUDGET_ROWS`] 行），`run_all` 是测试/CLI 用的
//! 阻塞便捷接口。
//!
//! 命中按 `(行, 列)` 升序，扫描天然就是这个顺序，不需要额外排序。

use std::path::PathBuf;

use crate::core::Doc;

use super::contains_ci;

/// `run()` 每帧默认扫描的行数。实测见 `search.rs` 的百万行测试。
pub const DEFAULT_BUDGET_ROWS: usize = 4096;

/// 文档身份：路径 + 行数 + 列数。任一变化都重启扫描。
///
/// 注意：编辑后行数、列数可能不变，所以 UI 改完单元格要调用
/// [`Search::invalidate`] 强制重扫；本模块不感知编辑。
#[derive(Debug, PartialEq, Eq)]
struct DocSig {
    path: PathBuf,
    rows: usize,
    cols: usize,
}

#[derive(Debug, Default)]
pub struct Search {
    query: String,
    case_sensitive: bool,
    /// `Some(col)` = 只在第 `col` 列里找；`None` = 全表。
    scope: Option<usize>,
    hits: Vec<(usize, usize)>,
    /// 当前命中在 `hits` 里的 0-based 下标（扫描刚开始时指向第 1 个）。
    current: usize,
    /// 下一条要扫描的行号。
    scan_row: usize,
    total_rows: usize,
    total_cols: usize,
    /// 不区分大小写时预折叠的查询串；区分大小写时为空。
    needle_lower: String,
    scanning: bool,
    dirty: bool,
    sig: Option<DocSig>,
}

impl Search {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// 改关键字。只标脏，不同步扫描——真正的扫描在 `run` / `advance` 里。
    pub fn set_query(&mut self, q: &str) {
        if self.query != q {
            self.query.clear();
            self.query.push_str(q);
            self.dirty = true;
        }
    }

    pub fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    pub fn set_case_sensitive(&mut self, on: bool) {
        if self.case_sensitive != on {
            self.case_sensitive = on;
            self.dirty = true;
        }
    }

    /// `None` = 全表；`Some(col)` = 仅当前列。
    pub fn scope(&self) -> Option<usize> {
        self.scope
    }

    pub fn set_scope_current_column_only(&mut self, col: Option<usize>) {
        if self.scope != col {
            self.scope = col;
            self.dirty = true;
        }
    }

    /// 让下次 `run` / `advance` 从头重扫。
    ///
    /// 用于：单元格被编辑、编码切换、sheet 切换等**行列数可能没变**但内容变了的场合。
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// 开始 / 继续扫描，并推进一帧（默认预算 [`DEFAULT_BUDGET_ROWS`] 行）。
    ///
    /// 返回当前已经找到的命中（扫描可能还没完成，见 [`Search::is_scanning`]）。
    pub fn run(&mut self, doc: &Doc) -> &[(usize, usize)] {
        self.sync(doc);
        self.advance(doc, DEFAULT_BUDGET_ROWS);
        &self.hits
    }

    /// 按行预算推进扫描。返回 `true` 表示**还没扫完**，UI 下一帧再来。
    ///
    /// 注意：签名比需求里多一个 `doc` 参数（`advance(&mut self, budget_rows)`）。
    /// 原因是 `Search` 不能持有 `Doc` 的引用（生命周期会传染给 UI 结构体），
    /// 而"每帧从 `Doc` 分块取数"是契约要求的唯一取数方式。
    pub fn advance(&mut self, doc: &Doc, budget_rows: usize) -> bool {
        self.sync(doc);
        if !self.scanning {
            return false;
        }

        let budget = budget_rows.max(1);
        let remain = self.total_rows.saturating_sub(self.scan_row);
        if remain == 0 {
            self.scanning = false;
            return false;
        }
        let want = budget.min(remain);
        let page = doc.page(self.scan_row, want);
        if page.is_empty() {
            // 数据暂不可用（例如写回期间的 unmap）。不把半截命中当完成：
            // 标脏，下次 run 从头再来。
            self.scanning = false;
            self.dirty = true;
            return false;
        }

        let start = self.scan_row;
        for (i, cells) in page.iter().enumerate() {
            let row = start + i;
            match self.scope {
                Some(col) => {
                    if let Some(cell) = cells.get(col) {
                        if self.cell_matches(cell) {
                            self.hits.push((row, col));
                        }
                    }
                }
                None => {
                    for (col, cell) in cells.iter().enumerate() {
                        if self.cell_matches(cell) {
                            self.hits.push((row, col));
                        }
                    }
                }
            }
        }

        let got = page.len();
        self.scan_row = start + got;
        if self.scan_row >= self.total_rows {
            self.scanning = false;
        } else if got < want {
            // 文档尾部之外的空页：同样当作数据暂不可用。
            self.scanning = false;
            self.dirty = true;
        }
        if !self.scanning {
            self.clamp_current();
        }
        self.scanning
    }

    /// 阻塞扫完。给测试 / CLI / 打开文件后一次性搜索用；**UI 每帧不要调**。
    pub fn run_all(&mut self, doc: &Doc) -> &[(usize, usize)] {
        self.run(doc);
        while self.advance(doc, DEFAULT_BUDGET_ROWS) {}
        &self.hits
    }

    pub fn hits(&self) -> &[(usize, usize)] {
        &self.hits
    }

    pub fn count(&self) -> usize {
        self.hits.len()
    }

    /// 当前是第几个命中，**1-based**（UI 直接显示「第 n / 共 m 个」）。
    /// 没有命中时返回 0。
    pub fn current_index(&self) -> usize {
        if self.hits.is_empty() {
            0
        } else {
            self.current.min(self.hits.len() - 1) + 1
        }
    }

    pub fn current(&self) -> Option<(usize, usize)> {
        self.hits
            .get(self.current.min(self.hits.len().saturating_sub(1)))
            .copied()
    }

    /// 下一个命中，循环回第一个。
    pub fn next(&mut self) {
        if !self.hits.is_empty() {
            self.current = (self.current + 1) % self.hits.len();
        }
    }

    /// 上一个命中，循环到最后一个。
    pub fn prev(&mut self) {
        if !self.hits.is_empty() {
            self.current = (self.current + self.hits.len() - 1) % self.hits.len();
        }
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning
    }

    /// 扫到第几行（进度用）。
    pub fn scanned_rows(&self) -> usize {
        self.scan_row
    }

    pub fn total_rows(&self) -> usize {
        self.total_rows
    }

    /// 关闭文件 / 清空搜索框时调用：清掉命中和状态，但保留关键字与开关。
    pub fn reset(&mut self) {
        self.hits.clear();
        self.current = 0;
        self.scan_row = 0;
        self.total_rows = 0;
        self.total_cols = 0;
        self.needle_lower.clear();
        self.scanning = false;
        self.dirty = true;
        self.sig = None;
    }

    fn cell_matches(&self, cell: &str) -> bool {
        if self.query.is_empty() {
            return false;
        }
        if self.case_sensitive {
            cell.contains(&self.query)
        } else {
            contains_ci(cell, &self.needle_lower)
        }
    }

    fn clamp_current(&mut self) {
        if self.hits.is_empty() {
            self.current = 0;
        } else if self.current >= self.hits.len() {
            self.current = self.hits.len() - 1;
        }
    }

    fn sync(&mut self, doc: &Doc) {
        let rows = doc.row_count();
        let cols = doc.col_count();
        let same_doc = self
            .sig
            .as_ref()
            .is_some_and(|s| s.path == doc.path() && s.rows == rows && s.cols == cols);
        if self.dirty || !same_doc {
            self.restart(doc);
        }
    }

    fn restart(&mut self, doc: &Doc) {
        self.hits.clear();
        self.current = 0;
        self.scan_row = 0;
        self.total_rows = doc.row_count();
        self.total_cols = doc.col_count();
        self.needle_lower = if self.case_sensitive {
            String::new()
        } else {
            self.query.to_lowercase()
        };
        let out_of_range_scope = self.scope.is_some_and(|col| col >= self.total_cols);
        self.scanning = !self.query.is_empty()
            && self.total_rows > 0
            && self.total_cols > 0
            && !out_of_range_scope;
        self.sig = Some(DocSig {
            path: doc.path().to_path_buf(),
            rows: self.total_rows,
            cols: self.total_cols,
        });
        self.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{open, Temp};
    use super::*;

    /// 128 行「北京」，对应 AC-20 的 1 / 128。
    fn beijing_csv(temp: &Temp) -> std::path::PathBuf {
        let mut text = String::from("城市,备注\n");
        for i in 0..128 {
            text.push_str(&format!("北京,第{i}条\n"));
        }
        temp.write_text("beijing.csv", &text)
    }

    #[test]
    fn count_128_and_next_wraps_back_to_first() {
        let temp = Temp::new();
        let doc = open(&beijing_csv(&temp));
        let mut search = Search::new();
        search.set_query("北京");
        search.run_all(&doc);
        assert_eq!(search.count(), 128);
        assert_eq!(search.current_index(), 1, "初始显示 1 / 128");
        assert_eq!(search.current(), Some((1, 0)));

        // 连续 127 次 next 到 128 / 128。
        for expect in 2..=128 {
            search.next();
            assert_eq!(search.current_index(), expect);
        }
        assert_eq!(search.current(), Some((128, 0)));

        // 再 next 回到 1 / 128。
        search.next();
        assert_eq!(search.current_index(), 1);
        // prev 从 1 循环到 128。
        search.prev();
        assert_eq!(search.current_index(), 128);
    }

    #[test]
    fn default_is_case_insensitive_and_switch_works() {
        let temp = Temp::new();
        let path = temp.write_text("c.csv", "h\nBeijing\nbeijing\nBEIJING\n上海\n");
        let doc = open(&path);

        let mut search = Search::new();
        search.set_query("beijing");
        search.run_all(&doc);
        assert_eq!(search.count(), 3, "默认不区分大小写");

        search.set_case_sensitive(true);
        // set_case_sensitive 只标脏；run 会重扫。
        search.run_all(&doc);
        assert_eq!(search.count(), 1, "区分大小写后只命中 beijing");
        assert_eq!(search.current(), Some((2, 0)));
    }

    #[test]
    fn non_ascii_case_insensitive_search_matches_accented_uppercase() {
        let temp = Temp::new();
        let path = temp.write_text("ci.csv", "h\ncafé\nCAFÉ\ncafe\n");
        let doc = open(&path);
        let mut search = Search::new();
        search.set_query("café");
        search.run_all(&doc);
        assert_eq!(search.count(), 2, "café 与 CAFÉ 都应命中");
        assert_eq!(search.hits(), &[(1, 0), (2, 0)]);
    }

    #[test]
    fn scope_current_column_only_reduces_hits_and_restricts_column() {
        let temp = Temp::new();
        let path = temp.write_text("c.csv", "城市,备注\n北京,北京\n上海,北京\n北京,无\n");
        let doc = open(&path);

        let mut search = Search::new();
        search.set_query("北京");
        search.run_all(&doc);
        let all = search.count();
        assert!(all >= 4);
        assert!(search.hits().iter().any(|&(_, c)| c == 1), "全表应跨列");

        search.set_scope_current_column_only(Some(0));
        search.run_all(&doc);
        assert!(search.count() < all, "仅当前列命中数应减少");
        assert!(
            search.hits().iter().all(|&(_, c)| c == 0),
            "命中必须全部落在第 0 列"
        );
        assert_eq!(search.count(), 2);

        search.set_scope_current_column_only(None);
        search.run_all(&doc);
        assert_eq!(search.count(), all);
    }

    #[test]
    fn out_of_range_scope_yields_no_hits_without_scanning() {
        let temp = Temp::new();
        let doc = open(&beijing_csv(&temp));
        let mut search = Search::new();
        search.set_query("北京");
        search.set_scope_current_column_only(Some(99));
        search.run_all(&doc);
        assert_eq!(search.count(), 0);
        assert!(!search.is_scanning());
    }

    #[test]
    fn advance_is_incremental_and_respects_budget() {
        let temp = Temp::new();
        let doc = open(&beijing_csv(&temp));
        let mut search = Search::new();
        search.set_query("北京");

        // 第一帧只扫 1 行（表头，不含关键字）：命中计数应逐步增长，而不是一次到 128。
        let still = search.advance(&doc, 1);
        assert!(still, "1 行预算下远没扫完");
        assert_eq!(search.count(), 0, "第 1 帧只扫到表头");
        assert_eq!(search.scanned_rows(), 1);

        let still = search.advance(&doc, 10);
        assert!(still);
        assert_eq!(search.count(), 10);
        assert_eq!(search.scanned_rows(), 11);

        // 扫完：返回 false。
        while search.advance(&doc, 64) {}
        assert!(!search.is_scanning());
        assert_eq!(search.count(), 128);
        assert_eq!(search.scanned_rows(), 129);
    }

    #[test]
    fn empty_query_has_no_hits_and_no_scan() {
        let temp = Temp::new();
        let doc = open(&beijing_csv(&temp));
        let mut search = Search::new();
        search.set_query("");
        search.run(&doc);
        assert_eq!(search.count(), 0);
        assert_eq!(search.current_index(), 0);
        assert!(!search.is_scanning());
    }

    #[test]
    fn changing_query_restarts_instead_of_appending() {
        let temp = Temp::new();
        let path = temp.write_text("c.csv", "h\n北京\n上海\n");
        let doc = open(&path);
        let mut search = Search::new();
        search.set_query("北京");
        search.run_all(&doc);
        assert_eq!(search.count(), 1);
        search.set_query("上海");
        search.run_all(&doc);
        assert_eq!(search.count(), 1, "换关键字必须清空旧命中");
        assert_eq!(search.current(), Some((2, 0)));
    }

    #[test]
    fn invalidate_forces_rescan_of_same_sized_doc() {
        let temp = Temp::new();
        let doc = open(&beijing_csv(&temp));
        let mut search = Search::new();
        search.set_query("北京");
        search.run_all(&doc);
        assert_eq!(search.count(), 128);
        search.invalidate();
        search.run_all(&doc);
        assert_eq!(search.count(), 128, "invalidate 后重扫不应重复累加");
    }

    /// 百万行分帧性能测试。默认忽略，手动跑：
    ///
    /// ```text
    /// cargo test --release -- --ignored perf_search_one_million_rows --nocapture
    /// ```
    ///
    /// 断言只保证「分帧真的分帧、命中数正确」；耗时只打印，不设阈值，
    /// 避免在慢机器 / debug 构建下变成 flaky 测试。
    #[test]
    #[ignore = "百万行性能测试，按需手动运行"]
    fn perf_search_one_million_rows() {
        use std::io::Write;
        use std::time::{Duration, Instant};

        const ROWS: usize = 1_000_000;
        const COLS: usize = 5;

        let temp = Temp::new();
        let path = temp.join("million.csv");
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
            writeln!(w, "id,name,city,category,note").unwrap();
            for i in 0..ROWS {
                let name = if i % 1000 == 0 {
                    "needle".to_string()
                } else {
                    format!("name{i}")
                };
                writeln!(
                    w,
                    "id{i},alpha-{}-{},城市{},备注文本{}",
                    i % 97,
                    name,
                    i % 50,
                    i % 13
                )
                .unwrap();
            }
            w.flush().unwrap();
        }

        let doc = open(&path);
        assert_eq!(doc.row_count(), ROWS + 1);
        assert_eq!(doc.col_count(), COLS);

        let mut search = Search::new();
        search.set_query("needle");

        let started = Instant::now();
        let mut frames = 0usize;
        let mut worst = Duration::ZERO;
        let mut frame_total = Duration::ZERO;
        loop {
            let t0 = Instant::now();
            let more = search.advance(&doc, DEFAULT_BUDGET_ROWS);
            let dt = t0.elapsed();
            frames += 1;
            frame_total += dt;
            worst = worst.max(dt);
            if !more {
                break;
            }
        }
        let elapsed = started.elapsed();

        assert!(!search.is_scanning());
        assert_eq!(search.count(), 1000, "每 1000 行一个 needle");
        assert_eq!(frames, (ROWS + 1).div_ceil(DEFAULT_BUDGET_ROWS));

        let avg = frame_total.as_secs_f64() * 1000.0 / frames as f64;
        eprintln!(
            "perf: 1,000,000 行 × 5 列, 预算 {DEFAULT_BUDGET_ROWS} 行/帧, {frames} 帧, \
             总耗时 {:.1} ms, 平均 {:.2} ms/帧, 最慢 {:.2} ms/帧, 命中 {}",
            elapsed.as_secs_f64() * 1000.0,
            avg,
            worst.as_secs_f64() * 1000.0,
            search.count()
        );
    }
}
