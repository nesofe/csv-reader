# V1 发布检查单

> 逐条打勾才能发布。任何一条不满足，视为**不能交付**。
> 与 `AC-LEDGER.md` 的区别：台账记**每条 AC 的状态**，这里记**发布动作本身**。

## 一、代码门槛

- [ ] `docs/AC-LEDGER.md` 中「未验」列清零
- [ ] 所有 feature 分支已合入 `main`，无遗留分支
- [ ] `cargo build` / `cargo build --target x86_64-pc-windows-gnu` / `cargo test` 三者全绿
- [ ] `cargo build --release --target x86_64-pc-windows-gnu` 全绿
- [ ] 无 `TODO(接线 ...)` 残留（`grep -rn "TODO(接线" src/` 为空）
- [ ] 无 `todo!()` 残留（`grep -rn "todo!()" src/` 为空）

## 二、必须由人类在真 Windows 上验的项

Linux 与 Wine 都验不出来，**必须人眼 + 真人操作**：

- [ ] AC-39 用 Excel 锁住文件后保存 → 提示「被占用」、原文件 sha256 不变、改动保留、可另存
- [ ] 中文渲染正常（`system_fonts` 在真机取到的是微软雅黑，不是方块）
- [ ] 列宽拖拽手感、双击自适应、冻结首列横向滚动的遮挡效果
- [ ] `Ctrl+G` 的窗口焦点与回车行为
- [ ] 进度条动画与取消的即时感
- [ ] 主窗口关闭时若有未保存改动，弹出三选一

## 三、交付物

- [ ] `dist/csv-reader-v1.0.0-win64.zip` 内含：`csv-reader.exe`、`README.md`、`sample.csv`
- [ ] zip 中**不含** `.git`、`target/`、`samples/real-*`
- [ ] 在**干净 Windows**（无开发运行时）上解压即用
- [ ] `csv-reader.exe selftest` 全项通过

## 四、必须随包声明的事项

已知限制，写在 README 里，不要让用户自己踩：

- [ ] 无 BOM 的纯中文 UTF-16 短文件可能误判为 GBK（可手动切换）
- [ ] 取消 xlsx 解析会等到当前解析阶段结束
- [ ] xlsx 整表常驻内存，百万行有 GB 级风险
- [ ] xls / ods 只读，不能保存
- [ ] xlsx 保存会丢样式/公式/图表/合并单元格

## 五、发布动作（顺序不能反）

```bash
# 1. 打 tag（锚点先于清理）
git tag -a v1.0.0 -m "V1"
git push origin main --tags

# 2. 出 release
gh release create v1.0.0 dist/csv-reader-v1.0.0-win64.zip

# 3. 确认能下载、能跑之后，才清理分支
git push origin --delete feat/xxx ...
git worktree remove ../csv-reader-wt/xxx
```

**分支是工作面，tag 是交付点。** 先删分支再打 tag，等于把锚点扔在岸上再上船。

## 五之二、已知的历史污染（发布前处理）

`dist-preview/` 曾在 `a6366cb` 被误提交（8.1 MB exe + 4.6 MB sample.csv），
原因是 `.gitignore` 只有锚定根目录的 `/dist/`。当时已 `git rm --cached` 并补 ignore，
但**该 blob 仍在本地历史里**（`.git` 约 9.3 MB）。

- 该提交**从未推送**（`origin/main` 停在 `7ade79f`，早于污染提交）。
- 内容不敏感（生成样本 + 交叉编译产物），**不存在数据泄露**，只是仓库体积。
- 处理方式二选一：
  1. **（推荐）发布前统一重写历史**：届时 worktree 已按第五节清理，`git filter-repo --path dist-preview --invert-paths` 风险最低；
  2. 接受 13 MB 历史污染，直接推送。

## 六、不可跳过的一条

- [ ] 发布后把 `docs/AC-LEDGER.md` 的最终状态归档进 release note
