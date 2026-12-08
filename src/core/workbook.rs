//! xlsx / xls / ods：calamine 后台线程解析。
//!
//! 主线程只做“文件存在、魔数像不像”的快速检查，真正的 zip / OLE 解析全部在
//! `csv-reader-scan` 线程里。`Doc::open()` 立即返回，UI 通过 `scan()` 看进度，
//! `cancel_scan()` 置取消位。
//!
//! 已知缺陷（暂不修）：合并单元格只显示左上角值，尚未实现「合并 N 格」标注
//! （REQ-080 后半）。
//!
//! 进度口径：
//! * xlsx：todo/done 按“行”（各 sheet `<dimension>` 行数之和）；
//! * xls / ods：calamine 只能整表读，按“sheet 个数”推进。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use calamine::{
    open_workbook_auto, Data, DataRef, ExcelDateTime, Range, Reader, SheetType, Sheets, Xlsx,
};

use crate::core::{OpenError, SheetMeta};

/// xls / ods 一律只读（REQ-070）；50MB 只读阈值（REQ-065）。
pub(crate) const READ_ONLY_BYTES: u64 = 50 * 1024 * 1024;
pub(crate) const READ_ONLY_ROWS: usize = 200_000;

pub(crate) struct WbShared {
    pub cancel: AtomicBool,
    /// 后台线程一拿到 sheet 名就写入，让 `Doc::sheets()` 在就绪后直接返回真实名。
    pub sheet_metas: OnceLock<Vec<SheetMeta>>,
    pub data: Mutex<WbData>,
}

#[derive(Default)]
pub(crate) struct WbData {
    pub names: Vec<String>,
    pub sheets: Vec<SheetData>,
    pub done: usize,
    pub total: usize,
    pub scanning: bool,
    pub cancelled: bool,
    pub error: Option<OpenError>,
    pub read_only: bool,
    /// 非阻塞的软警告（例如整表常驻内存）。
    pub warning: Option<String>,
}

#[derive(Default, Clone)]
pub(crate) struct SheetData {
    pub rows: Vec<Vec<CellValue>>,
    pub ncols: usize,
}

#[derive(Clone, Default)]
pub(crate) struct CellValue {
    /// 文件里真正存储的值（日期是序列号、公式是缓存值）。
    raw: String,
    /// 人看的显示值；与 raw 相同时为 None。
    display: Option<String>,
}

impl CellValue {
    fn plain(s: impl Into<String>) -> Self {
        Self {
            raw: s.into(),
            display: None,
        }
    }

    fn paired(raw: String, display: String) -> Self {
        Self {
            raw,
            display: Some(display),
        }
    }

    pub fn shown(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.raw)
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }
}

pub(crate) fn lock(wb: &WbShared) -> MutexGuard<'_, WbData> {
    wb.data.lock().unwrap_or_else(|p| p.into_inner())
}

/// 快速检查文件头，坏格式在 `open()` 就能给出中文原因（REQ-024）。
pub(crate) fn has_valid_magic(path: &Path, ext: &str) -> Result<(), String> {
    let mut f = File::open(path)
        .map_err(|e| format!("无法读取文件 {}：{e}。请检查文件是否被占用", path.display()))?;
    let mut head = [0u8; 8];
    let n = f.read(&mut head).unwrap_or(0);
    if n == 0 {
        return Err("文件为空，没有任何内容可显示".into());
    }
    let is_zip = matches!(ext, "xlsx" | "ods");
    let head_ok = match ext {
        "xlsx" | "ods" => {
            head[..n].starts_with(b"PK\x03\x04") || head[..n].starts_with(b"PK\x05\x06")
        }
        "xls" => head[..n].starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]),
        _ => true,
    };
    if !head_ok {
        return Err(format!(
            "无法识别的文件格式：.{} 文件头不是 {}。请确认扩展名与实际格式一致",
            ext,
            if is_zip {
                "ZIP 容器"
            } else {
                "OLE 复合文档"
            }
        ));
    }

    // ZIP 结尾目录（EOCD）缺失说明文件被截断；这一步只读文件尾，不做整表解析。
    if is_zip && !zip_has_eocd(&mut f, path)? {
        return Err("ZIP 目录缺失，文件可能被截断或未下载完整".into());
    }
    Ok(())
}

