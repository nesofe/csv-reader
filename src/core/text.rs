//! 文本扫描：分隔符识别、引号感知的记录边界、字段切分。
//!
//! 记录边界是 REQ-033 的关键：引号内的 `\n` / `\r` 不是记录边界。
//! `Doc` 的 `offsets` 存的是**记录**起点（按字节），不是物理行起点。

/// 一条记录的扫描结果。
pub struct RecordScan {
    /// 每条记录的起始字节偏移（含末尾空记录，最后一个换行后不再压入新记录）。
    pub offsets: Vec<u64>,
    /// 有效记录数：末尾空行已从行数里剔除，但 `offsets` 保留原值，
    /// 这样上一条记录仍能在正确的换行处截断。
    pub nrows: usize,
    /// 全文件最大字段数（列数）。
    pub max_fields: usize,
}

/// 单遍扫描记录起点，同时统计最大字段数。
///
/// 引号只在该字段开头（文件开头、分隔符之后）才进入引用状态，符合 CSV 语义；
/// 引用状态里连续两个 `"` 是转义。未闭合的引号一路吃到文件尾，不报错、不 panic。
/// `\r\n`、`\n`、单独的 `\r` 都算记录结束。
pub fn scan_records(bytes: &[u8], delim: u8) -> RecordScan {
    let mut offsets: Vec<u64> = Vec::new();
    if bytes.is_empty() {
        return RecordScan {
            offsets,
            nrows: 0,
            max_fields: 0,
        };
    }

    offsets.push(0);
    let mut max_fields = 1usize;
    let mut fields = 1usize;
    let mut at_field_start = true;
    let mut in_quotes = false;
    // UTF-8 BOM 不是字段内容；跳过它，第一格开头的引号才算引用。
    let mut i = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };

    while i < bytes.len() {
        let b = bytes[i];

        if in_quotes {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    // 双写引号转义，仍在引用内。
                    i += 2;
                    continue;
                }
                in_quotes = false;
                at_field_start = false;
                i += 1;
                continue;
            }
            // 引号内的一切（包括换行）都属于该字段。
            i += 1;
            continue;
        }

        match b {
            b'"' if at_field_start => {
                in_quotes = true;
                at_field_start = false;
                i += 1;
            }
            _ if b == delim => {
                fields += 1;
                at_field_start = true;
                i += 1;
            }
            b'\n' => {
                if fields > max_fields {
                    max_fields = fields;
                }
                fields = 1;
                at_field_start = true;
                i += 1;
                if i < bytes.len() {
                    offsets.push(i as u64);
                }
            }
            b'\r' => {
                if fields > max_fields {
                    max_fields = fields;
                }
                fields = 1;
                at_field_start = true;
                i += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                }
                if i < bytes.len() {
                    offsets.push(i as u64);
                }
            }
            _ => {
                at_field_start = false;
                i += 1;
            }
        }
    }

    if fields > max_fields {
        max_fields = fields;
    }

    // 末尾空行不显示成多余行（REQ-021）。只从尾部删，中间空行保留。
    let mut nrows = offsets.len();
    while nrows > 0 {
        let mut start = offsets[nrows - 1] as usize;
        if start == 0 && bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            start = 3;
        }
        let end = if nrows < offsets.len() {
            offsets[nrows] as usize
        } else {
            bytes.len()
        };
        let mut content_end = end;
        while content_end > start && matches!(bytes[content_end - 1], b'\n' | b'\r') {
            content_end -= 1;
        }
        if content_end > start {
            break;
        }
        nrows -= 1;
    }

    if nrows == 0 {
        max_fields = 0;
    }

    RecordScan {
        offsets,
        nrows,
        max_fields,
    }
}

/// 按 CSV 语义切分一条记录。
/// `"a,b"` → 一个字段；`""` → 转义成一个 `"`；引号内换行保留；引用外的引号按普通字符。
pub fn split_record(s: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut at_field_start = true;
    let mut in_quotes = false;
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == delim {
            out.push(std::mem::take(&mut cur));
            at_field_start = true;
        } else if c == '"' && at_field_start {
            in_quotes = true;
            at_field_start = false;
        } else {
            cur.push(c);
            at_field_start = false;
        }
    }

    out.push(cur);
    out
}

