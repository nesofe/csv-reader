//! `src/write` 的单元测试。
//!
//! 重点不是覆盖率，而是**证明不会毁文件**：
//! - 成功保存：备份存在，且字节/哈希等于保存前原文件；
//! - 保存失败（权限不足 / 注入失败）：原文件字节/哈希一字节不变，改动仍在会话里；
//! - 编码、追加位置、撤销范围、xlsx 类型保持。

use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use calamine::{Data, Reader, Xlsx};
use rust_xlsxwriter::{ExcelDateTime, Format, Workbook};

use super::{EditSession, WriteError};
use crate::core::Doc;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Tmp {
    dir: PathBuf,
}

impl Tmp {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "csv-reader-f5f6-{}-{tag}-{nanos}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("创建测试目录");
        Tmp { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
}

fn csv_session(path: &Path) -> EditSession {
    let doc = Doc::open(path).expect("打开 csv");
    EditSession::new(&doc)
}

#[cfg(unix)]
fn sha256(path: &Path) -> Option<String> {
    let out = Command::new("sha256sum").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(text.split_whitespace().next()?.to_string())
}

#[cfg(not(unix))]
fn sha256(_path: &Path) -> Option<String> {
    None
}

fn log_hash(label: &str, path: &Path) {
    if let Some(h) = sha256(path) {
        println!("[sha256] {label:<12} {}  {}", h, path.display());
    }
}

fn assert_same_bytes(a: &[u8], b: &[u8], what: &str) {
    assert!(
        a == b,
        "{what}：字节不一致（左 {} 字节，右 {} 字节）",
        a.len(),
        b.len()
    );
}

fn count_backups(dir: &Path, original: &str) -> usize {
    let prefix = format!("{original}.bak-");
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .count()
}

// ---------------------------------------------------------------------------
// 原子替换 / 备份（REQ-063 / REQ-064）
// ---------------------------------------------------------------------------

#[test]
fn save_backs_up_original_and_replaces_atomically() {
    let tmp = Tmp::new("atomic");
    let path = tmp.path("data.csv");
    let before = b"name,city\nAlice,Beijing\nBob,Shanghai\n".to_vec();
    write(&path, &before);

    let reference = tmp.path("before.reference");
    write(&reference, &before);
    log_hash("before", &reference);

    let mut s = csv_session(&path);
    s.set_cell(1, 1, "广州".into()).unwrap();
    let report = s.save(None).unwrap();

    let backup = report.backup.clone().expect("覆盖保存必须有备份");
    assert!(backup.exists(), "备份文件不存在：{}", backup.display());
    assert_same_bytes(
        &fs::read(&backup).unwrap(),
        &before,
        "备份必须等于保存前原文件",
    );
    log_hash("backup", &backup);
    log_hash("after", &path);
    assert_eq!(sha256(&backup), sha256(&reference), "备份 sha256 必须一致");

    let doc = Doc::open(&path).unwrap();
    assert_eq!(doc.cell_raw(1, 1).as_deref(), Some("广州"));
    assert_eq!(report.rows_written, 3);
    assert!(!s.dirty(), "保存成功后会话应干净");
    assert_eq!(
        fs::read_dir(&tmp.dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count(),
        0,
        "保存成功后不应残留临时文件"
    );
}

#[test]
fn semicolon_delimiter_roundtrips() {
    let tmp = Tmp::new("semi");
    let path = tmp.path("data.csv");
    write(&path, b"a;b\n1;2\n");
    assert_eq!(Doc::open(&path).unwrap().col_count(), 2);

    let mut s = csv_session(&path);
    s.set_cell(1, 1, "3;4".into()).unwrap();
    s.save(None).unwrap();

    let doc = Doc::open(&path).unwrap();
    assert_eq!(doc.delimiter(), Some(';'));
    assert_eq!(doc.cell_raw(1, 1).as_deref(), Some("3;4"));
}

#[test]
fn save_as_without_changes_copies_file() {
    let tmp = Tmp::new("copy");
    let path = tmp.path("data.csv");
    let before = b"a,b\n1,2\n".to_vec();
    write(&path, &before);

    let other = tmp.path("copy.csv");
    let mut s = csv_session(&path);
    let report = s.save(Some(&other)).unwrap();
    assert!(report.backup.is_none());
    assert_same_bytes(
        &fs::read(&other).unwrap(),
        &before,
        "无改动另存为应原样复制",
    );
    assert_same_bytes(&fs::read(&path).unwrap(), &before, "原文件不得改变");
}

#[test]
fn save_as_writes_new_path_and_leaves_original_untouched() {
    let tmp = Tmp::new("saveas");
    let path = tmp.path("data.csv");
    let before = b"a,b\n1,2\n".to_vec();
    write(&path, &before);

    let other = tmp.path("escape.csv");
    let mut s = csv_session(&path);
    s.set_cell(1, 0, "9".into()).unwrap();
    let report = s.save(Some(&other)).unwrap();

    assert_same_bytes(&fs::read(&path).unwrap(), &before, "另存为不能动原文件");
    assert!(report.backup.is_none(), "另存到新路径不应产生备份");
    let doc = Doc::open(&other).unwrap();
    assert_eq!(doc.cell_raw(1, 0).as_deref(), Some("9"));
    assert_eq!(s.path(), other.as_path(), "另存为后目标应更新");
}

#[test]
fn six_saves_keep_only_five_backups() {
    let tmp = Tmp::new("prune");
    let path = tmp.path("data.csv");
    write(&path, b"a,b\n1,2\n");

    let mut s = csv_session(&path);
    for i in 0..6 {
        s.set_cell(1, 1, i.to_string()).unwrap();
        s.save(None).unwrap();
    }
    let backups: Vec<PathBuf> = fs::read_dir(&tmp.dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with("data.csv.bak-"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(backups.len(), 5, "REQ-063：只保留最近 5 个备份");
    for (i, b) in backups.iter().enumerate() {
        // 备份名按 REQ-063 是 `data.csv.bak-时间戳`，扩展名已不是 .csv；
        // 内容是否仍可被本程序解析，用临时改回 .csv 的方式验证。
        let check = tmp.path(&format!("check-{i}.csv"));
        fs::copy(b, &check).unwrap();
        assert!(
            Doc::open(&check).is_ok(),
            "备份内容应能被本程序正常打开：{}",
            b.display()
        );
    }
}

#[test]
fn failed_save_keeps_original_bytes_and_pending_edits() {
    let tmp = Tmp::new("inject");
    let path = tmp.path("data.csv");
    let before = b"a,b\n1,2\n3,4\n".to_vec();
    write(&path, &before);

    let reference = tmp.path("before.reference");
    write(&reference, &before);
    log_hash("before", &reference);

    let mut s = csv_session(&path);
    s.set_cell(1, 1, "X".into()).unwrap();
    // 模拟"临时文件已写完、替换前"失败
    s.fail_before_commit = true;
    let err = s.save(None).unwrap_err();
    log_hash("after-fail", &path);
    assert!(
        matches!(err, WriteError::Internal(_)),
        "期望注入失败，实际 {err:?}"
    );
    assert_same_bytes(&fs::read(&path).unwrap(), &before, "失败后原文件不得改变");
    assert_eq!(
        sha256(&reference),
        sha256(&path),
        "失败后原文件 sha256 必须一致"
    );
    assert!(s.dirty(), "失败后改动必须保留在会话里");
    assert_eq!(s.edited_cell(1, 1), Some("X"));

    // 临时文件不能残留
    let tmp_left: Vec<String> = fs::read_dir(&tmp.dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(tmp_left.is_empty(), "临时文件残留：{tmp_left:?}");

    // 恢复后再保存应成功，证明改动没丢
    s.fail_before_commit = false;
    s.save(None).unwrap();
    let doc = Doc::open(&path).unwrap();
    assert_eq!(doc.cell_raw(1, 1).as_deref(), Some("X"));
}

#[cfg(unix)]
#[test]
fn read_only_file_returns_permission_and_keeps_original() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = Tmp::new("rofile");
    let path = tmp.path("data.csv");
    let before = b"a,b\n1,2\n".to_vec();
    write(&path, &before);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();

    let mut s = csv_session(&path);
    s.set_cell(1, 0, "9".into()).unwrap();
    match s.save(None) {
        Err(WriteError::Permission(_)) => {}
        other => panic!("只读文件应返回 Permission，实际 {other:?}"),
    }
    assert_same_bytes(&fs::read(&path).unwrap(), &before, "只读文件不得被修改");
}

#[cfg(unix)]
#[test]
fn read_only_directory_returns_permission_and_keeps_original() {
    use std::os::unix::fs::PermissionsExt;

    // root 无视目录权限，跳过
    if Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
    {
        return;
    }

    let tmp = Tmp::new("perm");
    let path = tmp.path("data.csv");
    let before = b"a,b\n1,2\n".to_vec();
    write(&path, &before);

    let mut s = csv_session(&path);
    s.set_cell(1, 0, "9".into()).unwrap();

    fs::set_permissions(&tmp.dir, fs::Permissions::from_mode(0o555)).unwrap();
    let result = s.save(None);
    fs::set_permissions(&tmp.dir, fs::Permissions::from_mode(0o755)).unwrap();

    match result {
        Err(WriteError::Permission(_)) => {}
        other => panic!("只读目录应返回 Permission，实际 {other:?}"),
    }
    assert_same_bytes(
        &fs::read(&path).unwrap(),
        &before,
        "无写权限时原文件不得改变",
    );
    assert!(s.dirty(), "失败后改动必须保留");
}

// ---------------------------------------------------------------------------
// 编码（REQ-034）
// ---------------------------------------------------------------------------

#[test]
fn gbk_file_saves_back_as_gbk() {
    let tmp = Tmp::new("gbk");
    let path = tmp.path("gbk.csv");
    let (gbk_bytes, _, had) = encoding_rs::GBK.encode("姓名,城市\n张三,北京\n");
    assert!(!had);
    write(&path, &gbk_bytes);

    let doc = Doc::open(&path).unwrap();
    assert_eq!(doc.encoding(), "GBK");
    let mut s = EditSession::new(&doc);
    s.set_cell(1, 1, "上海".into()).unwrap();
    s.save(None).unwrap();

    let after = fs::read(&path).unwrap();
    assert!(
        std::str::from_utf8(&after).is_err(),
        "GBK 文件保存后不应变成 UTF-8"
    );
    let (shanghai, _, _) = encoding_rs::GBK.encode("上海");
    assert!(
        after.windows(shanghai.len()).any(|w| w == &shanghai[..]),
        "保存结果里应有 GBK 字节的「上海」"
    );
    let (shanghai_utf8, _, _) = encoding_rs::UTF_8.encode("上海");
    assert!(
        !after
            .windows(shanghai_utf8.len())
            .any(|w| w == &shanghai_utf8[..]),
        "保存结果里不应出现 UTF-8 字节的「上海」"
    );

    let doc = Doc::open(&path).unwrap();
    assert_eq!(doc.encoding(), "GBK");
    assert_eq!(doc.cell_raw(1, 1).as_deref(), Some("上海"));
}

#[test]
fn utf8_bom_is_preserved_and_not_doubled() {
    let tmp = Tmp::new("bom");
    let path = tmp.path("bom.csv");
    let mut content = vec![0xEF, 0xBB, 0xBF];
    content.extend_from_slice("a,b\n1,2\n".as_bytes());
    write(&path, &content);

    let mut s = csv_session(&path);
    s.set_cell(1, 1, "9".into()).unwrap();
    s.save(None).unwrap();

    let after = fs::read(&path).unwrap();
    assert!(after.starts_with(&[0xEF, 0xBB, 0xBF]));
    assert!(
        !after[3..].starts_with(&[0xEF, 0xBB, 0xBF]),
        "BOM 不应写两遍"
    );
    assert_eq!(Doc::open(&path).unwrap().encoding(), "UTF-8 BOM");
}

#[test]
fn quoting_roundtrips_through_core_parser() {
    let tmp = Tmp::new("quote");
    let path = tmp.path("q.csv");
    write(&path, b"a,b\n\"x,y\",\"he said \"\"hi\"\"\"\n");
    assert_eq!(
        Doc::open(&path).unwrap().cell_raw(1, 0).as_deref(),
        Some("x,y")
    );

    let mut s = csv_session(&path);
    s.set_cell(1, 0, "p,q\"r".into()).unwrap();
    s.save(None).unwrap();

    let doc = Doc::open(&path).unwrap();
    assert_eq!(doc.cell_raw(1, 0).as_deref(), Some("p,q\"r"));
}

// ---------------------------------------------------------------------------
// 追加行与撤销（REQ-066 / REQ-068）
// ---------------------------------------------------------------------------

#[test]
fn append_goes_after_last_content_and_ignores_trailing_blank_lines() {
    let tmp = Tmp::new("append");
    let path = tmp.path("data.csv");
    // 3 行内容 + 3 个末尾空行。用原始字节证明样本确实带空行，
    // 不依赖 core 的 row_count 口径（新 core 已按 REQ-066 不计末尾空行）。
    write(&path, b"a,b\n1,2\n3,4\n\n\n\n");
    assert_eq!(
        fs::read(&path)
            .unwrap()
            .iter()
            .filter(|&&b| b == b'\n')
            .count(),
        6,
        "样本应为 3 行内容 + 3 个末尾空行"
    );

    let doc = Doc::open(&path).unwrap();
    let mut s = EditSession::new(&doc);
    assert_eq!(s.row_count(), 3, "末尾空行不应算内容行");

    s.append_row(vec!["5".into(), "6".into()]).unwrap();
    assert_eq!(s.row_count(), 4);
    s.set_cell(3, 0, "7".into()).unwrap(); // 追加行也可编辑
    let report = s.save(None).unwrap();
    assert_eq!(report.rows_written, 4);

    // 保存结果必须恰好 4 行、无末尾空行，追加行紧跟最后内容行。
    assert_eq!(fs::read(&path).unwrap(), b"a,b\n1,2\n3,4\n7,6\n");
    let doc = Doc::open(&path).unwrap();
    assert_eq!(doc.row_count(), 4, "末尾空行不应写回");
    assert_eq!(doc.page(3, 1)[0], vec!["7".to_string(), "6".to_string()]);
}

#[test]
fn undo_only_covers_set_cell_and_append_and_clears_after_save() {
    let tmp = Tmp::new("undo");
    let path = tmp.path("data.csv");
    write(&path, b"a,b\n1,2\n3,4\n");

    let mut s = csv_session(&path);
    for (r, c, v) in [(0usize, 1usize, "x"), (1, 1, "y"), (2, 1, "z")] {
        s.set_cell(r, c, v.into()).unwrap();
    }
    assert!(s.dirty());
    for _ in 0..3 {
        assert!(s.undo());
    }
    assert!(!s.undo(), "没有可撤销项时返回 false");
    assert!(!s.dirty());
    assert_eq!(s.edited_cell(0, 1), None);

    s.append_row(vec!["5".into(), "6".into()]).unwrap();
    assert_eq!(s.row_count(), 3 + 1);
    assert!(s.undo());
    assert_eq!(s.row_count(), 3, "撤销追加行后总行数回到追加前");

    s.set_cell(0, 1, "q".into()).unwrap();
    s.save(None).unwrap();
    assert!(!s.undo(), "保存后撤销历史应清空（REQ-068）");
    let n = count_backups(&tmp.dir, "data.csv");
    assert_eq!(n, 1);
    assert!(!s.undo());
    assert_eq!(count_backups(&tmp.dir, "data.csv"), n, "撤销不得动 .bak");
}

#[test]
fn out_of_bounds_cell_returns_bad_address_not_panic() {
    let tmp = Tmp::new("bounds");
    let path = tmp.path("data.csv");
    write(&path, b"a,b\n1,2\n");

    let mut s = csv_session(&path);
    assert!(matches!(
        s.set_cell(2, 0, "x".into()),
        Err(WriteError::BadAddress(_))
    ));
    assert!(matches!(
        s.set_cell(0, 2, "x".into()),
        Err(WriteError::BadAddress(_))
    ));
    assert!(matches!(
        s.set_cell(usize::MAX, usize::MAX, "x".into()),
        Err(WriteError::BadAddress(_))
    ));
    assert!(!s.dirty());
}

// ---------------------------------------------------------------------------
// xlsx（REQ-067 / REQ-070）
// ---------------------------------------------------------------------------

fn make_xlsx(path: &Path) {
    let mut wb = Workbook::new();
    let ws = wb.add_worksheet();
    ws.set_name("数据").unwrap();
    ws.write_string(0, 0, "007").unwrap();
    ws.write_number(0, 1, 42.0).unwrap();
    let date_fmt = Format::new().set_num_format("yyyy-mm-dd");
    ws.write_datetime_with_format(
        0,
        2,
        ExcelDateTime::from_ymd(2026, 1, 8).unwrap(),
        &date_fmt,
    )
    .unwrap();
    ws.write_boolean(0, 3, true).unwrap();
    ws.write_string(0, 4, "北京").unwrap();
    ws.write_string(1, 0, "第二行").unwrap();
    ws.write_number(1, 1, 3.5).unwrap();

    let ws2 = wb.add_worksheet();
    ws2.set_name("汇总").unwrap();
    ws2.write_number(0, 0, 2.5).unwrap();

    let ws3 = wb.add_worksheet();
    ws3.set_name("第三张").unwrap();
    ws3.write_string(0, 0, "x").unwrap();
    wb.save(path).unwrap();
}

fn open_xlsx(path: &Path) -> Xlsx<BufReader<fs::File>> {
    Xlsx::new(BufReader::new(fs::File::open(path).unwrap())).unwrap()
}

#[test]
fn xlsx_roundtrip_keeps_types_dates_sheets_and_007() {
    let tmp = Tmp::new("xlsx");
    let path = tmp.path("book.xlsx");
    make_xlsx(&path);
    let before = fs::read(&path).unwrap();
    let reference = tmp.path("before.reference");
    write(&reference, &before);
    log_hash("xlsx-before", &reference);

    let mut s = EditSession::new_for_test(&path).unwrap();
    s.set_cell(0, 0, "008".into()).unwrap(); // 原文本 -> 仍是文本
    s.set_cell(0, 1, "43".into()).unwrap(); // 原数字 -> 仍是数字
    let report = s.save(None).unwrap();

    let backup = report.backup.clone().expect("xlsx 覆盖保存必须有备份");
    assert_same_bytes(
        &fs::read(&backup).unwrap(),
        &before,
        "xlsx 备份必须等于原文件",
    );
    log_hash("xlsx-backup", &backup);
    log_hash("xlsx-after", &path);
    assert_eq!(
        sha256(&backup),
        sha256(&reference),
        "xlsx 备份 sha256 必须一致"
    );

    let mut wb = open_xlsx(&path);
    assert_eq!(
        wb.sheet_names(),
        vec!["数据", "汇总", "第三张"],
        "sheet 名与顺序不变"
    );
    let range = wb.worksheet_range("数据").unwrap();
    let start = range.start().unwrap();
    assert_eq!(start, (0, 0));
    assert_eq!(range.get((0, 0)), Some(&Data::String("008".into())));
    assert_eq!(range.get((0, 1)), Some(&Data::Float(43.0)));
    assert!(
        matches!(range.get((0, 2)), Some(Data::DateTime(_))),
        "日期不能退化成序列号：{:?}",
        range.get((0, 2))
    );
    assert_eq!(range.get((0, 3)), Some(&Data::Bool(true)));
    assert_eq!(range.get((0, 4)), Some(&Data::String("北京".into())));
    assert_eq!(range.get((1, 1)), Some(&Data::Float(3.5)));

    let styles = wb.worksheet_style("数据").unwrap();
    let code = styles
        .get((0, 2))
        .and_then(|s| s.number_format.as_ref())
        .map(|f| f.format_code.clone())
        .expect("日期单元格必须带 number_format");
    assert!(
        code.contains('y') || code.contains('m') || code.contains('d'),
        "日期 number_format 丢失：{code}"
    );

    assert_eq!(
        wb.worksheet_range("汇总").unwrap().get((0, 0)),
        Some(&Data::Float(2.5))
    );
    assert_eq!(
        wb.worksheet_range("第三张").unwrap().get((0, 0)),
        Some(&Data::String("x".into()))
    );
}

#[test]
fn xlsx_append_row_keeps_leading_zero_text() {
    let tmp = Tmp::new("xlsxappend");
    let path = tmp.path("book.xlsx");
    make_xlsx(&path);

    let mut s = EditSession::new_for_test(&path).unwrap();
    s.append_row(vec!["新行".into(), "007".into(), "5".into()])
        .unwrap();
    s.set_cell(2, 0, "改过".into()).unwrap();
    s.save(None).unwrap();

    let mut wb = open_xlsx(&path);
    let range = wb.worksheet_range("数据").unwrap();
    assert_eq!(range.get((2, 0)), Some(&Data::String("改过".into())));
    assert_eq!(
        range.get((2, 1)),
        Some(&Data::String("007".into())),
        "追加行里的 007 仍必须是文本"
    );
    assert_eq!(range.get((2, 2)), Some(&Data::Float(5.0)));
}

#[test]
fn xlsx_failed_save_keeps_original() {
    let tmp = Tmp::new("xlsx-fail");
    let path = tmp.path("book.xlsx");
    make_xlsx(&path);
    let before = fs::read(&path).unwrap();

    let mut s = EditSession::new_for_test(&path).unwrap();
    s.set_cell(0, 0, "x".into()).unwrap();
    s.fail_before_commit = true;
    assert!(matches!(s.save(None), Err(WriteError::Internal(_))));
    assert_same_bytes(
        &fs::read(&path).unwrap(),
        &before,
        "xlsx 失败后原文件不得改变",
    );
    assert!(s.dirty());
}

#[test]
fn xls_and_ods_save_are_rejected() {
    let tmp = Tmp::new("readonlyfmt");
    for name in ["x.xls", "x.ods"] {
        let path = tmp.path(name);
        write(&path, b"not really a workbook");
        let mut s = EditSession::new_for_test(&path).unwrap();
        assert!(matches!(
            s.set_cell(0, 0, "1".into()),
            Err(WriteError::NotSupported(_))
        ));
        match s.save(None) {
            Err(WriteError::NotSupported(msg)) => {
                assert_eq!(msg, "该格式暂不支持保存", "REQ-070 文案");
            }
            other => panic!("{name} 应拒绝保存，实际 {other:?}"),
        }
        assert_eq!(fs::read(&path).unwrap(), b"not really a workbook");
    }
}

// ---------------------------------------------------------------------------
// 只读阈值（REQ-065）
// ---------------------------------------------------------------------------

#[test]
fn save_without_changes_does_not_touch_disk() {
    let tmp = Tmp::new("noop");
    let path = tmp.path("data.csv");
    write(&path, b"a,b\n1,2\n");
    let before = fs::read(&path).unwrap();

    let mut s = csv_session(&path);
    let report = s.save(None).unwrap();
    assert!(report.backup.is_none());
    assert_same_bytes(&fs::read(&path).unwrap(), &before, "无改动时不应写盘");
    assert_eq!(count_backups(&tmp.dir, "data.csv"), 0);
}

#[test]
fn read_only_session_refuses_edits() {
    let tmp = Tmp::new("ro");
    let path = tmp.path("data.csv");
    write(&path, b"a,b\n1,2\n");

    let doc = Doc::open(&path).unwrap();
    let mut s = EditSession::new(&doc);
    s.read_only = true; // 模拟 REQ-065 的大文件只读会话
    assert!(matches!(
        s.set_cell(0, 0, "x".into()),
        Err(WriteError::Permission(_))
    ));
    assert!(matches!(
        s.append_row(vec!["x".into()]),
        Err(WriteError::Permission(_))
    ));
    assert!(matches!(s.save(None), Err(WriteError::Permission(_))));
}
