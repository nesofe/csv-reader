//! write：编辑会话与写回。归属 `dev-write`。
//!
//! 设计约束（见 docs/CONTRACT.md）：本模块**只能通过 `Doc` 的公开 API 取数**，
//! 不许碰 core 的私有字段，也不许改 `src/core/**`。
//! 因此文本文件写回 = 在会话创建时用 `page()` 分块读全量 + 重写到新文件，再原子替换。
//!
//! 需求见 REQ.md：REQ-060 ~ REQ-068（编辑范围、备份、失败不丢数据、只读阈值）、
//! REQ-070（xls/ods 只读）、REQ-067（xlsx 写回保留什么）。
//!
//! # 写盘安全
//!
//! 任何一次保存都遵循同一顺序：
//!
//! 1. 在**同目录**创建临时文件，把完整结果写进去并 `fsync`；
//! 2. 目标文件已存在时，先复制成 `原名.bak-YYYYMMDD-HHMMSS`（同目录），
//!    并把更早的备份裁到最近 5 个（REQ-063）；
//! 3. `rename(临时文件, 目标)` 原子替换（REQ-064）。
//!
//! 第 1、2 步任何一步失败都会删掉临时文件并直接返回错误，**目标文件一个字节都不动**；
//! 会话里的改动也不会被清空，可以另存为或稍后重试。
//!
//! # xlsx 的例外
//!
//! xlsx 写回必须保留单元格类型、日期 number_format 和 sheet 名称/顺序（REQ-067），
//! 这些信息 `Doc::page()` 只返回显示值，拿不到。`Doc` 目前也没有暴露逐格类型 /
//! number_format 的 API，所以 `xlsx.rs` 在**保存时**用 calamine 重新读一遍原文件
//! （只读，不写），再用 `rust_xlsxwriter` 生成新文件。这属于本模块内部的实现细节，
//! UI/CLI 仍然只通过 `Doc` 取数。待 core 补上 `cell_kind` / `number_format` 后可以收敛。

// UI/CLI 尚未接线（dev-view / dev-cli 负责），本模块暂时没有调用方，
// 避免几十条 dead_code 噪音；接线后应删掉这行。
#![allow(dead_code)]

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Read};
use std::path::{Path, PathBuf};

use crate::core::Doc;

mod atomic;
mod delimited;
#[cfg(test)]
mod tests;
mod xlsx;

use delimited::TextEnc;

#[derive(Debug, Clone)]
pub enum WriteError {
    /// 单元格地址越界（CLI 映射退出码 4）
    BadAddress(String),
    /// 该格式不支持保存（xls / ods，见 REQ-070）
    NotSupported(String),
    /// 文件被占用 / 无权限 / 只读
    Permission(String),
    /// 写盘失败（磁盘满等）
    WriteFailed(String),
    /// 内部错误
    Internal(String),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::BadAddress(m) => write!(f, "{m}"),
            WriteError::NotSupported(m) => write!(f, "{m}"),
            WriteError::Permission(m) => write!(f, "{m}"),
            WriteError::WriteFailed(m) => write!(f, "保存失败：{m}"),
            WriteError::Internal(m) => write!(f, "内部错误：{m}"),
        }
    }
}

impl std::error::Error for WriteError {}

/// 一次保存的结果，供 UI 提示与 selftest 使用。
#[derive(Debug, Clone)]
pub struct SaveReport {
    pub target: PathBuf,
    /// 备份文件路径；首次保存或无备份时为 None
    pub backup: Option<PathBuf>,
    pub rows_written: usize,
    /// 保存过程中发生的、必须告知用户的降级（例如日期格输入无法识别，已按文本保存）。
    ///
    /// **f3-view 接线要求**：保存成功后必须把每一条 `warnings` 展示给用户
    /// （状态栏 / 对话框 / 提示条均可），不能只写日志或静默丢弃；否则 REQ-067
    /// 的日期降级提示等于没有。别只把这条要求留在群聊里。
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Delimited,
    Xlsx,
    /// xls / ods：只读（REQ-070）
    Unsupported,
}

#[derive(Debug, Clone)]
enum UndoOp {
    Cell {
        sheet: usize,
        row: usize,
        col: usize,
        /// 本次修改前的覆盖值；None 表示"回到磁盘上的原值"
        before: Option<String>,
    },
    Append {
        sheet: usize,
    },
}

