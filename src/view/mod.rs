//! view：搜索 / 筛选 / 排序的纯逻辑（不含 egui）。归属 `dev-search`。
//!
//! 刻意与 UI 分离：这里只算"应该显示哪些行、哪些格命中"，不画任何东西。
//! 这样可以在没有窗口的机器上单测，也不会和 `dev-view` 抢 `src/ui/**`。
//!
//! 铁律（REQ-054）：筛选 / 排序 / 搜索只改变**看到的内容**，从不修改文件。
//!
//! # 给 UI 的接线说明
//!
//! * `Search` 的扫描是**分帧**的：`set_query` 只标脏，真正的扫描在
//!   [`Search::run`] / [`Search::advance`] 里按 `budget_rows` 推进。
//!   百万行不会在 `set_query` 里同步扫完（见 `search.rs` 的性能测试）。
//! * `visible_rows` 假设所有行都是数据行；表格有表头时请用
//!   [`visible_rows_from`] 传入 `header_row as usize`，否则表头会被筛选/排序。
//! * `visible_rows` 是纯函数，不缓存。UI 应在筛选 / 排序 / 文档变化时才重算，
//!   不要每帧调用（百万行一次全表扫描是百毫秒级）。
//! * 搜索 / 筛选 / 排序都**只读** `Doc`，不写文件，也不会让 `Doc` 产生任何修改。

// UI 接线前这些 API 只有测试在用；接线后即可删除。
#![allow(dead_code)]

mod filter;
mod search;
mod sort;

#[allow(unused_imports)]
pub use filter::{Cmp, Filter, Filters};
#[allow(unused_imports)]
pub use search::Search;
#[allow(unused_imports)]
pub use sort::{toggle_sort, Sort};

use std::cmp::Ordering;

use crate::core::Doc;

/// 把筛选与排序合成为"当前应该显示哪些行"的索引序列。
///
/// 返回的是 `Doc` 里的**原始行号**（0-based），已按 `sort` 排好序。
/// 本函数把第 0 行也当数据行；有表头时用 [`visible_rows_from`]。
///
/// 只做视图变换：不修改 `Doc`、不写文件、不改变 `row_count()`。
pub fn visible_rows(doc: &Doc, filters: &Filters, sort: Option<&Sort>) -> Vec<usize> {
    visible_rows_from(doc, filters, sort, 0)
}

/// 同 [`visible_rows`]，但跳过前 `first_data_row` 行（表头）。
///
/// `first_data_row` 一般就是 `header_row as usize`：表头不参与筛选与排序，
/// 由 UI 单独绘制。返回值只包含 `first_data_row..row_count()` 的行。
pub fn visible_rows_from(
    doc: &Doc,
    filters: &Filters,
    sort: Option<&Sort>,
    first_data_row: usize,
) -> Vec<usize> {
    let total = doc.row_count();
    let start = first_data_row.min(total);
    if start >= total {
        return Vec::new();
    }

    match sort {
        None => {
            let mut out = Vec::new();
            scan_matching(doc, start, total, filters, |row, _| out.push(row));
            out
        }
        Some(sort) => {
            let mut keyed: Vec<(usize, SortKey)> = Vec::new();
            scan_matching(doc, start, total, filters, |row, cells| {
                let cell = cells.get(sort.col).map(String::as_str).unwrap_or("");
                keyed.push((row, SortKey::of(cell)));
            });
            // 稳定排序：相等键保持原始行序。`desc` 只反转比较结果，
            // 不会把相等行倒过来。
            keyed.sort_by(|a, b| {
                let ord = a.1.cmp(&b.1);
                if sort.desc {
                    ord.reverse()
                } else {
                    ord
                }
            });
            keyed.into_iter().map(|(row, _)| row).collect()
        }
    }
}

/// 按块读 `page()`，对通过筛选的行回调 `f(doc_row, cells)`。
///
/// 这是"不把整表读进内存"的关键：每次最多读 [`PAGE_CHUNK_ROWS`] 行。
/// 如果 `page()` 暂时返回空（例如写回期间 `unmap()`），提前停止，返回部分结果；
/// 下一次重算会得到完整结果。
const PAGE_CHUNK_ROWS: usize = 4096;

fn scan_matching<F>(doc: &Doc, start: usize, total: usize, filters: &Filters, mut f: F)
where
    F: FnMut(usize, &[String]),
{
    let mut pos = start;
    while pos < total {
        let want = PAGE_CHUNK_ROWS.min(total - pos);
        let page = doc.page(pos, want);
        if page.is_empty() {
            break;
        }
        let got = page.len();
        for (i, cells) in page.iter().enumerate() {
            let row = pos + i;
            if row >= total {
                break;
            }
            if filters.row_matches(cells) {
                f(row, cells);
            }
        }
        pos += got;
        // page 短于请求：文档尾部，或数据暂不可用（unmap）。两种情况都不再循环。
        if got < want {
            break;
        }
    }
}