fn zip_has_eocd(f: &mut File, path: &Path) -> Result<bool, String> {
    let len = f
        .metadata()
        .map_err(|e| format!("无法读取文件大小 {}：{e}", path.display()))?
        .len();
    if len < 22 {
        return Ok(false);
    }
    let window = len.min(65_557);
    f.seek(SeekFrom::Start(len - window))
        .map_err(|e| format!("无法定位文件尾部 {}：{e}", path.display()))?;
    let mut buf = vec![0u8; window as usize];
    f.read_exact(&mut buf)
        .map_err(|e| format!("无法读取文件尾部 {}：{e}", path.display()))?;
    Ok(buf.windows(4).any(|w| w == b"PK\x05\x06"))
}

/// 启动后台解析线程。线程持有 `Arc`，Doc 被丢弃时通过 `cancel` 让它尽快收尾。
pub(crate) fn spawn(path: PathBuf, ext: String, size: u64, shared: Arc<WbShared>) {
    let thread_shared = Arc::clone(&shared);
    let result = std::thread::Builder::new()
        .name("csv-reader-scan".into())
        .spawn(move || {
            // 后台 panic 不能把 scanning 永远留在 true，否则 wait_ready 会挂死。
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
                parse(&path, &ext, size, &thread_shared)
            }))
            .unwrap_or_else(|_| {
                Err(WbError::Message(OpenError::Internal(
                    "后台解析线程异常退出（可能内存不足）。请重试或换一个文件".into(),
                )))
            });

            let mut d = lock(&thread_shared);
            d.scanning = false;
            // xlsx 的行数只有解析完才知道；20 万行阈值在这里补判（REQ-065）。
            let total_rows: usize = d.sheets.iter().map(|s| s.rows.len()).sum();
            if matches!(ext.as_str(), "xls" | "ods")
                || size > READ_ONLY_BYTES
                || total_rows > READ_ONLY_ROWS
            {
                d.read_only = true;
            }
            if ext == "xlsx" && total_rows > 100_000 {
                d.warning = Some(format!(
                    "工作簿较大（约 {total_rows} 行），已整表载入内存，可能占用较多内存"
                ));
            }
            match outcome {
                Ok(()) => {
                    if d.total == 0 {
                        d.total = 1;
                    }
                    d.done = d.total;
                    d.cancelled = false;
                }
                Err(WbError::Cancelled) => {
                    d.cancelled = true;
                }
                Err(WbError::Message(err)) => {
                    d.error = Some(err);
                    d.cancelled = false;
                }
            }
        });

    if let Err(e) = result {
        let mut d = lock(&shared);
        d.scanning = false;
        d.error = Some(OpenError::Internal(format!("无法启动后台解析线程：{e}")));
    }
}

enum WbError {
    Cancelled,
    Message(OpenError),
}

fn parse(path: &Path, ext: &str, size: u64, shared: &WbShared) -> Result<(), WbError> {
    let mut workbook =
        open_workbook_auto(path).map_err(|e| WbError::Message(map_open_error(path, ext, &e)))?;

    // chartsheet / 宏表不作为数据表显示。
    let names: Vec<String> = workbook
        .sheets_metadata()
        .iter()
        .filter(|s| matches!(s.typ, SheetType::WorkSheet))
        .map(|s| s.name.clone())
        .collect();
    if names.is_empty() {
        return Err(WbError::Message(OpenError::Corrupt(
            "工作簿里没有可显示的工作表（可能只有图表页）".into(),
        )));
    }

    let _ = shared.sheet_metas.set(
        names
            .iter()
            .map(|name| SheetMeta { name: name.clone() })
            .collect(),
    );

    {
        let mut d = lock(shared);
        d.names = names.clone();
        d.total = if ext == "xlsx" { 0 } else { names.len() };
        d.read_only |= matches!(ext, "xls" | "ods") || size > READ_ONLY_BYTES;
    }

    match &mut workbook {
        Sheets::Xlsx(x) => parse_xlsx(x, &names, shared),
        Sheets::Xls(x) => parse_full(x, &names, "xls", shared),
        Sheets::Ods(x) => parse_full(x, &names, "ods", shared),
        Sheets::Xlsb(_) => Err(WbError::Message(OpenError::Unsupported(
            "暂不支持 .xlsb 格式，请另存为 .xlsx 后再打开".into(),
        ))),
    }
}

