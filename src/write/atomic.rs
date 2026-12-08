//! 原子写盘与备份。
//!
//! 顺序固定为：同目录临时文件 → 写完整 → `fsync` → 备份原文件 → `rename` 覆盖。
//! 任何一步失败都只删临时文件，绝不原地写目标文件（REQ-064）。

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{map_io_error, WriteError};

/// REQ-063：最多保留最近 5 个备份。
pub(crate) const BACKUP_KEEP: usize = 5;

/// 同目录临时文件。只有 `commit()` 成功，目标路径才会出现新内容。
pub(crate) struct TempFile {
    path: PathBuf,
    file: Option<File>,
    committed: bool,
}

impl TempFile {
    pub(crate) fn create_near(target: &Path) -> Result<TempFile, WriteError> {
        let dir = match target.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let pid = std::process::id();
        let mut last_err: Option<io::Error> = None;
        for attempt in 0..64u32 {
            let path = dir.join(format!(".csv-reader-{pid}-{nanos}-{attempt}.tmp"));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok(TempFile {
                        path,
                        file: Some(file),
                        committed: false,
                    })
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    last_err = Some(e);
                }
                Err(e) => return Err(map_io_error(target, e)),
            }
        }
        Err(WriteError::WriteFailed(format!(
            "无法在 {} 所在目录创建临时文件：{}",
            target.display(),
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "文件名冲突".into())
        )))
    }

    pub(crate) fn file_mut(&mut self) -> &mut File {
        self.file
            .as_mut()
            .expect("TempFile 在 commit 之前始终持有文件句柄")
    }

    /// fsync 后原子替换目标文件。
    pub(crate) fn commit(mut self, target: &Path) -> Result<(), WriteError> {
        if let Some(file) = self.file.take() {
            file.sync_all().map_err(|e| map_io_error(target, e))?;
            drop(file);
        }
        // 覆盖已有文件时沿用它的权限位，避免保存后权限悄悄变了。
        if let Ok(meta) = fs::metadata(target) {
            let _ = fs::set_permissions(&self.path, meta.permissions());
        }
        fs::rename(&self.path, target).map_err(|e| map_rename_error(target, e))?;
        self.committed = true;
        sync_parent(target);
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.committed {
            drop(self.file.take());
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 覆盖保存前把原文件复制成 `原名.bak-YYYYMMDD-HHMMSS`，并只保留最近 5 个。
pub(crate) fn backup(target: &Path) -> Result<PathBuf, WriteError> {
    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let file_name = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .ok_or_else(|| WriteError::Internal(format!("无法从 {} 取得文件名", target.display())))?;
    let prefix = format!("{file_name}.bak-");

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // 同一秒内连续保存时把时间戳往后挪，保证不覆盖已有备份、文件名仍符合格式。
    let mut chosen = None;
    for offset in 0..300i64 {
        let candidate = dir.join(format!("{prefix}{}", format_stamp(now + offset)));
        if !candidate.exists() {
            chosen = Some(candidate);
            break;
        }
    }
    let backup = chosen.ok_or_else(|| {
        WriteError::Internal("无法生成不重复的备份文件名（同一秒内保存过于频繁）".into())
    })?;

    fs::copy(target, &backup).map_err(|e| map_io_error(target, e))?;
    // 备份也要落盘，否则断电后可能拿到半截备份。失败不阻断保存（备份是额外保险）。
    if let Ok(f) = OpenOptions::new().write(true).open(&backup) {
        let _ = f.sync_all();
    }
    prune(target);
    Ok(backup)
}

/// 目录里只保留最近 `BACKUP_KEEP` 个 `原名.bak-*`。
pub(crate) fn prune(target: &Path) {
    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let file_name = match target.file_name() {
        Some(s) => s.to_string_lossy().into_owned(),
        None => return,
    };
    let prefix = format!("{file_name}.bak-");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut backups: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(&prefix) else {
            continue;
        };
        // 只认 YYYYMMDD-HHMMSS 开头的备份，避免误删用户自己的文件。
        let bytes = rest.as_bytes();
        if bytes.len() >= 15 && bytes[..15].iter().all(|b| b.is_ascii_digit() || *b == b'-') {
            backups.push((name, entry.path()));
        }
    }
    backups.sort_by(|a, b| a.0.cmp(&b.0));
    while backups.len() > BACKUP_KEEP {
        let (_, old) = backups.remove(0);
        let _ = fs::remove_file(old);
    }
}

fn map_rename_error(target: &Path, e: io::Error) -> WriteError {
    use std::io::ErrorKind;
    let code = e.raw_os_error();
    // Windows: ERROR_SHARING_VIOLATION(32) / ERROR_LOCK_VIOLATION(33) —— 被 Excel 占用；
    // 1224 = ERROR_USER_MAPPED_FILE —— 本进程的 mmap 还没释放（调用方漏了 unmap）。
    if matches!(code, Some(32) | Some(33) | Some(1224)) {
        return WriteError::Permission(format!(
            "文件正被占用，请关闭后重试；原文件未被修改（{}）",
            target.display()
        ));
    }
    // Windows ERROR_ACCESS_DENIED(5) 在 rename 阶段通常也是被占用 / 映射未释放，
    // 或只读属性（已在 ensure_target_writable 提前拦掉）。一律给人话，不抛内部错误。
    if matches!(code, Some(5) | Some(1) | Some(13)) || e.kind() == ErrorKind::PermissionDenied {
        return WriteError::Permission(format!(
            "文件正被占用或没有写入权限，请关闭后重试；原文件未被修改（{}）",
            target.display()
        ));
    }
    if e.kind() == ErrorKind::NotFound || matches!(code, Some(2) | Some(3)) {
        return WriteError::WriteFailed(format!(
            "找不到目标路径：{}。请确认目录是否仍然存在",
            target.display()
        ));
    }
    // 兜底不拼 OS 英文原文，保证中文界面（REQ-012）。
    let detail = match code {
        Some(c) => format!("系统错误码 {c}"),
        None => "未知系统错误".to_string(),
    };
    WriteError::WriteFailed(format!(
        "无法替换 {}（{detail}）；原文件未被修改",
        target.display()
    ))
}

#[cfg(unix)]
fn sync_parent(target: &Path) {
    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent(_target: &Path) {}

/// 把 Unix 秒数格式化成 UTC 的 `YYYYMMDD-HHMMSS`。
fn format_stamp(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        y,
        m,
        d,
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// Howard Hinnant 的 civil_from_days。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
#[test]
fn stamp_format_is_fixed_width() {
    // 2026-01-08 14:30:22 UTC = 1767882622
    assert_eq!(format_stamp(1_767_882_622), "20260108-143022");
    // 1970-01-01 00:00:00 UTC
    assert_eq!(format_stamp(0), "19700101-000000");
}

#[cfg(test)]
#[test]
fn occupied_error_codes_are_permission_with_human_message() {
    for code in [5i32, 32, 33, 1224] {
        let err = map_rename_error(
            Path::new("C:/tmp/a.xlsx"),
            io::Error::from_raw_os_error(code),
        );
        assert!(
            matches!(err, WriteError::Permission(_)),
            "错误码 {code} 必须映射为 Permission（不能是内部错误），实际 {err:?}"
        );
        let text = err.to_string();
        assert!(
            text.contains("占用") && text.contains("关闭后重试"),
            "错误码 {code} 的文案应是「文件正被占用，请关闭后重试」，实际：{text}"
        );
    }
}

#[cfg(test)]
#[test]
fn fallback_errors_do_not_leak_english_os_text() {
    for code in [2i32, 3, 145] {
        let err = map_rename_error(
            Path::new("C:/tmp/a.xlsx"),
            io::Error::from_raw_os_error(code),
        );
        let text = err.to_string();
        assert!(!text.contains("os error"), "错误码 {code} 泄漏英文：{text}");
        assert!(!text.is_empty());
    }
    // 2/3 是"找不到路径"，应给中文提示
    for code in [2i32, 3] {
        let text = map_rename_error(
            Path::new("C:/tmp/a.xlsx"),
            io::Error::from_raw_os_error(code),
        )
        .to_string();
        assert!(text.contains("找不到目标路径"), "错误码 {code}：{text}");
    }
    // 145 走兜底，也应该只有中文 + 错误码
    let text = map_rename_error(
        Path::new("C:/tmp/a.xlsx"),
        io::Error::from_raw_os_error(145),
    )
    .to_string();
    assert!(text.contains("系统错误码 145"), "{text}");
}
