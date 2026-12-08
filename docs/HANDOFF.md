# 交接：V1 进度与明日待办

> 2026-12-09 凌晨。人类休息，工作暂停在此处。

## 一句话状态

**能读、能改、能存，但编辑态打不了中文（IME 不工作）——这是唯一的发布阻塞项。**

## 已合入 main（`4bddb4c`）

| 能力 | 状态 |
| --- | --- |
| 6 格式读取（csv/tsv/txt/xlsx/xls/ods） | ✅ |
| 6 种编码识别 + 手动切换、分隔符切换 | ✅ |
| 引号内换行、脏数据不 panic | ✅ |
| 自绘虚拟表格、列宽拖拽/自适应、冻结首列 | ✅ 人类真机验过滚动不卡 |
| Ctrl+G 跳转 | ✅ 人类真机验过 |
| 编辑、Ctrl+Z、Ctrl+S、未保存 `*` | ✅ 但**打不了中文** |
| 关窗三选一、另存为逃生 | ✅ |
| Ctrl+F 搜索（分帧、计数、上下跳、高亮） | ✅ 待人眼验 |
| 列筛选、排序（三态、数值序） | ✅ 待人眼验 |
| CLI 七命令 + 写回 + 六档退出码 | ✅ 脚本门禁覆盖 15 条 |

- 测试：`cargo test` → 214 passed / 1 ignored
- 门禁：`bash scripts/verify-ac.sh` → 15/15
- 产物：`dist/csv-reader.exe` 8.0 MB，`PE32+ (GUI)`
- 备份：`../csv-reader-backup.bundle`（完整历史）

## 明日待办（按优先级）

### P0 编辑态 IME 中文输入（发布阻塞）

人类原话：「无法在编辑状态切换系统输入法到中文，只能改成 shanghai」。

根因：编辑态是自绘光标 + 裸键盘事件，没走 IME composition 链路。

两条路子（`dev-view` 评估中）：
1. 编辑态用 `egui::TextEdit::singleline` 承载 buffer，状态机只管进出与提交 —— 附带解决光标闪烁与选区
2. 手接 `Event::Ime` 的 Preedit/Commit，把 commit 插到光标

### P1 无参数启动缺「打开文件」按钮（AC-1 不过）

REQ-011 明确要求。零依赖做法：复用 `save_as_window` 的路径输入框。

### P2 编辑态光标不闪烁

若走 TextEdit 自动解决。

### P3 Ctrl+Z 后光标不跟随回退格

人类标为「新需求，优先级低」。

### P4 多 sheet 标签页（REQ-082）

H 组 4 条里唯一未做的。lead 倾向放 V2——为 1 条 AC 做一整套 sheet 标签页 + 每 sheet 独立状态，成本接近 D 组 6 条。**需人类拍板。**

## 需要人类回答的问题

1. 多 sheet（REQ-082）进 V1 还是 V2？
2. GitHub 推送：本机到 github.com 连续超时（6 次），远端停在 `7ade79f`，本地领先 72+ 提交。人类机器上的网络是否可用？
3. `dist-preview/` 曾在 `a6366cb` 被误提交（13 MB），发布前是否重写历史（见 `RELEASE.md` 五之二）。

## 流程债（记下来，别再犯）

- **feature 分支从未 push，也从未开过 PR**。所有合并都是 lead 在本地做的，GitHub 上没有痕迹。剩余工作应改为 push + PR + PR 上评论。
- 一次 929 行未提交差点丢失；agent 回合结束 ≠ 任务完成。
- `.gitignore` 的 `/dist/` 只锚定根目录，`dist-preview/` 因此进了历史。
