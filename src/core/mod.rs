//! core：唯一的数据访问层。
//!
//! 契约见 `docs/CONTRACT.md`。UI 与 CLI 只能通过 `Doc` 取数，不许自己读文件。
//!
//! 格式：
//! * csv / tsv / txt：mmap + 单遍记录扫描（`offsets` 是**记录**起点，不是物理行）；
//! * xlsx / xls / ods：calamine 后台线程解析，`scan()` 报进度、`cancel_scan()` 取消。
//!
//! 引号语义（REQ-033）：引号内允许分隔符与换行，`""` 转义成 `"`。

use std::borrow::Cow;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use memmap2::Mmap;

mod encode;
mod text;
mod workbook;

pub use encode::Enc;

#[derive(Debug, Clone, PartialEq, Eq)]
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
            OpenError::PermissionDenied(p) => {
                write!(f, "没有权限读取：{p}，请检查文件是否只读或被占用")
            }
            OpenError::Unsupported(ext) => write!(f, "暂不支持该格式：{ext}"),
            OpenError::Corrupt(m) => write!(f, "文件可能已损坏：{m}"),
            OpenError::Internal(m) => write!(f, "内部错误：{m}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// 操作类错误（切 sheet / 切编码 / 切分隔符）。文案直接给 UI 用。
#[derive(Debug, Clone)]
pub enum CoreError {
    BadAddress(String),
    Unsupported(String),
    Internal(String),
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CoreError::BadAddress(m) => write!(f, "{m}"),
            CoreError::Unsupported(m) => write!(f, "{m}"),
            CoreError::Internal(m) => write!(f, "内部错误：{m}"),
        }
    }
}

impl std::error::Error for CoreError {}

#[derive(Debug, Clone)]
pub struct SheetMeta {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanState {
    Idle,
    Scanning {
        done: usize,
        total: usize,
    },
    Cancelled,
    /// 后台解析失败。错误的主路径是这里，`scan_error()` 只是便捷访问器。
    Failed(OpenError),
}

enum TextSource {
    /// 直接用 mmap 里的原始字节（UTF-8 / GBK / Latin-1）。
    Mapped,
    /// UTF-16 在打开时整体转成 UTF-8 字节，记录偏移指向这块内存。
    Owned(Vec<u8>),
}

pub struct Doc {
    path: PathBuf,
    map: Option<Mmap>,
    text: TextSource,
    offsets: Vec<u64>,
    nrows: usize,
    enc: Enc,
    delim: char,
    ncols: usize,
    sheets: Vec<SheetMeta>,
    read_only: bool,
    file_size: u64,
    workbook: Option<Arc<workbook::WbShared>>,
    active_sheet: usize,
}

impl Doc {
    pub fn open(path: &Path) -> Result<Doc, OpenError> {
        let ext = effective_extension(path);

        match ext.as_str() {
            "csv" | "tsv" | "txt" => Self::open_delimited(path, ext == "tsv"),
            "xlsx" | "xls" | "ods" => Self::open_workbook(path, ext),
            other => Err(OpenError::Unsupported(if other.is_empty() {
                "（无扩展名）".into()
            } else {
                format!(".{other}")
            })),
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
        let meta = f
            .metadata()
            .map_err(|e| OpenError::Internal(format!("读取文件信息失败：{e}")))?;
        if !meta.is_file() {
            return Err(OpenError::NotFound(format!(
                "{}（这不是一个普通文件，可能是目录或设备）",
                path.display()
            )));
        }
        let file_size = meta.len();
        if file_size == 0 {
            return Err(OpenError::Corrupt("文件为空，没有任何内容可显示".into()));
        }
        let mmap = unsafe { Mmap::map(&f) }
            .map_err(|e| OpenError::Internal(format!("无法映射文件：{e}")))?;

        let enc = encode::detect(&mmap);
        let text = if enc.is_utf16() {
            TextSource::Owned(encode::decode_utf16_to_utf8(enc, &mmap))
        } else {
            TextSource::Mapped
        };
        let (delim, scan) = {
            let bytes: &[u8] = match &text {
                TextSource::Mapped => &mmap[..],
                TextSource::Owned(v) => v.as_slice(),
            };
            let delim = if force_tab {
                '\t'
            } else {
                text::detect_delimiter(bytes)
            };
            let scan = text::scan_records(bytes, delim as u8);
            (delim, scan)
        };

        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "未命名".into());
        let read_only =
            scan.nrows > workbook::READ_ONLY_ROWS || file_size > workbook::READ_ONLY_BYTES;

        Ok(Doc {
            path: path.to_path_buf(),
            map: Some(mmap),
            text,
            offsets: scan.offsets,
            nrows: scan.nrows,
            enc,
            delim,
            ncols: scan.max_fields,
            sheets: vec![SheetMeta { name }],
            read_only,
            file_size,
            workbook: None,
            active_sheet: 0,
        })
    }