/// 排序键：数字按数值比，非数字按字典序；升序时数字整体排在文本之前。
///
/// 这条规则让 `9, 10, 100, abc` 升序恰好是 `9, 10, 100, abc`（REQ-053）。
#[derive(Debug)]
enum SortKey {
    Num(f64),
    Text(String),
}

impl SortKey {
    fn of(cell: &str) -> SortKey {
        match parse_number(cell) {
            Some(n) => SortKey::Num(n),
            None => SortKey::Text(cell.to_string()),
        }
    }

    fn cmp(&self, other: &SortKey) -> Ordering {
        match (self, other) {
            (SortKey::Num(a), SortKey::Num(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (SortKey::Num(_), SortKey::Text(_)) => Ordering::Less,
            (SortKey::Text(_), SortKey::Num(_)) => Ordering::Greater,
            (SortKey::Text(a), SortKey::Text(b)) => a.cmp(b),
        }
    }
}

/// 能解析成有限数字就返回；空串、`abc`、`NaN`、`inf` 都算文本。
pub(crate) fn parse_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() => Some(v),
        _ => None,
    }
}

/// 「数值或字典序」比较：两边都能解析成数字就按数值，否则按字典序。
pub(crate) fn compare_values(a: &str, b: &str) -> Ordering {
    match (parse_number(a), parse_number(b)) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        _ => a.cmp(b),
    }
}

/// 不区分大小写的子串判断。
///
/// 性能要点（百万行搜索）：
/// * ASCII 关键字走字节级 `eq_ignore_ascii_case`，**零分配**；
/// * CJK 等没有任何大小写变体的关键字直接 `contains`，**零分配**；
/// * 含非 ASCII 大小写字母（如 `café` / `CAFÉ`）才两边 `to_lowercase` 后比较。
///
/// 注意不能用 `needle == needle.to_lowercase()` 判断"无大小写"：`café`
/// 本身是小写，但它的 `É` 对手写 `CAFÉ` 要能匹配，所以必须检查每个字符
/// 是否有大小写变体（`é` 的 `to_uppercase()` 是 `É`）。
///
/// **明确限制**：只做 `to_lowercase` 折叠，不做全量 Unicode case folding，
/// 因此 `ß` 与 `SS` 不互认（`contains_ci("STRASSE", "straße") == false`）。
pub(crate) fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii() {
        hay.as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    } else if !needle.chars().any(has_case_variants) {
        hay.contains(needle)
    } else {
        hay.to_lowercase().contains(&needle.to_lowercase())
    }
}