fn map_open_error(path: &Path, ext: &str, e: &calamine::Error) -> OpenError {
    use calamine::Error as E;
    match e {
        E::Io(io) => match io.kind() {
            std::io::ErrorKind::NotFound => OpenError::NotFound(path.display().to_string()),
            std::io::ErrorKind::PermissionDenied => {
                OpenError::PermissionDenied(path.display().to_string())
            }
            _ => OpenError::Corrupt(format!(
                "无法读取 .{ext} 文件。请确认文件未被 Excel 占用、格式完整"
            )),
        },
        E::Msg(m) => OpenError::Corrupt(format!(
            "无法识别该文件格式（.{ext}）：{m}。请确认扩展名与实际格式一致"
        )),
        E::Xlsx(_) | E::Xls(_) | E::Ods(_) => OpenError::Corrupt(format!(
            ".{ext} 文件结构不完整或不是有效的 Excel 文件。请用 Excel 打开确认后另存为 .{ext}"
        )),
        _ => OpenError::Corrupt(format!("无法解析 .{ext} 文件，文件可能已损坏或加密")),
    }
}

fn parse_xlsx<RS: Read + Seek>(
    wb: &mut Xlsx<RS>,
    names: &[String],
    shared: &WbShared,
) -> Result<(), WbError> {
    // 先扫一遍各 sheet 的 <dimension>，让进度条有总行数可显示。
    let mut total_rows = 0usize;
    for name in names {
        if shared.cancel.load(Ordering::Relaxed) {
            return Err(WbError::Cancelled);
        }
        let reader = wb
            .worksheet_cells_reader(name)
            .map_err(|e| WbError::Message(sheet_error(name, &e)))?;
        let dims = reader.dimensions();
        let rows = (dims.end.0.saturating_sub(dims.start.0) as usize).saturating_add(1);
        total_rows = total_rows.saturating_add(rows);
    }
    {
        let mut d = lock(shared);
        d.total = total_rows.max(1);
        d.done = 0;
    }

    let mut finished_rows = 0usize;
    for name in names {
        if shared.cancel.load(Ordering::Relaxed) {
            return Err(WbError::Cancelled);
        }

        let mut reader = wb
            .worksheet_cells_reader(name)
            .map_err(|e| WbError::Message(sheet_error(name, &e)))?;
        let dims = reader.dimensions();
        let (start_row, start_col) = (dims.start.0, dims.start.1);

        let base = finished_rows;
        let mut sheet = SheetData::default();
        let mut cells_seen = 0usize;
        let mut last_row_seen = 0usize;

        loop {
            let next = reader
                .next_cell()
                .map_err(|e| WbError::Message(sheet_error(name, &e)))?;
            let Some(cell) = next else { break };

            if cells_seen % 512 == 0 {
                if shared.cancel.load(Ordering::Relaxed) {
                    return Err(WbError::Cancelled);
                }
                update_progress(shared, base, last_row_seen);
            }
            cells_seen += 1;

            let (r, c) = cell.get_position();
            let r = r.saturating_sub(start_row) as usize;
            let c = c.saturating_sub(start_col) as usize;
            if r > last_row_seen {
                last_row_seen = r;
                update_progress(shared, base, last_row_seen);
            }

            if sheet.rows.len() <= r {
                sheet.rows.resize_with(r + 1, Vec::new);
            }
            let row = &mut sheet.rows[r];
            if row.len() <= c {
                row.resize_with(c + 1, CellValue::default);
            }
            row[c] = from_data_ref(cell.get_value());
            if c + 1 > sheet.ncols {
                sheet.ncols = c + 1;
            }
        }

        let rows = sheet.rows.len();
        finished_rows = finished_rows.saturating_add(rows);
        let mut d = lock(shared);
        d.sheets.push(sheet);
        d.total = d.total.max(finished_rows);
        d.done = finished_rows.min(d.total);
    }

    Ok(())
}

fn update_progress(shared: &WbShared, base: usize, row: usize) {
    let mut d = lock(shared);
    d.done = base.saturating_add(row).min(d.total);
}

fn parse_full<RS, R>(
    wb: &mut R,
    names: &[String],
    label: &str,
    shared: &WbShared,
) -> Result<(), WbError>
where
    RS: Read + Seek,
    R: Reader<RS>,
{
    for (idx, name) in names.iter().enumerate() {
        if shared.cancel.load(Ordering::Relaxed) {
            return Err(WbError::Cancelled);
        }
        let range = wb.worksheet_range(name).map_err(|_| {
            WbError::Message(OpenError::Corrupt(format!(
                "读取工作表「{name}」（.{label}）失败，文件可能已损坏或不完整"
            )))
        })?;
        let sheet = sheet_from_range(&range);
        let mut d = lock(shared);
        d.sheets.push(sheet);
        d.total = names.len();
        d.done = idx + 1;
    }
    Ok(())
}

