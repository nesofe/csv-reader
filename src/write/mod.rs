//! write：编辑会话与写回。归属 `dev-write`。
//!
//! 设计约束（见 docs/CONTRACT.md）：本模块**只能通过 `Doc` 的公开 API 取数**，
//! 不许碰 core 的私有字段，也不许改 `src/core/**`。
//! 因此写回 = 用 `page()` 分块读全量 + 重写到新文件，再原子替换。
//!
//! 当前状态（lead 搭的骨架）：全是 `todo!()`，归属 `dev-write` 实现。
//! 需求见 REQ.md：REQ-060 ~ REQ-068（编辑范围、备份、失败不丢数据、只读阈值）、
//! REQ-070（xls/ods 只读）、REQ-067（xlsx 写回保留什么）。

use std::path::{Path, PathBuf};

use crate::core::Doc;

#[derive(Debug)]
pub enum WriteError {
    /// 该格式不支持保存（xls / ods，见 REQ-070）
    NotSupported(String),
    /// 文件被占用 / 无权限 / 只读
    Permission(String),
    /// 写盘失败（磁盘满等）
    WriteFailed(String),
    Internal(String),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::NotSupported(m) => write!(f, "{m}"),
            WriteError::Permission(m) => write!(f, "{m}"),
            WriteError::WriteFailed(m) => write!(f, "保存失败：{m}"),
            WriteError::Internal(m) => write!(f, "内部错误：{m}"),
        }
    }
}

/// 一次保存的结果，供 UI 提示与 selftest 使用。
#[derive(Debug, Clone)]
pub struct SaveReport {
    pub target: PathBuf,
    /// 备份文件路径；首次保存或无备份时为 None
    pub backup: Option<PathBuf>,
    pub rows_written: usize,
}

/// 编辑会话：持有一份"待写入的改动"，不立刻碰磁盘。
///
/// 职责边界：
/// - `Ctrl+Z` 只回退 `set_cell` / `append_row`（REQ-068），保存后清空历史；
/// - 备份是文件级灾难恢复，**不是**撤销链的一层（§8 明确不做）。
pub struct EditSession {
    pub _doc_rows: usize,
}

impl EditSession {
    pub fn new(doc: &Doc) -> Self {
        let _ = doc;
        todo!("dev-write: 基于 Doc 建编辑会话")
    }

    /// 改一个单元格的值。越界应返回错误而不是 panic。
    pub fn set_cell(&mut self, row: usize, col: usize, value: String) -> Result<(), WriteError> {
        let _ = (row, col, value);
        todo!("dev-write: REQ-060/061")
    }

    /// 末尾追加一行（追加到最后一个有内容的行之后，忽略末尾空行，REQ-066）。
    pub fn append_row(&mut self, fields: Vec<String>) -> Result<(), WriteError> {
        let _ = fields;
        todo!("dev-write: REQ-066")
    }

    /// 撤销上一次编辑操作。没有可撤销项时返回 false。
    pub fn undo(&mut self) -> bool {
        todo!("dev-write: REQ-068")
    }

    pub fn dirty(&self) -> bool {
        todo!("dev-write: 是否有未保存改动")
    }

    /// 保存。`target == None` 表示覆盖原文件（保存前先做 `.bak-时间戳` 备份）。
    ///
    /// 实现要求：
    /// 1. 先写临时文件，再原子替换 —— 禁止原地覆写（写一半断电会毁原文件）；
    /// 2. 保存失败时**不动原文件**，改动保留在会话里（REQ-064）；
    /// 3. csv/tsv/txt 按打开时的编码写回（REQ-034）；
    /// 4. xlsx 保留值 / sheet 名与顺序 / 单元格类型 / 日期 number_format / 文本 `007` 不退化（REQ-067）；
    /// 5. xls / ods 直接返回 `NotSupported`（REQ-070）。
    pub fn save(&mut self, target: Option<&Path>) -> Result<SaveReport, WriteError> {
        let _ = target;
        todo!("dev-write: REQ-063/064/067/070")
    }
}