/// 统计前 `max_records` 条记录各自的字段数（引用内的分隔符不算）。
/// `include_partial` 表示 `bytes` 是完整文件，EOF 处的最后一条记录也要算。
pub fn field_counts(
    bytes: &[u8],
    delim: u8,
    max_records: usize,
    include_partial: bool,
) -> Vec<usize> {
    let mut counts = Vec::new();
    if bytes.is_empty() || max_records == 0 {
        return counts;
    }
    let mut i = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    let mut fields = 1usize;
    let mut at_field_start = true;
    let mut in_quotes = false;
    let mut record_bytes = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            record_bytes += 1;
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    record_bytes += 1;
                    i += 2;
                    continue;
                }
                in_quotes = false;
                at_field_start = false;
            }
            i += 1;
            continue;
        }

        match b {
            b'"' if at_field_start => {
                in_quotes = true;
                at_field_start = false;
                record_bytes += 1;
                i += 1;
            }
            _ if b == delim => {
                fields += 1;
                at_field_start = true;
                record_bytes += 1;
                i += 1;
            }
            b'\n' => {
                if record_bytes > 0 {
                    counts.push(fields);
                    if counts.len() >= max_records {
                        return counts;
                    }
                }
                fields = 1;
                at_field_start = true;
                record_bytes = 0;
                i += 1;
            }
            b'\r' => {
                if record_bytes > 0 {
                    counts.push(fields);
                    if counts.len() >= max_records {
                        return counts;
                    }
                }
                fields = 1;
                at_field_start = true;
                record_bytes = 0;
                i += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                }
            }
            _ => {
                at_field_start = false;
                record_bytes += 1;
                i += 1;
            }
        }
    }

    if include_partial && record_bytes > 0 && counts.len() < max_records {
        counts.push(fields);
    }
    counts
}

#[derive(Clone, Copy)]
struct Vote {
    mode: usize,
    mode_freq: usize,
    total_delims: usize,
    n: usize,
    presence: usize,
    all_single: bool,
}

fn vote_stats(counts: &[usize]) -> Vote {
    if counts.is_empty() {
        return Vote {
            mode: 0,
            mode_freq: 0,
            total_delims: 0,
            n: 0,
            presence: 0,
            all_single: true,
        };
    }
    let mut mode = 0usize;
    let mut mode_freq = 0usize;
    for &c in counts {
        let freq = counts.iter().filter(|&&x| x == c).count();
        // 频率相同取字段数更小的：把偶发出现的分隔符当成噪声。
        if freq > mode_freq || (freq == mode_freq && c < mode) {
            mode = c;
            mode_freq = freq;
        }
    }
    Vote {
        mode,
        mode_freq,
        total_delims: counts.iter().map(|&c| c.saturating_sub(1)).sum(),
        n: counts.len(),
        presence: counts.iter().filter(|&&c| c > 1).count(),
        all_single: counts.iter().all(|&c| c == 1),
    }
}

/// 识别 `,` `;` Tab `|`：比较前若干条记录的字段数一致性，而不是只看首行。
///
/// - 有候选能把记录稳定切成多列 → 选一致性最高、列数最多的；
/// - 都只能切出单列 → 按 `, ; Tab |` 顺序选一个不误切任何记录的（平票优先逗号）；
/// - 全都不干净 → 退回逗号。
pub fn detect_delimiter(bytes: &[u8]) -> char {
    const CANDS: [char; 4] = [',', ';', '\t', '|'];
    const SAMPLE: usize = 256 * 1024;
    const MAX_RECORDS: usize = 200;

    let end = bytes.len().min(SAMPLE);
    let sample = &bytes[..end];
    let full = end == bytes.len();

    let stats: Vec<Vote> = CANDS
        .iter()
        .map(|d| vote_stats(&field_counts(sample, *d as u8, MAX_RECORDS, full)))
        .collect();

    let mut best: Option<usize> = None;
    for (k, st) in stats.iter().enumerate() {
        // 偶尔出现的分隔符（如某格内容里带一个逗号）不算真分隔符；
        // 但多数记录都出现、只是列数不齐的（脏数据），仍认定为该分隔符。
        let real = st.mode > 1 || st.presence * 2 > st.n;
        if !real {
            continue;
        }
        let better = match best {
            None => true,
            Some(b) => {
                let cur = &stats[b];
                (st.mode_freq, st.mode, st.total_delims)
                    > (cur.mode_freq, cur.mode, cur.total_delims)
            }
        };
        if better {
            best = Some(k);
        }
    }
    if let Some(k) = best {
        return CANDS[k];
    }

    for (k, st) in stats.iter().enumerate() {
        if st.all_single {
            return CANDS[k];
        }
    }
    ','
}
