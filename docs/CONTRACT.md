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
    fn scan(&self) -> ScanState;             // Idle / Scanning{done,total} / Cancelled / Failed(OpenError)
    fn wait_ready(&self) -> Result<(), OpenError>;   // 失败返回 Err，不是 void
    fn cancel_scan(&self);
    // Windows 写回必需：rename 不能覆盖仍被映射的文件
    fn unmap(&mut self);
    fn remap(&mut self);
}
```

三条铁律：

1. **`page()` 是唯一取数方式。** 任何"一次把所有行读进内存"的实现都违反契约（100 万行会炸）。允许内部缓存，但调用方视角必须是分页。
2. **`page()` 与 `cell_raw()` 返回的是"显示值"与"存储值"两个不同东西。** 日期在 `page()` 里是 `2026-01-08`，在 `cell_raw()` 里是 `46030`。UI 的「查看原始值」开关只切这两个来源。
3. **`scan()` 必须非阻塞。** UI 每帧读一次进度；`cancel_scan()` 之后 `page()` 必须返回已就绪的部分，不能 panic、不能返回半截乱码。


### 1.0 后台解析失败必须是**状态**，不是旁路访问器

xlsx / xls / ods 在后台线程解析，此时 `open()` 已经返回 Ok。如果失败只写进一个类似 `scan_error()` 的访问器，调用方会静默忽略——用户看到的是「空表」，而不是「文件坏了」。**这是撒谎，比崩溃更糟。**

规则：

- 失败表示为 `ScanState::Failed(OpenError)`。禁止用旁路访问器传错误。
- `wait_ready() -> Result<(), OpenError>`，失败即 `Err`。
- **CLI**：任何读取行数 / 列数 / sheet 的命令，必须先 `wait_ready()?`。否则输出 0 行 + 退出码 0，就是假数据。
- **UI**：`scan() == Failed` 时显示中文错误，不渲染表格。
- **判定**：损坏的 xlsx 用 `info` 打开**必须退出码 3**（REQ-091），不能是 0。

### 1.1 写回前必须 unmap（Windows 硬约束）

Windows **不允许 `rename` 覆盖仍被内存映射的文件**（`ERROR_ACCESS_DENIED` / 1224）。Linux 上不报错，所以这个缺陷只在真机暴露。

- `Doc::unmap()` 释放 mmap，但**保留已解析的 offsets / 数据**；`Doc::remap()` 重新映射，**不重新解析**（xlsx 不必二次解析）。
- **任何写回路径**（UI 保存、CLI `set`/`append`）在调用 `write::` 之前必须先 `unmap`，写完后 `remap`。
- 违反后果：Windows 上保存永远失败（安全失败、不落盘），用户会以为"改了但没存上"。

### 1.2 `write` 模块的唯一例外

`src/write` 允许用 `calamine` **只读重读原文件**，目的是拿到逐格类型与 `number_format`（写回保真必需）。这是唯一授权直接读文件的模块；UI 与 CLI 仍然禁止。理由：把这些信息塞进 `Doc` 接口只为一个消费者服务，会让契约膨胀。

### 1.3 备份必须能被本程序打开

`Doc::open` 按扩展名分派，因此必须识别 `*.bak-YYYYMMDD-HHMMSS` 这种名字：去掉 `.bak-时间戳` 后取原扩展名。否则 REQ-063 的「每个备份都能打开」无法验收。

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
| lead | `src/main.rs`、`docs/CONTRACT.md`、`docs/DECISIONS.md`、`docs/AC-LEDGER.md` |
| pack | `Cargo.toml`、`.cargo/config.toml`、`build/**`、`scripts/**`、`assets/**` |
| dev-read | `src/core/**` |
| dev-view | `src/ui/**` |
| dev-cli | `src/cli/**`、`tests/cli/**` |
| qa | `tests/**`（`tests/cli/**` 除外）、`samples/**` |

需要动别人的文件 → 在群里问那个 owner，或者找 lead。**不许"顺手改一下"。**

## 5. 分支与合并

- 一人一分支一 worktree：`feat/<名字>` ↔ `../csv-reader-wt/<名字>`。
- 任何人都不能 merge 到 `main`，只有 lead 执行。
- `review` 出 APPROVE / REJECT；REJECT 必须给理由 + 复现命令。
- **合并前置条件**：先把 `main` 合进自己的分支、重跑一遍验收，把输出贴给 review。分支上绿、合完变红，是这里最常见的翻车方式。

## 5.1 审查路由（重要）

**审查意见直接发给对应的 dev，不经过 lead。**

- `review` 的技术缺陷 → 直接 `chat_send` 给该分支的 dev，附「位置 · 现象 · 复现命令 · 期望」。
- dev 修改后，**直接回复 review 请求复审**，同样不经过 lead。
- 只有四类事上抛 lead：**裁决（能否覆盖 REJECT）、契约变更、合并 main、跨分支冲突/优先级**。
- lead 能看到全部定向消息，所以不需要抄送；但**上抛的事必须显式上抛**，不能让 lead 猜。

## 6. 群聊纪律

- 单条 ≤ 1500 字符，只说结论 + 文件路径。
- 技术问题不找 lead 转达，直接找当事人。
- **禁止纯确认消息。**「收到」「明白」「待命」「不再回」这类**不携带新信息**的消息一律不发。
  要发就必须带至少一项：新事实、新证据、新问题、新决定。
  对方发来纯确认也不回——沉默即确认。
- 一场对话以「谁也不需要再说下一句」为终点，不是以「双方都说收到」为终点。
- 结论要落盘（代码、commit message、`docs/DECISIONS.md`），群聊不留唯一副本。
- 交付时贴**可复现命令 + 实际输出**，不接受"我测过了"。