    fn open_workbook(path: &Path, ext: String) -> Result<Doc, OpenError> {
        let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => OpenError::NotFound(path.display().to_string()),
            std::io::ErrorKind::PermissionDenied => {
                OpenError::PermissionDenied(path.display().to_string())
            }
            _ => OpenError::Internal(e.to_string()),
        })?;
        if !meta.is_file() {
            return Err(OpenError::NotFound(format!(
                "{}（这不是一个普通文件，可能是目录或设备）",
                path.display()
            )));
        }
        if meta.len() == 0 {
            return Err(OpenError::Corrupt("文件为空，没有任何内容可显示".into()));
        }
        workbook::has_valid_magic(path, &ext).map_err(OpenError::Corrupt)?;

        let read_only =
            matches!(ext.as_str(), "xls" | "ods") || meta.len() > workbook::READ_ONLY_BYTES;
        let shared = Arc::new(workbook::WbShared {
            cancel: std::sync::atomic::AtomicBool::new(false),
            sheet_metas: std::sync::OnceLock::new(),
            data: Mutex::new(workbook::WbData {
                scanning: true,
                read_only,
                ..Default::default()
            }),
        });

        workbook::spawn(path.to_path_buf(), ext, meta.len(), Arc::clone(&shared));

        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "未命名".into());

        Ok(Doc {
            path: path.to_path_buf(),
            map: None,
            text: TextSource::Mapped,
            offsets: Vec::new(),
            nrows: 0,
            enc: Enc::Utf8,
            delim: ',',
            ncols: 0,
            // 后台线程拿到 sheet 名后会通过 `sheet_names()` / `sync_sheets()` 可见。
            sheets: vec![SheetMeta { name }],
            read_only,
            file_size: meta.len(),
            workbook: Some(shared),
            active_sheet: 0,
        })
    }

    fn text_bytes(&self) -> &[u8] {
        match &self.text {
            TextSource::Mapped => self.map.as_ref().map(|m| &m[..]).unwrap_or(&[]),
            TextSource::Owned(v) => v.as_slice(),
        }
    }

    /// 编码或分隔符变化后重建文本视图、记录偏移与列数。
    fn reflow(&mut self) {
        if self.enc.is_utf16() {
            if let Some(map) = &self.map {
                let owned = encode::decode_utf16_to_utf8(self.enc, &map[..]);
                self.text = TextSource::Owned(owned);
            }
        } else {
            self.text = TextSource::Mapped;
        }

        let scan = text::scan_records(self.text_bytes(), self.delim as u8);
        self.offsets = scan.offsets;
        self.nrows = scan.nrows;
        self.ncols = scan.max_fields;
        self.read_only =
            self.nrows > workbook::READ_ONLY_ROWS || self.file_size > workbook::READ_ONLY_BYTES;
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    pub fn is_workbook(&self) -> bool {
        self.workbook.is_some()
    }

    pub fn sheets(&self) -> &[SheetMeta] {
        if let Some(wb) = &self.workbook {
            if let Some(metas) = wb.sheet_metas.get() {
                return metas.as_slice();
            }
        }
        &self.sheets
    }

    /// 后台线程拿到的真实 sheet 名。xlsx/xls/ods 在 `scan()` 结束后调用；
    /// 文本文件返回文件名。
    pub fn sheet_names(&self) -> Vec<String> {
        if let Some(wb) = &self.workbook {
            return workbook::lock(wb).names.clone();
        }
        self.sheets.iter().map(|s| s.name.clone()).collect()
    }

    /// 把后台线程拿到的 sheet 名同步进 `sheets()`；UI 在进度结束那一帧调一次即可。
    pub fn sync_sheets(&mut self) {
        if let Some(wb) = &self.workbook {
            let names = workbook::lock(wb).names.clone();
            if !names.is_empty() {
                self.sheets = names.into_iter().map(|name| SheetMeta { name }).collect();
            }
        }
    }

    pub fn active_sheet(&self) -> usize {
        self.active_sheet
    }

    pub fn select_sheet(&mut self, i: usize) -> Result<(), CoreError> {
        if let Some(wb) = &self.workbook {
            let n = workbook::sheet_count(wb);
            let n = if n == 0 { self.sheets.len().max(1) } else { n };
            if i >= n {
                return Err(CoreError::BadAddress(format!(
                    "工作表序号 {} 越界（共 {} 个）",
                    i + 1,
                    n
                )));
            }
            self.active_sheet = i;
            self.sync_sheets();
            Ok(())
        } else if i == 0 {
            Ok(())
        } else {
            Err(CoreError::BadAddress(format!(
                "文本文件只有一张表，工作表序号 {} 越界",
                i + 1
            )))
        }
    }

    pub fn row_count(&self) -> usize {
        if let Some(wb) = &self.workbook {
            return workbook::row_count(wb, self.active_sheet);
        }
        self.nrows
    }

    pub fn col_count(&self) -> usize {
        if let Some(wb) = &self.workbook {
            return workbook::col_count(wb, self.active_sheet);
        }
        self.ncols
    }

    pub fn encoding(&self) -> &str {
        if self.workbook.is_some() {
            return "—";
        }
        self.enc.name()
    }

    pub fn encoding_kind(&self) -> Enc {
        self.enc
    }

    /// 手动切换编码（REQ-031）：立即重扫并重绘，不用重新打开文件。
    pub fn set_encoding(&mut self, enc: Enc) -> Result<(), CoreError> {
        if self.workbook.is_some() {
            return Err(CoreError::Unsupported(
                "Excel 工作簿的编码由文件格式决定，不能手动切换".into(),
            ));
        }
        if self.map.is_none() {
            // UTF-16 文档 unmap 后 text 只有解码后的副本，没有原始字节可重解；
            // 任何编码切换都必须先 remap()，否则会把行数清空。
            return Err(CoreError::Internal(
                "文件当前未映射，请先 remap() 再切换编码".into(),
            ));
        }
        self.enc = enc;
        self.reflow();
        Ok(())
    }

    /// 按显示名切换编码，方便 CLI / 配置回读。
    pub fn set_encoding_name(&mut self, name: &str) -> Result<(), CoreError> {
        let enc = Enc::from_name(name)
            .ok_or_else(|| CoreError::Unsupported(format!("不认识的编码名：{name}")))?;
        self.set_encoding(enc)
    }

    pub fn delimiter(&self) -> Option<char> {
        if self.workbook.is_some() {
            return None;
        }
        Some(self.delim)
    }

    /// 手动切换分隔符（REQ-032）：立即重扫并重绘。
    /// 只接受单字节 ASCII；记录边界会随引号判定一起重建。
    pub fn set_delimiter(&mut self, delim: char) -> Result<(), CoreError> {
        if self.workbook.is_some() {
            return Err(CoreError::Unsupported("Excel 工作簿没有分隔符概念".into()));
        }
        if self.map.is_none() && !self.enc.is_utf16() {
            return Err(CoreError::Internal(
                "文件当前未映射，请先 remap() 再切换分隔符".into(),
            ));
        }
        if !delim.is_ascii() || matches!(delim, '\r' | '\n' | '\0') {
            return Err(CoreError::Unsupported(
                "分隔符必须是单个 ASCII 字符（例如 , ; Tab |）".into(),
            ));
        }
        self.delim = delim;
        self.reflow();
        Ok(())
    }

    /// 释放 mmap（Windows 上必须，否则 rename 覆盖原文件会失败）。
    ///
    /// 普通编码（UTF-8/GBK/Latin-1）会把当前字节复制到堆上，`page()` 在
    /// unmap 后仍可读；只读大文件不复制，以省内存。offsets / nrows / ncols
    /// 全部保留，不会重新解析。
    pub fn unmap(&mut self) {
        if self.workbook.is_some() {
            return;
        }
        if self.map.is_none() {
            return;
        }
        if self.enc.is_utf16() {
            // UTF-16 的 text 本来就是解码后的堆内存，直接丢 mmap。
            self.map = None;
            return;
        }
        if self.read_only {
            // 只读文件没有写回路径，不必为它复制一份可能很大的数据。
            self.map = None;
            return;
        }
        if let Some(map) = self.map.take() {
            self.text = TextSource::Owned(map.to_vec());
        }
    }

    /// 重新映射原文件，不重新解析（xlsx 不二次解析；CSV 只有检测到文件
    /// 字节确实变了才重扫 offsets，避免保存后显示旧数据）。
    pub fn remap(&mut self) {
        let _ = self.try_remap();
    }

    /// 带错误返回的 remap，供 save 路径报告「重新打开失败」。
    pub fn try_remap(&mut self) -> Result<(), OpenError> {
        if self.workbook.is_some() || self.map.is_some() {
            return Ok(());
        }
        let f = File::open(&self.path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => OpenError::NotFound(self.path.display().to_string()),
            std::io::ErrorKind::PermissionDenied => {
                OpenError::PermissionDenied(self.path.display().to_string())
            }
            _ => OpenError::Internal(e.to_string()),
        })?;
        let mmap = unsafe { Mmap::map(&f) }.map_err(|e| OpenError::Internal(e.to_string()))?;
        let new_size = mmap.len() as u64;

        if self.enc.is_utf16() {
            let new_text = encode::decode_utf16_to_utf8(self.enc, &mmap);
            let changed = !matches!(&self.text, TextSource::Owned(old) if old == &new_text);
            self.text = TextSource::Owned(new_text);
            self.map = Some(mmap);
            self.file_size = new_size;
            if changed {
                self.rescan();
            }
        } else {
            let changed =
                !matches!(&self.text, TextSource::Owned(old) if old.as_slice() == &mmap[..]);
            self.text = TextSource::Mapped;
            self.map = Some(mmap);
            self.file_size = new_size;
            if changed {
                self.rescan();
            }
        }
        Ok(())
    }

    fn rescan(&mut self) {
        let scan = text::scan_records(self.text_bytes(), self.delim as u8);
        self.offsets = scan.offsets;
        self.nrows = scan.nrows;
        self.ncols = scan.max_fields;
        self.read_only =
            self.nrows > workbook::READ_ONLY_ROWS || self.file_size > workbook::READ_ONLY_BYTES;
    }

    pub fn read_only(&self) -> bool {
        if let Some(wb) = &self.workbook {
            return workbook::lock(wb).read_only;
        }
        self.read_only
    }

    pub fn scan(&self) -> ScanState {
        if let Some(wb) = &self.workbook {
            let d = workbook::lock(wb);
            if let Some(err) = &d.error {
                return ScanState::Failed(err.clone());
            }
            if d.cancelled {
                return ScanState::Cancelled;
            }
            if d.scanning {
                return ScanState::Scanning {
                    done: d.done,
                    total: d.total.max(1),
                };
            }
        }
        ScanState::Idle
    }

    pub fn cancel_scan(&self) {
        if let Some(wb) = &self.workbook {
            wb.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// 后台解析失败时的中文原因（REQ-024）。主路径是 `scan() == Failed`；
    /// 这里只是给 UI 拼提示文案用的便捷访问器。
    pub fn scan_error(&self) -> Option<String> {
        match self.scan() {
            ScanState::Failed(e) => Some(e.to_string()),
            _ => None,
        }
    }

    /// 整表常驻内存等非阻塞软警告（例如 20 万行 xlsx）。
    pub fn scan_warning(&self) -> Option<String> {
        self.workbook
            .as_ref()
            .and_then(|wb| workbook::lock(wb).warning.clone())
    }

    pub fn is_ready(&self) -> bool {
        !matches!(self.scan(), ScanState::Scanning { .. })
    }

    /// CLI 用：阻塞到后台解析结束。失败返回 Err，不允许把「空表」当成功。
    /// 带超时兜底，后台线程若异常卡死不会让 CLI 永久挂起。
    pub fn wait_ready(&self) -> Result<(), OpenError> {
        let start = std::time::Instant::now();
        loop {
            match self.scan() {
                ScanState::Idle => return Ok(()),
                ScanState::Failed(err) => return Err(err),
                ScanState::Cancelled => {
                    return Err(OpenError::Internal("解析已取消，没有可显示的数据".into()))
                }
                ScanState::Scanning { .. } => {
                    if start.elapsed() > std::time::Duration::from_secs(120) {
                        self.cancel_scan();
                        if let Some(wb) = &self.workbook {
                            let mut d = workbook::lock(wb);
                            d.error = Some(OpenError::Internal(
                                "解析超时（超过 120 秒），后台线程可能已异常退出".into(),
                            ));
                            d.scanning = false;
                        }
                        return Err(OpenError::Internal(
                            "解析超时（超过 120 秒），后台线程可能已异常退出".into(),
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        }
    }

    /// 唯一取数入口。UI/CLI 都不许绕过它。
    pub fn page(&self, start: usize, len: usize) -> Vec<Vec<String>> {
        if let Some(wb) = &self.workbook {
            return workbook::page(wb, self.active_sheet, start, len);
        }

        if matches!(self.text, TextSource::Mapped) && self.map.is_none() {
            // unmap() 后、remap() 前不提供数据；offsets 仍保留，行数不变。
            return Vec::new();
        }
        let bytes = self.text_bytes();
        let total = self.nrows;
        if start >= total {
            return Vec::new();
        }
        let end = start.saturating_add(len).min(total);
        (start..end)
            .map(|i| {
                let raw = self.record_str(bytes, i);
                text::split_record(&raw, self.delim)
            })
            .collect()
    }

    pub fn cell_raw(&self, row: usize, col: usize) -> Option<String> {
        if let Some(wb) = &self.workbook {
            return workbook::cell_raw(wb, self.active_sheet, row, col);
        }

        if matches!(self.text, TextSource::Mapped) && self.map.is_none() {
            return None;
        }
        let bytes = self.text_bytes();
        if row >= self.nrows {
            return None;
        }
        let raw = self.record_str(bytes, row);
        text::split_record(&raw, self.delim).into_iter().nth(col)
    }

    fn record_str<'a>(&'a self, bytes: &'a [u8], i: usize) -> Cow<'a, str> {
        let start = self.offsets[i] as usize;
        let end = self
            .offsets
            .get(i + 1)
            .map(|&v| v as usize)
            .unwrap_or(bytes.len());
        let mut s = &bytes[start.min(bytes.len())..end.min(bytes.len())];
        // 只去掉一条记录自己的行结束符（CRLF / LF / CR）。
        if s.ends_with(b"\r\n") {
            s = &s[..s.len() - 2];
        } else if s.ends_with(b"\n") || s.ends_with(b"\r") {
            s = &s[..s.len() - 1];
        }
        if i == 0 && s.starts_with(&[0xEF, 0xBB, 0xBF]) {
            s = &s[3..];
        }
        encode::decode_record(self.enc, s)
    }
}

impl Drop for Doc {
    fn drop(&mut self) {
        if let Some(wb) = &self.workbook {
            wb.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// 兼容旧接口：从一段字节里猜分隔符（多记录投票）。
pub fn detect_delimiter(bytes: &[u8]) -> char {
    text::detect_delimiter(bytes)
}

/// 兼容旧接口：切分一行。现在按 REQ-033 的引号语义处理字段内换行。
pub fn split_row(s: &str, delim: char) -> Vec<String> {
    text::split_record(s, delim)
}

/// 去掉 `.bak-YYYYMMDD-HHMMSS` 再取扩展名（REQ-063：备份必须能打开）。
fn effective_extension(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let base = strip_backup_suffix(name).unwrap_or(name);
    Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn strip_backup_suffix(name: &str) -> Option<&str> {
    let idx = name.rfind(".bak-")?;
    let ts = &name[idx + 5..];
    let bytes = ts.as_bytes();
    if bytes.len() == 15
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[8] == b'-'
        && bytes[9..].iter().all(u8::is_ascii_digit)
    {
        Some(&name[..idx])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Temp {
        dir: PathBuf,
    }

    impl Temp {
        fn write(name: &str, bytes: &[u8]) -> (Temp, PathBuf) {
            let dir = std::env::temp_dir().join(format!(
                "csv-reader-core-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, AtomicOrdering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            (Temp { dir }, path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn open(name: &str, bytes: &[u8]) -> (Temp, Doc) {
        let (t, p) = Temp::write(name, bytes);
        let d = Doc::open(&p).unwrap();
        (t, d)
    }

    #[test]
    fn quoted_newline_and_escaped_quote() {
        let (_t, d) = open(
            "q.csv",
            b"a,b\n\"x\ny\",2\n\"\xe4\xbb\x96\xe8\xaf\xb4\"\"\xe5\xa5\xbd\"\"\"\n",
        );
        assert_eq!(d.row_count(), 3);
        assert_eq!(d.page(0, 1), vec![vec!["a".to_string(), "b".into()]]);
        assert_eq!(
            d.page(1, 2),
            vec![
                vec!["x\ny".to_string(), "2".into()],
                vec!["他说\"好\"".to_string()],
            ]
        );
    }

    #[test]
    fn semicolon_quoted_newline_detected() {
        let (_t, d) = open("s.csv", b"a;\"x\ny\"\n2;3\n");
        assert_eq!(d.delimiter(), Some(';'));
        assert_eq!(d.row_count(), 2);
        assert_eq!(d.page(0, 1)[0][1], "x\ny");
    }

    #[test]
    fn trailing_empty_lines_dropped_truly_empty_file_rejected() {
        let (_t, d) = open("t.csv", b"a,b\n\n1,2\n\n\n");
        assert_eq!(d.row_count(), 3);
        assert_eq!(d.page(1, 1), vec![vec![String::new()]]);
        assert_eq!(d.page(2, 1)[0], vec!["1".to_string(), "2".into()]);

        let (t2, p2) = Temp::write("empty.csv", b"");
        assert!(Doc::open(&p2).is_err());
        drop(t2);
    }

    #[test]
    fn header_only_and_uneven_columns_and_control_chars() {
        let (_t, d) = open("h.csv", b"a,b\n");
        assert_eq!(d.row_count(), 1);
        assert_eq!(d.col_count(), 2);

        let (_t2, d2) = open("u.csv", b"a,b\nc\nd,e,f\n");
        assert_eq!(d2.col_count(), 3);
        assert_eq!(d2.page(1, 1), vec![vec!["c".to_string()]]);

        let (_t3, d3) = open("ctrl.csv", b"a\x01b,c\n");
        assert_eq!(d3.page(0, 1)[0][0], "a\u{1}b");
    }

    #[test]
    fn long_line_does_not_panic() {
        let mut bytes = vec![b'x'; 1_100_000];
        bytes.push(b'\n');
        let (_t, d) = open("long.csv", &bytes);
        assert_eq!(d.row_count(), 1);
        assert_eq!(d.page(0, 1)[0][0].len(), 1_100_000);
    }

    #[test]
    fn unclosed_quote_is_one_record() {
        let (_t, d) = open("bad_quote.csv", b"\"abc\ndef\n");
        assert_eq!(d.row_count(), 1);
        // 未闭合引号吃到文件尾；末尾一个换行按记录结束符去掉，不 panic。
        assert_eq!(d.page(0, 1)[0][0], "abc\ndef");
    }

    #[test]
    fn gbk_detection_and_manual_switch() {
        let text = "编号,城市\n1,上海\n";
        let (gbk, _, _) = encoding_rs::GBK.encode(text);
        let (_t, mut d) = open("gbk.csv", &gbk);
        assert_eq!(d.encoding(), "GBK");
        assert_eq!(d.page(1, 1)[0][1], "上海");

        d.set_encoding(Enc::Utf8).unwrap();
        assert_eq!(d.encoding(), "UTF-8");
        assert_ne!(d.page(1, 1)[0][1], "上海");
        d.set_encoding(Enc::Gbk).unwrap();
        assert_eq!(d.page(1, 1)[0][1], "上海");
    }

    #[test]
    fn utf16le_be_and_latin1_detection() {
        let src = "a,b\n\"x\ny\",2\n";
        let mut le = vec![0xFF, 0xFE];
        for u in src.encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
        }
        let (_t, d) = open("u16le.csv", &le);
        assert_eq!(d.encoding(), "UTF-16LE");
        assert_eq!(d.row_count(), 2);
        assert_eq!(d.page(1, 1)[0][0], "x\ny");

        let mut be = vec![0xFE, 0xFF];
        for u in src.encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        let (_t2, d2) = open("u16be.csv", &be);
        assert_eq!(d2.encoding(), "UTF-16BE");
        assert_eq!(d2.page(1, 1)[0][0], "x\ny");

        // 无 BOM、以中文为主，靠分隔符/换行/数字的高字节零识别。
        let cjk_src = "编号,城市\n1,上海\n";
        let mut le_nobom = Vec::new();
        for u in cjk_src.encode_utf16() {
            le_nobom.extend_from_slice(&u.to_le_bytes());
        }
        let (_t4, d4) = open("u16le_nobom.csv", &le_nobom);
        assert_eq!(d4.encoding(), "UTF-16LE");
        assert_eq!(d4.page(1, 1)[0][1], "上海");

        let (_t3, d3) = open("latin1.csv", b"caf\xe9,na\xefve\n");
        assert_eq!(d3.encoding(), "Latin-1");
        assert_eq!(d3.page(0, 1)[0][0], "café");
    }

    #[test]
    fn gbk_with_sparse_chinese_stays_gbk() {
        // 回归：ASCII 占绝大多数、只有少量中文的 GBK 不能被 lossy UTF-8 规则抢走。
        let mut text = String::from("编号,姓名,城市,金额,日期,备注\n");
        for i in 0..200 {
            text.push_str(&format!(
                "{i},user{i:06},成都,{}.56,2026-07-21,\n",
                10000 + i
            ));
        }
        let (gbk, _, _) = encoding_rs::GBK.encode(&text);
        let (_t, d) = open("gbk_sparse.csv", &gbk);
        assert_eq!(d.encoding(), "GBK");
        assert_eq!(d.page(0, 1)[0][0], "编号");
        assert_eq!(d.page(1, 1)[0][2], "成都");
        assert_eq!(d.row_count(), 201);
    }

    #[test]
    fn utf8_bom_stripped_and_tsv_forced_tab() {
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(b"a,b\n1,2\n");
        let (_t, d) = open("bom.csv", &bom);
        assert_eq!(d.encoding(), "UTF-8 BOM");
        assert_eq!(d.page(0, 1)[0][0], "a");

        let (_t2, d2) = open("t.tsv", b"a\tb\n1\t2\n");
        assert_eq!(d2.delimiter(), Some('\t'));
        assert_eq!(d2.col_count(), 2);
        assert_eq!(d2.page(0, 1)[0], vec!["a".to_string(), "b".into()]);
    }

    #[test]
    fn unsupported_extension_is_rejected() {
        let (_t, p) = Temp::write("x.png", b"\x89PNG\r\n");
        match Doc::open(&p) {
            Err(OpenError::Unsupported(_)) => {}
            other => panic!("png 应返回 Unsupported，实际 {}", other.is_ok()),
        }
    }

    #[test]
    fn mostly_utf8_with_one_bad_byte_stays_utf8() {
        // "编号,城<FF>市"：只有一个坏字节，不能整表判成 Latin-1。
        let (_t, d) = open(
            "bad_utf8.csv",
            b"\xe7\xbc\x96\xe5\x8f\xb7,\xe5\x9f\x8e\xff\xe5\xb8\x82\n1,2\n",
        );
        assert_eq!(d.encoding(), "UTF-8");
        let first = &d.page(0, 1)[0][0];
        assert!(first.starts_with("编号"), "首格应仍可读：{first:?}");
        assert_eq!(d.page(1, 1)[0][1], "2");
    }

    #[test]
    fn directory_path_reports_human_error() {
        let dir = std::env::temp_dir().join(format!(
            "csv-reader-dir-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        let fake = dir.join("dir.csv");
        fs::create_dir_all(&fake).unwrap();
        match Doc::open(&fake) {
            Err(e @ OpenError::NotFound(_)) => {
                let msg = e.to_string();
                assert!(msg.contains("目录"), "文案应说明是目录：{msg}");
            }
            other => panic!("目录应返回 NotFound，实际 ok={}", other.is_ok()),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_name_opens_with_original_extension() {
        let (_t, p) = Temp::write("data.csv.bak-20261208-161548", b"a,b\n1,2\n");
        let d = Doc::open(&p).unwrap();
        assert_eq!(d.row_count(), 2);
        assert_eq!(d.page(1, 1)[0][1], "2");
    }

    #[test]
    fn unmap_write_remap_keeps_offsets_and_content() {
        let (t, p) = Temp::write("save.csv", b"a,b\n\"x\ny\",2\n3,4\n");
        let mut d = Doc::open(&p).unwrap();
        let before: Vec<Vec<String>> = d.page(0, 3);
        let rows_before = d.row_count();

        d.unmap();
        assert_eq!(d.row_count(), rows_before, "unmap 不能丢行数");
        // unmap 期间没有 mmap，切分隔符必须报错，不能悄悄清空行/列。
        assert!(d.set_delimiter(';').is_err());

        // 模拟写回：临时文件写同样的字节，再 rename 覆盖原文件。
        // Windows 上如果 mmap 未释放，这一步会 ERROR_ACCESS_DENIED。
        let tmp = p.with_extension("tmp-save");
        fs::write(&tmp, b"a,b\n\"x\ny\",2\n3,4\n").unwrap();
        fs::rename(&tmp, &p).expect("unmap 后 rename 必须成功");

        d.remap();
        assert_eq!(d.row_count(), rows_before);
        assert_eq!(d.page(0, 3), before, "remap 后内容必须与 unmap 前一致");
        drop(t);
    }

    #[test]
    fn remap_after_content_change_rescans() {
        let (t, p) = Temp::write("edit.csv", b"a,b\n1,2\n");
        let mut d = Doc::open(&p).unwrap();
        d.unmap();
        let tmp = p.with_extension("tmp-edit");
        fs::write(&tmp, b"a,b\n9,8\n").unwrap();
        fs::rename(&tmp, &p).unwrap();
        d.remap();
        assert_eq!(d.page(1, 1)[0], vec!["9".to_string(), "8".into()]);
        drop(t);
    }

    #[test]
    fn encoding_switch_requires_remap_after_unmap() {
        let src = "a,b\n\"x\ny\",2\n3,4\n";
        let mut le = vec![0xFF, 0xFE];
        for u in src.encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
        }
        let (_t, mut d) = open("u16_unmap.csv", &le);
        let rows = d.row_count();
        d.unmap();
        assert!(
            d.set_encoding(Enc::Utf8).is_err(),
            "unmap 期间切编码必须报错"
        );
        assert_eq!(d.row_count(), rows, "失败的切换不能改行数");
        d.remap();
        assert_eq!(d.row_count(), rows);
        assert_eq!(d.page(1, 1)[0][0], "x\ny");
    }

    #[test]
    fn set_delimiter_resplits() {
        let (_t, mut d) = open("d.csv", b"a,b;c\n1,2;3\n");
        assert_eq!(d.delimiter(), Some(','));
        d.set_delimiter(';').unwrap();
        assert_eq!(d.col_count(), 2);
        assert_eq!(d.page(0, 1)[0], vec!["a,b".to_string(), "c".into()]);
        assert!(d.set_delimiter('中').is_err());
    }

    #[test]
    fn read_only_row_and_size_threshold() {
        let mut many = Vec::new();
        for _ in 0..=workbook::READ_ONLY_ROWS {
            many.extend_from_slice(b"a\n");
        }
        let (_t, d) = open("many.csv", &many);
        assert!(d.read_only());

        let (t2, p2) = Temp::write("big.csv", b"");
        let f = fs::OpenOptions::new().write(true).open(&p2).unwrap();
        f.set_len(workbook::READ_ONLY_BYTES + 1).unwrap();
        drop(f);
        let d2 = Doc::open(&p2).unwrap();
        assert!(d2.read_only());
        drop(t2);
    }

    #[test]
    fn xlsx_background_parse_and_sheets() {
        let dir = std::env::temp_dir().join(format!(
            "csv-reader-xlsx-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.xlsx");
        {
            let mut wb = rust_xlsxwriter::Workbook::new();
            let ws = wb.add_worksheet();
            ws.set_name("第一页").unwrap();
            ws.write_string(0, 0, "名称").unwrap();
            ws.write_string(0, 1, "数量").unwrap();
            ws.write_string(0, 2, "日期").unwrap();
            ws.write_string(1, 0, "苹果").unwrap();
            ws.write_number(1, 1, 42).unwrap();
            let date_format = rust_xlsxwriter::Format::new().set_num_format("yyyy-mm-dd");
            let date = rust_xlsxwriter::ExcelDateTime::from_ymd(2026, 1, 8).unwrap();
            ws.write_datetime_with_format(1, 2, &date, &date_format)
                .unwrap();
            let ws2 = wb.add_worksheet();
            ws2.set_name("第二页").unwrap();
            ws2.write_string(0, 0, "x").unwrap();
            wb.save(&path).unwrap();
        }

        let t0 = std::time::Instant::now();
        let mut d = Doc::open(&path).unwrap();
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(2),
            "open() 不能等整表解析"
        );
        d.wait_ready().unwrap();
        assert!(d.scan_error().is_none(), "{:?}", d.scan_error());
        assert_eq!(d.sheet_names(), vec!["第一页", "第二页"]);
        assert_eq!(d.sheets()[0].name, "第一页");
        assert_eq!(d.row_count(), 2);
        assert_eq!(d.col_count(), 3);
        assert_eq!(
            d.page(1, 1)[0],
            vec!["苹果".to_string(), "42".into(), "2026-01-08".into()]
        );
        assert_eq!(d.cell_raw(1, 1).as_deref(), Some("42"));
        // 显示值是日期，存储值是 Excel 序列号（契约第 1 节铁律 2）。
        assert_eq!(d.cell_raw(1, 2).as_deref(), Some("46030"));

        d.select_sheet(1).unwrap();
        assert_eq!(d.page(0, 1)[0][0], "x");
        assert!(d.select_sheet(9).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_xlsx_reports_error_not_panic() {
        let (_t, p) = Temp::write("trunc.xlsx", b"PK\x03\x04this is not a zip");
        // 没有 ZIP 结尾目录，open 阶段就能给出中文原因（REQ-024）。
        assert!(Doc::open(&p).is_err());

        // 有完整 ZIP 外壳但内部 XML 损坏：open 先返回，错误从 scan_error() 出来。
        let (_t2, p2) = Temp::write("bad_content.xlsx", b"PK\x03\x04garbage garbage!!PK\x05\x06");
        let d = Doc::open(&p2).unwrap();
        d.wait_ready();
        assert!(d.scan_error().is_some(), "损坏的 xlsx 应报中文错误");
    }

    #[test]
    fn cancel_scan_terminates_without_hang() {
        let dir = std::env::temp_dir().join(format!(
            "csv-reader-cancel-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cancel.xlsx");
        {
            let mut wb = rust_xlsxwriter::Workbook::new();
            let ws = wb.add_worksheet();
            for r in 0..5000u32 {
                ws.write_number(r, 0, r as f64).unwrap();
            }
            wb.save(&path).unwrap();
        }
        let d = Doc::open(&path).unwrap();
        d.cancel_scan();
        let _ = d.wait_ready();
        assert!(matches!(
            d.scan(),
            ScanState::Idle | ScanState::Cancelled | ScanState::Failed(_)
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