/// 该字符是否有大小写变体；CJK / 数字 / 标点返回 `false`。
///
/// 用 iterator 比较而不是 `is_lowercase() || is_uppercase()`：后者漏掉
/// titlecase（如 `ǅ`），且不分配。`ß` 也会被识别为有变体（`to_uppercase()`
/// 是 `SS`，长度不同），从而走折叠路径；但折叠本身只是 `to_lowercase`，
/// 所以 `ß` 与 `SS` 不互认——这是刻意保留的已知限制。
fn has_case_variants(c: char) -> bool {
    !c.to_lowercase().eq(std::iter::once(c)) || !c.to_uppercase().eq(std::iter::once(c))
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// 临时目录；Drop 时整个删掉。
    pub struct Temp {
        dir: PathBuf,
    }

    impl Temp {
        pub fn new() -> Temp {
            let dir = std::env::temp_dir().join(format!(
                "csv-reader-view-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Temp { dir }
        }

        pub fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.dir.join(name);
            fs::write(&path, bytes).unwrap();
            path
        }

        pub fn write_text(&self, name: &str, text: &str) -> PathBuf {
            self.write(name, text.as_bytes())
        }

        /// 目录内路径（不创建文件），给需要流式写入的大文件测试用。
        pub fn join(&self, name: &str) -> PathBuf {
            self.dir.join(name)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    pub fn open(path: &Path) -> super::Doc {
        super::Doc::open(path).expect("测试文件应能打开")
    }

    /// 独立实现的 SHA-256（测试用，不引入依赖，也不许改 Cargo.toml）。
    pub fn sha256_hex(bytes: &[u8]) -> String {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];

        let mut msg = bytes.to_vec();
        let bit_len = (bytes.len() as u64).wrapping_mul(8);
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());

        for block in msg.chunks_exact(64) {
            let mut w = [0u32; 64];
            for (i, word) in block.chunks_exact(4).enumerate() {
                w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
                (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
            h[5] = h[5].wrapping_add(f);
            h[6] = h[6].wrapping_add(g);
            h[7] = h[7].wrapping_add(hh);
        }

        h.iter().map(|v| format!("{v:08x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::{open, sha256_hex, Temp};
    use super::*;

    fn numbers_csv(temp: &Temp) -> std::path::PathBuf {
        temp.write_text("numbers.csv", "值\n9\n10\n100\nabc\n")
    }

    #[test]
    fn contains_ci_folds_non_ascii_cased_letters() {
        // review-core 发现的缺陷：café 本身是小写，但仍要能匹配 CAFÉ。
        assert!(contains_ci("CAFÉ", "café"));
        assert!(contains_ci("café", "CAFÉ"));
        assert!(contains_ci("Café au lait", "café"));
        assert!(!contains_ci("cafe", "café"));
        // 无大小写变体的快路径不能因此坏掉。
        assert!(contains_ci("北京欢迎你", "北京"));
        assert!(contains_ci("ABC北京", "abc北京"));
        // 标题形字母（titlecase）也算有大小写变体。
        assert!(contains_ci("Ǆ", "ǅ") || contains_ci("ǆ", "ǅ"));
    }

    #[test]
    fn contains_ci_does_not_do_full_case_folding() {
        // 明确限制：只做 to_lowercase，不做 ß ↔ SS 的全量 case folding。
        assert!(!contains_ci("STRASSE", "straße"));
        assert!(!contains_ci("straße", "STRASSE"));
        // 但 ß 自身不变，周围字母的大小写仍能匹配。
        assert!(contains_ci("STRAßE", "straße"));
        assert!(contains_ci("straße", "STRAßE"));
    }

    #[test]
    fn sort_numeric_ascending_is_9_10_100_abc() {
        let temp = Temp::new();
        let doc = open(&numbers_csv(&temp));
        // 第 0 行是表头；数据行 1..=4。
        let rows = visible_rows_from(&doc, &Filters::new(), Some(&Sort::new(0)), 1);
        let values: Vec<String> = rows
            .iter()
            .map(|&r| doc.cell_raw(r, 0).unwrap_or_default())
            .collect();
        assert_eq!(values, vec!["9", "10", "100", "abc"]);
    }

    #[test]
    fn sort_numeric_descending_reverses() {
        let temp = Temp::new();
        let doc = open(&numbers_csv(&temp));
        let sort = Sort { col: 0, desc: true };
        let rows = visible_rows_from(&doc, &Filters::new(), Some(&sort), 1);
        let values: Vec<String> = rows
            .iter()
            .map(|&r| doc.cell_raw(r, 0).unwrap_or_default())
            .collect();
        assert_eq!(values, vec!["abc", "100", "10", "9"]);
    }

    #[test]
    fn sort_is_stable_for_equal_keys() {
        let temp = Temp::new();
        let path = temp.write_text("stable.csv", "k,v\nb,1\na,2\nb,3\na,4\n");
        let doc = open(&path);
        let rows = visible_rows_from(&doc, &Filters::new(), Some(&Sort::new(0)), 1);
        // 相等键（a、b 各两行）保持原始行序：a(2),a(4),b(1),b(3)
        assert_eq!(rows, vec![2, 4, 1, 3]);
    }

    #[test]
    fn header_row_is_not_sorted_or_filtered() {
        let temp = Temp::new();
        let path = temp.write_text("h.csv", "名称,数量\n甲,2\n乙,1\n");
        let doc = open(&path);
        let filters = {
            let mut f = Filters::new();
            f.set(0, Filter::Values(vec!["乙".into()]));
            f
        };
        let rows = visible_rows_from(&doc, &filters, Some(&Sort::new(1)), 1);
        assert_eq!(rows, vec![2]);
        // 表头行 0 永远不在返回序列里。
        assert!(!rows.contains(&0));
    }

    #[test]
    fn visible_rows_does_not_modify_file_sha256() {
        let temp = Temp::new();
        let path = temp.write_text(
            "s1.csv",
            "城市,数量,备注\n北京,9,甲\n上海,10,乙\n北京,100,丙\n广州,1,丁\n",
        );
        let before = sha256_hex(&std::fs::read(&path).unwrap());

        let doc = open(&path);
        let mut filters = Filters::new();
        filters.set(0, Filter::Values(vec!["北京".into()]));
        let sort = Sort::new(1);
        let rows = visible_rows(&doc, &filters, Some(&sort));
        // 北京两行（原行 1、3），按数量升序：9 在 100 前。
        assert_eq!(rows, vec![1, 3]);
        drop(doc);

        let after_bytes = std::fs::read(&path).unwrap();
        let after = sha256_hex(&after_bytes);
        assert_eq!(before, after, "筛选/排序后原文件字节必须完全不变");
        println!("REQ-054 sha256 before={before} after={after}");
    }

    #[test]
    fn filter_plus_sort_composes() {
        let temp = Temp::new();
        let path = temp.write_text("mix.csv", "城市,数量\n北京,9\n上海,10\n北京,100\n广州,1\n");
        let doc = open(&path);
        let mut filters = Filters::new();
        filters.set(0, Filter::Values(vec!["北京".into()]));
        let asc = visible_rows(&doc, &filters, Some(&Sort::new(1)));
        assert_eq!(asc, vec![1, 3]);
        let desc = visible_rows(&doc, &filters, Some(&Sort { col: 1, desc: true }));
        assert_eq!(desc, vec![3, 1]);
        // 清掉筛选后全部行回来。
        filters.clear_all();
        assert_eq!(visible_rows(&doc, &filters, None), vec![0, 1, 2, 3, 4]);
    }
}