/// 编辑会话：持有一份"待写入的改动"，不立刻碰磁盘。
///
/// 职责边界：
/// - `Ctrl+Z` 只回退 `set_cell` / `append_row`（REQ-068），保存后清空历史；
/// - 备份是文件级灾难恢复，**不是**撤销链的一层（§8 明确不做）。
pub struct EditSession {
    /// 当前保存目标（首次是打开时的文件路径；另存为后更新）
    path: PathBuf,
    kind: Kind,
    enc: TextEnc,
    delim: char,
    crlf: bool,
    read_only: bool,
    /// core 报了不认识的编码名：此时只允许查看/另存为，拒绝按原编码写回。
    unsupported_encoding: Option<String>,
    /// 每张 sheet 的基准行数（追加行之前的行数）
    base_rows: Vec<usize>,
    /// 每张 sheet 的列数
    cols: Vec<usize>,
    /// 文本文件在会话创建时的全量快照（xlsx 不在这里，保存时重读原文件）
    text_rows: Vec<Vec<String>>,
    /// 当前 sheet
    sheet: usize,
    /// (sheet, row, col) -> 新值
    edits: HashMap<(usize, usize, usize), String>,
    /// 每张 sheet 的追加行
    appended: Vec<Vec<Vec<String>>>,
    undo: Vec<UndoOp>,
    /// 仅测试用：在临时文件写完后、替换前注入失败，验证原文件不被破坏
    #[cfg(test)]
    fail_before_commit: bool,
}

