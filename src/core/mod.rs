//! core：唯一的数据访问层。
//!
//! 契约见 `docs/CONTRACT.md`。UI 与 CLI 只能通过 `Doc` 取数，不许自己读文件。
//!
//! 当前状态（lead 搭的骨架）：只实现了 CSV/TSV/TXT 的 mmap + 行偏移索引。
//! 归属 `dev-read`：xlsx/xls/ods、编码切换、分隔符切换、表头开关、只读阈值、脏数据容错。

use std::fs::File;
use std::path::{Path, PathBuf};

use memmap2::Mmap;

#[derive(Debug, Clone)]
pub enum OpenError {
    NotFound(String),
    PermissionDenied(String),
    Unsupported(String),
    Corrupt(String),
    Internal(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::NotFound(p) => write!(f, "找不到文件：{p}"),
            OpenError::PermissionDenied(p) => write!(f, "没有权限读取：{p}，请检查文件是否只读或被占用"),
            OpenError::Unsupported(ext) => write!(f, "暂不支持该格式：{ext}"),
            OpenError::Corrupt(m) => write!(f, "文件可能已损坏：{m}"),
            OpenError::Internal(m) => write!(f, "内部错误：{m}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SheetMeta {
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanState {
    Idle,
    Scanning { done: usize, total: usize },
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Enc {
    Utf8,
    Utf8Bom,
    Gbk,
}

impl Enc {
    pub fn name(self) -> &'static str {
        match self {
            Enc::Utf8 => "UTF-8",
            Enc::Utf8Bom => "UTF-8 BOM",
            Enc::Gbk => "GBK",
        }
    }
}

pub struct Doc {
    path: PathBuf,
    mmap: Option<Mmap>,
    offsets: Vec<u64>,
    enc: Enc,
    delim: char,
    ncols: usize,
    sheets: Vec<SheetMeta>,
    read_only: bool,
}

impl Doc {
    pub fn open(path: &Path) -> Result<Doc, OpenError> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        match ext.as_str() {
            "csv" | "tsv" | "txt" => Self::open_delimited(path, ext == "tsv"),
            // TODO(dev-read): xlsx / xls / ods —— 后台解析 + scan() 进度
            "xlsx" | "xls" | "ods" => Err(OpenError::Unsupported(format!(".{ext}（尚未实现）"))),
            other => Err(OpenError::Unsupported(format!(".{other}"))),
        }
    }

    fn open_delimited(path: &Path, force_tab: bool) -> Result<Doc, OpenError> {
        let f = File::open(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => OpenError::NotFound(path.display().to_string()),
            std::io::ErrorKind::PermissionDenied => {
                OpenError::PermissionDenied(path.display().to_string())
            }
            _ => OpenError::Internal(e.to_string()),
        })?;
        let mmap = unsafe { Mmap::map(&f) }.map_err(|e| OpenError::Internal(e.to_string()))?;
        let bytes: &[u8] = &mmap;

        if bytes.is_empty() {
            return Err(OpenError::Corrupt("文件为空".into()));
        }

        let enc = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            Enc::Utf8Bom
        } else {
            let head = &bytes[..bytes.len().min(1 << 16)];
            if std::str::from_utf8(head).is_ok() {
                Enc::Utf8
            } else {
                Enc::Gbk
            }
        };

        let delim = if force_tab { '\t' } else { detect_delimiter(bytes) };

        let mut offsets = Vec::with_capacity(bytes.len() / 48 + 16);
        offsets.push(0u64);
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'\n' && i + 1 < bytes.len() {
                offsets.push((i + 1) as u64);
            }
        }
        if let Some(&last) = offsets.last() {
            if (last as usize) >= bytes.len() {
                offsets.pop();
            }
        }

        let ncols = count_first_row_cols(bytes, delim);
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "未命名".into());

        Ok(Doc {
            path: path.to_path_buf(),
            mmap: Some(mmap),
            offsets,
            enc,
            delim,
            ncols,
            sheets: vec![SheetMeta { name }],
            // TODO(dev-read): 只读阈值 20 万行 / 50MB
            read_only: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn sheets(&self) -> &[SheetMeta] {
        &self.sheets
    }

    pub fn row_count(&self) -> usize {
        self.offsets.len()
    }

    pub fn col_count(&self) -> usize {
        self.ncols
    }

    pub fn encoding(&self) -> &str {
        self.enc.name()
    }

    pub fn delimiter(&self) -> Option<char> {
        Some(self.delim)
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    pub fn scan(&self) -> ScanState {
        ScanState::Idle
    }

    pub fn cancel_scan(&self) {}

    /// 唯一取数入口。UI/CLI 都不许绕过它。
    pub fn page(&self, start: usize, len: usize) -> Vec<Vec<String>> {
        let Some(mmap) = &self.mmap else { return Vec::new() };
        let total = self.offsets.len();
        if start >= total {
            return Vec::new();
        }
        let end = (start + len).min(total);
        (start..end)
            .map(|i| {
                let raw = self.raw_line(mmap, i);
                split_row(&self.decode(raw), self.delim)
            })
            .collect()
    }

    pub fn cell_raw(&self, row: usize, col: usize) -> Option<String> {
        self.page(row, 1).into_iter().next()?.get(col).cloned()
    }

    fn raw_line<'a>(&self, mmap: &'a Mmap, i: usize) -> &'a [u8] {
        let start = self.offsets[i] as usize;
        let end = self
            .offsets
            .get(i + 1)
            .map(|&v| v as usize)
            .unwrap_or(mmap.len());
        let mut s = &mmap[start..end];
        while let Some((&b'\n', rest)) = s.split_last() {
            s = rest;
        }
        while let Some((&b'\r', rest)) = s.split_last() {
            s = rest;
        }
        s
    }

    fn decode(&self, raw: &[u8]) -> String {
        let raw = match self.enc {
            Enc::Utf8Bom if raw.starts_with(&[0xEF, 0xBB, 0xBF]) => &raw[3..],
            _ => raw,
        };
        match self.enc {
            Enc::Gbk => {
                let (cow, _, _) = encoding_rs::GBK.decode(raw);
                cow.into_owned()
            }
            _ => String::from_utf8_lossy(raw).into_owned(),
        }
    }
}

pub fn detect_delimiter(bytes: &[u8]) -> char {
    let end = bytes.iter().position(|&b| b == b'\n').unwrap_or(bytes.len());
    let line = &bytes[..end];
    let mut best = (b',', 0usize);
    for d in [b',', b';', b'\t', b'|'] {
        let n = line.iter().filter(|&&b| b == d).count();
        if n > best.1 {
            best = (d, n);
        }
    }
    best.0 as char
}

fn count_first_row_cols(bytes: &[u8], delim: char) -> usize {
    let end = bytes.iter().position(|&b| b == b'\n').unwrap_or(bytes.len());
    let line = String::from_utf8_lossy(&bytes[..end]);
    split_row(&line, delim).len().min(64)
}

/// 极简 CSV 切分：处理双引号包裹与 `""` 转义。
/// TODO(dev-read): 字段内换行（当前按 `\n` 切行会把它们拆开，见 REQ-033）
pub fn split_row(s: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cur.push('"');
            }
            '"' => quoted = !quoted,
            c if c == delim && !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}
