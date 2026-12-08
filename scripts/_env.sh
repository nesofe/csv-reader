#!/usr/bin/env bash
# 被其余脚本 source，不单独执行。作用只有一个：把工具链位置与目录布局算出来并导出。
#
# 布局来自 CONTRACT §5：主仓 <workspace>/csv-reader，worktree <workspace>/csv-reader-wt/<名字>。
# 工具链装在 <workspace>/.toolchain（不在各 worktree 内），所以无论从主仓还是 worktree
# 调用脚本，路径都相同，不需要每个 agent 手工 export。
#
# 本文件故意不设置 set -euo pipefail：允许交互式 shell 里 `source scripts/_env.sh`
# 只拿环境变量，不改变当前 shell 的错误处理行为。调用方脚本自己加 set -euo pipefail。

REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)" || {
  printf '错误: 当前目录不在 git 仓库里\n' >&2
  return 1
}
# 主仓根：git 的公共目录永远属于主仓，即使当前在 worktree 里
GIT_COMMON_DIR="$(git rev-parse --path-format=absolute --git-common-dir)" || return 1
MAIN_ROOT="$(dirname "$GIT_COMMON_DIR")"
WORKSPACE="$(dirname "$MAIN_ROOT")"
WT_PARENT="$WORKSPACE/$(basename "$MAIN_ROOT")-wt"

export RUSTUP_HOME="$WORKSPACE/.toolchain/rustup"
export CARGO_HOME="$WORKSPACE/.toolchain/cargo"
export PATH="$CARGO_HOME/bin:$PATH"

info() { printf '==> %s\n' "$*"; }
die() { printf '错误: %s\n' "$*" >&2; exit 1; }
