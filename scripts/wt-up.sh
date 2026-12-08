#!/usr/bin/env bash
# 按 CONTRACT §5 建开发 worktree：分支 feat/<名字> ↔ 目录 <workspace>/csv-reader-wt/<名字>。
# 基线是 main；已存在的分支会被直接挂过来（比如目录被手工删过、分支还留着）。
# 用法：bash scripts/wt-up.sh <名字>
set -euo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/_env.sh"

NAME="${1:-}"
if [[ -z "$NAME" ]]; then
  printf '用法: %s <名字>\n例: %s f3-view\n' "$0" "$0" >&2
  exit 1
fi
[[ "$NAME" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || die "名字只允许字母、数字、点、下划线、连字符：$NAME"

BRANCH="feat/$NAME"
TREE="$WT_PARENT/$NAME"

git -C "$MAIN_ROOT" rev-parse --verify --quiet refs/heads/main >/dev/null || die "主仓没有 main 分支：$MAIN_ROOT"
[[ ! -e "$TREE" ]] || die "目录已存在，不覆盖：$TREE"
[[ ! -L "$TREE" ]] || die "路径是符号链接（可能指向别处），拒绝创建：$TREE"
mkdir -p "$WT_PARENT"

if git -C "$MAIN_ROOT" show-ref --verify --quiet "refs/heads/$BRANCH"; then
  info "分支 $BRANCH 已存在，直接挂到新 worktree"
  git -C "$MAIN_ROOT" worktree add "$TREE" "$BRANCH"
  BASE="（沿用已有分支）"
else
  # worktree add 可能建好分支后失败（例如残留的悬空符号链接），
  # 那样会留下一个没有 worktree 的悬空分支，下次 wt-up 就变成「沿用已有分支」。
  # 失败时把刚建的分支回滚掉。
  if ! git -C "$MAIN_ROOT" worktree add "$TREE" -b "$BRANCH" main; then
    git -C "$MAIN_ROOT" branch -D "$BRANCH" >/dev/null 2>&1 || true
    die "创建 worktree 失败，已回滚分支 $BRANCH"
  fi
  BASE="main"
fi

info "worktree：$TREE"
info "分支：$BRANCH（基线 $BASE）"
echo
echo '新 shell 里先执行（或 cd 进去后 source scripts/_env.sh）：'
echo "  export RUSTUP_HOME=$RUSTUP_HOME"
echo "  export CARGO_HOME=$CARGO_HOME"
echo '  export PATH="$CARGO_HOME/bin:$PATH"'