impl EditSession {
    pub fn new(doc: &Doc) -> Self {
        let path = doc.path().to_path_buf();
        let kind = kind_of(&path);
        let enc_name = doc.encoding().to_string();
        let (enc, unsupported_encoding) = match (kind, TextEnc::from_name(&enc_name)) {
            (Kind::Delimited, None) => {
                // 不许猜编码：未知编码名写回会静默把 GBK 变成 UTF-8。
                (TextEnc::Utf8, Some(enc_name))
            }
            (_, Some(enc)) => (enc, None),
            (_, None) => (TextEnc::Utf8, None),
        };
        let delim = doc.delimiter().unwrap_or(',');
        let read_only = doc.read_only();
        // 只有可编辑的文本文件需要判断行尾；xlsx 不写行尾，只读会话永不写盘。
        let crlf = if kind == Kind::Delimited && !read_only {
            detect_crlf(&path, enc)
        } else {
            false
        };
        let sheet_count = doc.sheets().len().max(1);
        // 会话从 core 的当前活动 sheet 开始；否则会把活动 sheet 的行数写进
        // base_rows[0]，保存时编辑落错 sheet。文本文件 active_sheet() 恒为 0。
        let active_sheet = doc.active_sheet().min(sheet_count - 1);

        let mut base_rows = vec![0usize; sheet_count];
        let mut cols = vec![doc.col_count(); sheet_count];
        let mut text_rows = Vec::new();

        match kind {
            Kind::Delimited if !read_only => {
                // 用 page() 分块读全量，保持 core 是唯一数据源。
                let total = doc.row_count();
                let mut start = 0usize;
                while start < total {
                    let chunk = doc.page(start, 4096);
                    if chunk.is_empty() {
                        break;
                    }
                    start += chunk.len();
                    text_rows.extend(chunk);
                }
                // 末尾空行不算内容（REQ-021 / REQ-066）
                while text_rows
                    .last()
                    .map(|r| r.iter().all(|c| c.is_empty()))
                    .unwrap_or(false)
                {
                    text_rows.pop();
                }
                base_rows[0] = text_rows.len();
                let max_fields = text_rows.iter().map(Vec::len).max().unwrap_or(0);
                cols[0] = cols[0].max(max_fields);
            }
            Kind::Xlsx => {
                base_rows[active_sheet] = doc.row_count();
            }
            _ => {}
        }

        Self::assemble(
            path,
            kind,
            enc,
            delim,
            crlf,
            read_only,
            unsupported_encoding,
            active_sheet,
            base_rows,
            cols,
            text_rows,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        path: PathBuf,
        kind: Kind,
        enc: TextEnc,
        delim: char,
        crlf: bool,
        read_only: bool,
        unsupported_encoding: Option<String>,
        sheet: usize,
        base_rows: Vec<usize>,
        cols: Vec<usize>,
        text_rows: Vec<Vec<String>>,
    ) -> Self {
        let sheets = base_rows.len().max(1);
        Self {
            path,
            kind,
            enc,
            delim,
            crlf,
            read_only,
            unsupported_encoding,
            base_rows,
            cols,
            text_rows,
            sheet,
            edits: HashMap::new(),
            appended: vec![Vec::new(); sheets],
            undo: Vec::new(),
            #[cfg(test)]
            fail_before_commit: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn sheet(&self) -> usize {
        self.sheet
    }

    /// 切换编辑目标 sheet。`rows` / `cols` 由调用方从当前 `Doc` 取（REQ-082）。
    pub fn set_sheet(&mut self, index: usize, rows: usize, cols: usize) -> Result<(), WriteError> {
        if index >= self.base_rows.len() {
            return Err(WriteError::BadAddress(format!(
                "工作表序号 {} 越界（共 {} 个）",
                index + 1,
                self.base_rows.len()
            )));
        }
        self.sheet = index;
        self.base_rows[index] = self.base_rows[index].max(rows);
        self.cols[index] = cols;
        Ok(())
    }

    /// 当前 sheet 的逻辑行数（基准行 + 已追加行）。
    pub fn row_count(&self) -> usize {
        self.rows_total(self.sheet)
    }

    pub fn col_count(&self) -> usize {
        self.cols.get(self.sheet).copied().unwrap_or(0)
    }

    fn rows_total(&self, sheet: usize) -> usize {
        self.base_rows.get(sheet).copied().unwrap_or(0)
            + self.appended.get(sheet).map(Vec::len).unwrap_or(0)
    }

    fn ensure_editable(&self) -> Result<(), WriteError> {
        if self.kind == Kind::Unsupported {
            return Err(WriteError::NotSupported(
                "该格式暂不支持保存，可以查看或用其他工具转换".into(),
            ));
        }
        if self.read_only {
            return Err(WriteError::Permission(
                "文件较大，已以只读方式打开，不能编辑".into(),
            ));
        }
        Ok(())
    }

    /// 改一个单元格的值。越界返回 `BadAddress`，不会 panic（CLI 映射到退出码 4）。
    pub fn set_cell(&mut self, row: usize, col: usize, value: String) -> Result<(), WriteError> {
        self.ensure_editable()?;
        let sheet = self.sheet;
        let rows = self.rows_total(sheet);
        let cols = self.cols.get(sheet).copied().unwrap_or(0);
        if row >= rows || col >= cols {
            return Err(WriteError::BadAddress(format!(
                "单元格地址越界：第 {} 行第 {} 列（该表共 {} 行 {} 列）",
                row.saturating_add(1),
                col_name(col),
                rows,
                cols
            )));
        }
        if self.edits.get(&(sheet, row, col)) == Some(&value) {
            return Ok(());
        }
        let before = self.edits.get(&(sheet, row, col)).cloned();
        self.undo.push(UndoOp::Cell {
            sheet,
            row,
            col,
            before,
        });
        self.edits.insert((sheet, row, col), value);
        Ok(())
    }

    /// 当前会话对某格的未落盘修改；`None` 表示没改过。
    pub fn edited_cell(&self, row: usize, col: usize) -> Option<&str> {
        self.edits.get(&(self.sheet, row, col)).map(String::as_str)
    }

    /// 当前 sheet 第一行追加行在整表里的绝对行号（0 基）。
    ///
    /// UI 画保存前的追加行：`appended_start()..row_count()` 都是追加行，
    /// 取 `appended_rows()[row - appended_start()]`；某格若之后被
    /// `set_cell(row, col, ..)` 改过，再用 `edited_cell(row, col)` 覆盖。
    pub fn appended_start(&self) -> usize {
        self.rows_total(self.sheet)
            .saturating_sub(self.appended.get(self.sheet).map(Vec::len).unwrap_or(0))
    }

    /// 当前 sheet 的追加行（保存前显示用，按追加顺序）。
    ///
    /// 只含 `append_row` 传入的原始字段，**不含**之后 `set_cell` 的覆盖值；
    /// UI 要显示最终值，仍需叠加 `edited_cell(row, col)`。
    pub fn appended_rows(&self) -> &[Vec<String>] {
        self.appended
            .get(self.sheet)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 末尾追加一行（追加到最后一个有内容的行之后，忽略末尾空行，REQ-066）。
    pub fn append_row(&mut self, fields: Vec<String>) -> Result<(), WriteError> {
        self.ensure_editable()?;
        let sheet = self.sheet;
        if sheet >= self.appended.len() {
            return Err(WriteError::Internal("追加行的 sheet 状态丢失".into()));
        }
        self.undo.push(UndoOp::Append { sheet });
        self.appended[sheet].push(fields);
        Ok(())
    }

    /// 清空撤销历史。
    ///
    /// 撤销栈是**会话级**的，不在 sheet 上隔离；切 sheet 时 UI 必须调用，
    /// 否则 `Ctrl+Z` 会静默撤销另一个 sheet 的未保存编辑。只清历史，
    /// 不清 `edits` / `appended`（那些改动仍应保留并可保存）。
    pub fn clear_undo(&mut self) {
        self.undo.clear();
    }

    /// 撤销上一次编辑操作。没有可撤销项时返回 false。
    pub fn undo(&mut self) -> bool {
        match self.undo.pop() {
            None => false,
            Some(UndoOp::Cell {
                sheet,
                row,
                col,
                before,
            }) => {
                match before {
                    Some(v) => {
                        self.edits.insert((sheet, row, col), v);
                    }
                    None => {
                        self.edits.remove(&(sheet, row, col));
                    }
                }
                true
            }
            Some(UndoOp::Append { sheet }) => {
                let Some(popped) = self.appended.get_mut(sheet).and_then(|v| v.pop()) else {
                    return false;
                };
                // 追加行被撤销后，指向这行的编辑也应一起失效。
                let start = self.base_rows.get(sheet).copied().unwrap_or(0)
                    + self.appended.get(sheet).map(Vec::len).unwrap_or(0);
                self.edits
                    .retain(|&(s, r, _), _| !(s == sheet && r >= start));
                let _ = popped;
                true
            }
        }
    }

    pub fn dirty(&self) -> bool {
        !self.edits.is_empty() || self.appended.iter().any(|v| !v.is_empty())
    }

    /// 保存。`target == None` 表示覆盖原文件（保存前先做 `.bak-时间戳` 备份）。
    ///
    /// **调用方必须保证保存前已经 unmap 当前 `Doc`**（Windows 上内存映射未释放时，
    /// rename 覆盖会被拒；core 的 `unmap()/remap()` 见契约 1.1）。本会话持有的是快照，
    /// `save()` 不访问 `Doc`；若调用方忘了 unmap，会得到 `Permission`
    /// 「文件正被占用，请关闭后重试」，原文件不会被修改。
    ///
    /// 实现要求：
    /// 1. 先写临时文件，再原子替换 —— 禁止原地覆写（写一半断电会毁原文件）；
    /// 2. 保存失败时**不动原文件**，改动保留在会话里（REQ-064）；
    /// 3. csv/tsv/txt 按打开时的编码写回（REQ-034）；
    /// 4. xlsx 保留值 / sheet 名与顺序 / 单元格类型 / 日期 number_format / 文本 `007` 不退化（REQ-067）；
    /// 5. xls / ods 直接返回 `NotSupported`（REQ-070）。
    pub fn save(&mut self, target: Option<&Path>) -> Result<SaveReport, WriteError> {
        if self.kind == Kind::Unsupported {
            return Err(WriteError::NotSupported("该格式暂不支持保存".into()));
        }
        if self.read_only {
            return Err(WriteError::Permission(
                "文件较大，已以只读方式打开，不能保存".into(),
            ));
        }

        let target = target
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.path.clone());
        let rows_written = self.rows_total(self.sheet);

        // 没有改动就不落盘：避免 Ctrl+S 无谓重写 xlsx 导致公式/样式丢失。
        if !self.dirty() {
            if target == self.path {
                return Ok(SaveReport {
                    target,
                    backup: None,
                    rows_written,
                    warnings: Vec::new(),
                });
            }
            ensure_target_writable(&target)?;
            // 另存为但没有改动：原样复制，不重写（xlsx 的公式/样式因此不会丢）。
            let mut src = File::open(&self.path).map_err(|e| map_io_error(&self.path, e))?;
            let mut tmp = atomic::TempFile::create_near(&target)?;
            std::io::copy(&mut src, tmp.file_mut()).map_err(|e| map_io_error(&target, e))?;
            let backup = if target.exists() {
                Some(atomic::backup(&target)?)
            } else {
                None
            };
            tmp.commit(&target)?;
            self.path = target.clone();
            return Ok(SaveReport {
                target,
                backup,
                rows_written,
                warnings: Vec::new(),
            });
        }

        ensure_target_writable(&target)?;

        if let Some(name) = &self.unsupported_encoding {
            return Err(WriteError::WriteFailed(format!(
                "当前编码「{name}」暂不支持写回，已取消保存；请切换编码后重试。原文件未被修改。"
            )));
        }

        // 1) 同目录临时文件，完整写好并 fsync。
        let mut tmp = atomic::TempFile::create_near(&target)?;
        let written = match self.kind {
            Kind::Delimited => {
                let rows = self.materialize_delimited();
                {
                    let mut w = BufWriter::new(tmp.file_mut());
                    delimited::write_all(&mut w, &self.spec(), &rows, &target)?;
                    use std::io::Write as _;
                    w.flush().map_err(|e| map_io_error(&target, e))?;
                }
                Written::Text(rows)
            }
            Kind::Xlsx => {
                let build = xlsx::build(self)?;
                use std::io::Write as _;
                tmp.file_mut()
                    .write_all(&build.bytes)
                    .map_err(|e| map_io_error(&target, e))?;
                Written::Xlsx(build)
            }
            Kind::Unsupported => unreachable!(),
        };

        #[cfg(test)]
        if self.fail_before_commit {
            // 模拟"临时文件已写完、替换前"失败：原文件必须毫发无损。
            return Err(WriteError::Internal("测试注入的保存失败".into()));
        }

        // 2) 覆盖已有文件前先备份（REQ-063）。
        let backup = if target.exists() {
            Some(atomic::backup(&target)?)
        } else {
            None
        };

        // 3) 原子替换。
        tmp.commit(&target)?;

        // 只有保存成功才清空撤销历史 / 改动（REQ-068）。
        let mut warnings = Vec::new();
        let rows_written = match written {
            Written::Text(rows) => {
                let len = rows.len();
                self.text_rows = rows;
                self.base_rows = vec![len];
                self.cols.truncate(1);
                if self.cols.is_empty() {
                    self.cols.push(0);
                }
                len
            }
            Written::Xlsx(build) => {
                self.base_rows = build.base_rows;
                self.appended.resize(self.base_rows.len(), Vec::new());
                warnings = build.warnings;
                build.rows_written
            }
        };
        self.path = target.clone();
        self.sheet = self.sheet.min(self.base_rows.len().saturating_sub(1));
        self.edits.clear();
        for a in &mut self.appended {
            a.clear();
        }
        self.undo.clear();

        Ok(SaveReport {
            target,
            backup,
            rows_written,
            warnings,
        })
    }

    fn spec(&self) -> delimited::Spec {
        delimited::Spec {
            enc: self.enc,
            delim: self.delim,
            crlf: self.crlf,
        }
    }

    /// 把文本文件的基准行 + 编辑 + 追加行合成最终要写入的行。
    fn materialize_delimited(&self) -> Vec<Vec<String>> {
        let sheet = 0usize;
        let base_len = self.base_rows.get(sheet).copied().unwrap_or(0);

        // (row, col) -> 新的字段值；一次分组，避免 O(行数 × 编辑数)。
        let mut by_row: HashMap<usize, Vec<(usize, &str)>> = HashMap::new();
        for (&(s, r, c), v) in &self.edits {
            if s == sheet {
                by_row.entry(r).or_default().push((c, v.as_str()));
            }
        }

        let mut out =
            Vec::with_capacity(base_len + self.appended.get(sheet).map(Vec::len).unwrap_or(0));
        for r in 0..base_len {
            let mut row = self.text_rows.get(r).cloned().unwrap_or_default();
            if let Some(changes) = by_row.get(&r) {
                for &(c, v) in changes {
                    if row.len() <= c {
                        row.resize(c + 1, String::new());
                    }
                    row[c] = v.to_string();
                }
            }
            out.push(row);
        }

        if let Some(appended) = self.appended.get(sheet) {
            for (i, fields) in appended.iter().enumerate() {
                let mut row = fields.clone();
                if let Some(changes) = by_row.get(&(base_len + i)) {
                    for &(c, v) in changes {
                        if row.len() <= c {
                            row.resize(c + 1, String::new());
                        }
                        row[c] = v.to_string();
                    }
                }
                out.push(row);
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(path: &Path) -> Result<Self, WriteError> {
        match kind_of(path) {
            Kind::Delimited => {
                let doc = Doc::open(path)
                    .map_err(|e| WriteError::Internal(format!("测试打开文件失败：{e}")))?;
                Ok(EditSession::new(&doc))
            }
            Kind::Xlsx => {
                let sheets = xlsx::load(path)?;
                let base_rows: Vec<usize> =
                    sheets.iter().map(|s| s.last_content_row as usize).collect();
                let cols: Vec<usize> = sheets
                    .iter()
                    .map(|s| {
                        s.cells
                            .keys()
                            .map(|&(_, c)| c as usize + 1)
                            .max()
                            .unwrap_or(0)
                    })
                    .collect();
                let base_rows = if base_rows.is_empty() {
                    vec![0]
                } else {
                    base_rows
                };
                let cols = if cols.is_empty() { vec![0] } else { cols };
                Ok(Self::assemble(
                    path.to_path_buf(),
                    Kind::Xlsx,
                    TextEnc::Utf8,
                    ',',
                    false,
                    false,
                    None,
                    0,
                    base_rows,
                    cols,
                    Vec::new(),
                ))
            }
            Kind::Unsupported => Ok(Self::assemble(
                path.to_path_buf(),
                Kind::Unsupported,
                TextEnc::Utf8,
                ',',
                false,
                false,
                None,
                0,
                vec![0],
                vec![0],
                Vec::new(),
            )),
        }
    }
}

enum Written {
    Text(Vec<Vec<String>>),
    Xlsx(xlsx::Build),
}

/// 目标文件带只读属性时直接拒绝：REQ-064 要求"只读文件保存失败且原文件不变"，
/// 不能依赖 Unix 下"目录可写就能 rename 覆盖文件"的行为。
fn ensure_target_writable(target: &Path) -> Result<(), WriteError> {
    if target.exists()
        && fs::metadata(target)
            .map(|m| m.permissions().readonly())
            .unwrap_or(false)
    {
        return Err(WriteError::Permission(format!(
            "文件是只读的，无法保存：{}。请去掉只读属性后重试；原文件未被修改",
            target.display()
        )));
    }
    Ok(())
}

fn kind_of(path: &Path) -> Kind {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "xlsx" => Kind::Xlsx,
        "xls" | "ods" => Kind::Unsupported,
        _ => Kind::Delimited,
    }
}

/// 判断换行风格，写回时保持一致（只用于换行符，不参与取数）。
///
/// 按**编码**扫描到第一个换行，不限制在前 8KB：首行超长或 UTF-16 的 CRLF
/// 文件不能被静默改成 LF。
fn detect_crlf(path: &Path, enc: TextEnc) -> bool {
    #[cfg(test)]
    CRLF_SCANS.with(|c| c.set(c.get() + 1));

    let Ok(mut file) = File::open(path) else {
        return cfg!(windows);
    };
    // 按块读到第一个换行为止；不要整读大文件（xlsx / 只读会话根本不会调用）。
    let mut buf = [0u8; 64 * 1024];
    let mut carry: Vec<u8> = Vec::with_capacity(4);
    let mut base = 0usize; // carry[0] 在文件中的绝对偏移
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return cfg!(windows),
        };
        let mut data = Vec::with_capacity(carry.len() + n);
        data.extend_from_slice(&carry);
        data.extend_from_slice(&buf[..n]);
        if let Some(result) = find_newline(&data, base, enc) {
            return result;
        }
        // 保留 4 字节，保证跨块换行与 UTF-16 双字节判定不断裂。
        let keep = data.len().min(4);
        base += data.len() - keep;
        carry.clear();
        carry.extend_from_slice(&data[data.len() - keep..]);
    }
    cfg!(windows)
}

/// 在 `data`（起始绝对偏移 `base`）里找第一个换行；`Some(true)`=CRLF。
fn find_newline(data: &[u8], base: usize, enc: TextEnc) -> Option<bool> {
    match enc {
        TextEnc::Utf16Le => {
            for i in 0..data.len().saturating_sub(1) {
                if (base + i) % 2 == 0 && data[i] == b'\n' && data[i + 1] == 0 {
                    return Some(if i >= 2 {
                        data[i - 2] == b'\r' && data[i - 1] == 0
                    } else {
                        false
                    });
                }
            }
            None
        }
        TextEnc::Utf16Be => {
            for i in 0..data.len().saturating_sub(1) {
                if (base + i) % 2 == 0 && data[i] == 0 && data[i + 1] == b'\n' {
                    return Some(if i >= 2 {
                        data[i - 2] == 0 && data[i - 1] == b'\r'
                    } else {
                        false
                    });
                }
            }
            None
        }
        _ => {
            for (i, &b) in data.iter().enumerate() {
                if b == b'\n' {
                    return Some(i > 0 && data[i - 1] == b'\r');
                }
            }
            None
        }
    }
}

#[cfg(test)]
thread_local! {
    static CRLF_SCANS: std::cell::Cell<usize> = std::cell::Cell::new(0);
}

/// 测试用：本线程调用 `detect_crlf` 的次数（正向对照靠它）。
#[cfg(test)]
fn crlf_scan_count() -> usize {
    CRLF_SCANS.with(|c| c.get())
}

/// Excel 风格列名（0 -> A）。
pub(crate) fn col_name(mut col: usize) -> String {
    let mut buf = Vec::new();
    loop {
        buf.push((b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    buf.iter().rev().collect()
}

fn map_io_error(path: &Path, e: std::io::Error) -> WriteError {
    use std::io::ErrorKind;
    let code = e.raw_os_error();
    // Windows: ERROR_SHARING_VIOLATION(32) / ERROR_LOCK_VIOLATION(33) —— 被 Excel 占用；
    // 1224 = ERROR_USER_MAPPED_FILE —— 本进程的 mmap 还没释放（保存前必须 unmap Doc）。
    if matches!(code, Some(32) | Some(33) | Some(1224)) {
        return WriteError::Permission(format!(
            "文件正被占用，请关闭后重试；原文件未被修改（{}）",
            path.display()
        ));
    }
    if e.kind() == ErrorKind::PermissionDenied || is_read_only(code) {
        return WriteError::Permission(format!(
            "没有写入权限：{}。请检查文件或目录是否只读后重试；原文件未被修改",
            path.display()
        ));
    }
    if e.kind() == ErrorKind::NotFound || matches!(code, Some(2) | Some(3)) {
        return WriteError::WriteFailed(format!(
            "找不到目标路径：{}。请确认目录是否仍然存在",
            path.display()
        ));
    }
    if is_disk_full(code) {
        return WriteError::WriteFailed(format!(
            "磁盘空间不足，无法写入 {}；原文件未被修改",
            path.display()
        ));
    }
    let detail = match code {
        Some(c) => format!("系统错误码 {c}"),
        None => "未知系统错误".to_string(),
    };
    WriteError::WriteFailed(format!(
        "无法写入 {}（{detail}）；原文件未被修改",
        path.display()
    ))
}

fn is_read_only(code: Option<i32>) -> bool {
    // Unix: EACCES(13) / EPERM(1) / EROFS(30)；Windows: ERROR_ACCESS_DENIED(5)
    matches!(code, Some(1) | Some(5) | Some(13) | Some(30))
}

fn is_disk_full(code: Option<i32>) -> bool {
    // Unix: ENOSPC(28) / EDQUOT(122)；Windows: ERROR_DISK_FULL(112) / ERROR_HANDLE_DISK_FULL(39)
    matches!(code, Some(28) | Some(112) | Some(39) | Some(122))
}

#[cfg(test)]
#[test]
fn col_names_match_excel() {
    assert_eq!(col_name(0), "A");
    assert_eq!(col_name(1), "B");
    assert_eq!(col_name(25), "Z");
    assert_eq!(col_name(26), "AA");
    assert_eq!(col_name(27), "AB");
    assert_eq!(col_name(701), "ZZ");
    assert_eq!(col_name(702), "AAA");
}