fn sheet_error(name: &str, _e: &impl std::fmt::Debug) -> OpenError {
    OpenError::Corrupt(format!(
        "读取工作表「{name}」失败，文件可能已损坏或不完整。请用 Excel 打开确认后另存"
    ))
}

fn sheet_from_range(range: &Range<Data>) -> SheetData {
    let ncols = range.width();
    let mut rows = Vec::with_capacity(range.height());
    for row in range.rows() {
        rows.push(row.iter().map(from_data).collect());
    }
    SheetData { rows, ncols }
}

fn from_data(d: &Data) -> CellValue {
    match d {
        Data::Empty => CellValue::default(),
        Data::Int(i) => CellValue::plain(i.to_string()),
        Data::Float(f) => CellValue::plain(format_f64(*f)),
        Data::String(s) => CellValue::plain(s.clone()),
        Data::Bool(b) => CellValue::plain(if *b { "TRUE" } else { "FALSE" }),
        Data::DateTime(dt) => from_datetime(*dt),
        Data::DateTimeIso(s) => CellValue::plain(s.clone()),
        Data::DurationIso(s) => CellValue::plain(s.clone()),
        Data::Error(e) => CellValue::plain(e.to_string()),
    }
}

fn from_data_ref(d: &DataRef<'_>) -> CellValue {
    match d {
        DataRef::Empty => CellValue::default(),
        DataRef::Int(i) => CellValue::plain(i.to_string()),
        DataRef::Float(f) => CellValue::plain(format_f64(*f)),
        DataRef::String(s) => CellValue::plain(s.clone()),
        DataRef::SharedString(s) => CellValue::plain((*s).to_string()),
        DataRef::Bool(b) => CellValue::plain(if *b { "TRUE" } else { "FALSE" }),
        DataRef::DateTime(dt) => from_datetime(*dt),
        DataRef::DateTimeIso(s) => CellValue::plain(s.clone()),
        DataRef::DurationIso(s) => CellValue::plain(s.clone()),
        DataRef::Error(e) => CellValue::plain(e.to_string()),
    }
}

fn format_f64(f: f64) -> String {
    f.to_string()
}

/// 日期显示成 `2026-01-08` / `2026-01-08 13:45:20`，时长显示成 `H:MM:SS`；
/// 原始值保留 Excel 序列号，供「查看原始值」使用（REQ-080/081）。
fn from_datetime(dt: ExcelDateTime) -> CellValue {
    let raw = format_f64(dt.as_f64());
    let display = if dt.is_duration() {
        let total_secs = (dt.as_f64() * 86_400.0).round() as i64;
        let sign = if total_secs < 0 { "-" } else { "" };
        let a = total_secs.abs();
        format!("{sign}{}:{:02}:{:02}", a / 3600, (a % 3600) / 60, a % 60)
    } else {
        let (y, mo, d, h, mi, s, ms) = dt.to_ymd_hms_milli();
        if h == 0 && mi == 0 && s == 0 && ms == 0 {
            format!("{y:04}-{mo:02}-{d:02}")
        } else if ms == 0 {
            format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
        } else {
            format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{ms:03}")
        }
    };
    CellValue::paired(raw, display)
}

pub(crate) fn sheet_count(wb: &WbShared) -> usize {
    lock(wb).names.len()
}

pub(crate) fn row_count(wb: &WbShared, active: usize) -> usize {
    let d = lock(wb);
    d.sheets.get(active).map_or(0, |s| s.rows.len())
}

pub(crate) fn col_count(wb: &WbShared, active: usize) -> usize {
    let d = lock(wb);
    d.sheets.get(active).map_or(0, |s| s.ncols)
}

pub(crate) fn page(wb: &WbShared, active: usize, start: usize, len: usize) -> Vec<Vec<String>> {
    let d = lock(wb);
    let Some(sheet) = d.sheets.get(active) else {
        return Vec::new();
    };
    if start >= sheet.rows.len() {
        return Vec::new();
    }
    let end = start.saturating_add(len).min(sheet.rows.len());
    sheet.rows[start..end]
        .iter()
        .map(|row| row.iter().map(|c| c.shown().to_string()).collect())
        .collect()
}

pub(crate) fn cell_raw(wb: &WbShared, active: usize, row: usize, col: usize) -> Option<String> {
    let d = lock(wb);
    let sheet = d.sheets.get(active)?;
    Some(sheet.rows.get(row)?.get(col)?.raw().to_string())
}
