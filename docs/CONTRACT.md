# 架构契约 v1

> 本文件是唯一事实源。**改本文件必须 lead 签字**（改完在 commit message 里写 `CONTRACT-CHANGE`）。
> 各 agent 之间的不同理解，以本文件为准；本文件没写的，先问 lead，不要自己决定后口头通知别人。

## 1. 数据访问 API（core 对外唯一入口）

UI 与 CLI 都不许直接读文件、不许自己解析。它们只能拿一个 `Doc`：

```rust
impl Doc {
    fn open(path: &Path) -> Result<Doc, OpenError>;
    fn sheets(&self) -> &[SheetMeta];        // 至少 1 个
    fn select_sheet(&mut self, i: usize) -> Result<(), CoreError>;
    fn row_count(&self) -> usize;
    fn col_count(&self) -> usize;
    fn page(&self, start: usize, len: usize) -> Vec<Vec<String>>;  // 显示值
    fn cell_raw(&self, row: usize, col: usize) -> Option<String>; // 原始存储值
    fn encoding(&self) -> &str;
    fn delimiter(&self) -> Option<char>;
    fn read_only(&self) -> bool;
    fn scan(&self) -> ScanState;             // Idle / Scanning{done,total} / Cancelled
    fn cancel_scan(&self);
}
```

三条铁律：

1. **`page()` 是唯一取数方式。** 任何"一次把所有行读进内存"的实现都违反契约（100 万行会炸）。允许内部缓存，但调用方视角必须是分页。
2. **`page()` 与 `cell_raw()` 返回的是"显示值"与"存储值"两个不同东西。** 日期在 `page()` 里是 `2026-01-08`，在 `cell_raw()` 里是 `46030`。UI 的「查看原始值」开关只切这两个来源。
3. **`scan()` 必须非阻塞。** UI 每帧读一次进度；`cancel_scan()` 之后 `page()` 必须返回已就绪的部分，不能 panic、不能返回半截乱码。

## 2. 线程模型

| 数据源 | 打开方式 | 就绪时间 |
| --- | --- | --- |
| csv / tsv / txt | `mmap` + 单遍扫行偏移（`Vec<u64>`，每行 8 字节） | 百毫秒级，同步完成 |
| xlsx / xls / ods | `calamine` 后台线程整表解析 | 分钟级，**必须走 `scan()` 进度** |

规则：**主线程永远不解析 xlsx。** 谁在 `open()` 里同步解析 xlsx，谁就是引入"打开就未响应"。

## 3. 错误与退出码映射

| 情形 | `OpenError` | CLI 退出码 |
| --- | --- | --- |
| 参数错 | — | 1 |
| 文件不存在/不可读 | `NotFound` / `PermissionDenied` | 2 |
| 格式不支持/损坏 | `Unsupported` / `Corrupt` | 3 |
| 单元格地址越界 | `BadAddress` | 4 |
| 写盘失败 | `WriteFailed` | 5 |
| 内部异常 | `Internal` | 6 |

**所有错误必须带人话中文文案**，`Display` 实现里直接给出可读句子，例如「文件正被 Excel 占用，请关闭后重试」。UI 与 CLI 不各自拼错误文案。

## 4. 文件所有权（越界即打回）

| 谁 | 独占文件 |
| --- | --- |
| lead | `src/main.rs`、`Cargo.toml`、`docs/CONTRACT.md`、`.cargo/config.toml` |
| dev-read | `src/core/**` |
| dev-view | `src/ui/**` |
| dev-cli | `src/cli/**`、`tests/cli/**` |
| qa | `tests/**`（`tests/cli/**` 除外）、`samples/**` |
| pack | `build/**`、`scripts/**`、`assets/**` |

需要动别人的文件 → 在群里问那个 owner，或者找 lead。**不许"顺手改一下"。**

## 5. 分支与合并

- 一人一分支一 worktree：`feat/<名字>` ↔ `../csv-reader-wt/<名字>`。
- 任何人都不能 merge 到 `main`，只有 lead 执行。
- `review` 出 APPROVE / REJECT；REJECT 必须给理由 + 复现命令。
- **合并前置条件**：先把 `main` 合进自己的分支、重跑一遍验收，把输出贴给 review。分支上绿、合完变红，是这里最常见的翻车方式。

## 6. 群聊纪律

- 单条 ≤ 1500 字符，只说结论 + 文件路径。
- 结论要落盘（代码、commit message、`docs/DECISIONS.md`），群聊不留唯一副本。
- 交付时贴**可复现命令 + 实际输出**，不接受"我测过了"。
