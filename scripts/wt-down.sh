#!/usr/bin/env bash
# 删除 CONTRACT §5 的 worktree 与对应 feat/<名字> 分支。
#
# 三条安全线：
#   1. 只删 <workspace>/csv-reader-wt/<名字>，路径对不上就拒绝；
#   2. 只删已登记的、挂在 feat/<名字> 上的 worktree（review-* 的 detached HEAD 不归这里管）；
#   3. 分支必须已合并进 main（git branch --merged main），未合并就拒绝。
# 删除前打印绝对路径。
# 用法：bash scripts/wt-down.sh <名字>
set -euo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/_env.sh"

NAME="${1:-}"
if [[ -z "$NAME" ]]; then
  printf '用法: %s <名字>\n例: %s f3-view\n' "$0" "$0" >&2
  exit 1
fi
[[ "$NAME" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || die "名字只允许字母、数字、点、下划线、连字符：$NAME"

BRANCH="feat/$NAME"
TREE="$(realpath -m -- "$WT_PARENT/$NAME")"

# --- 安全检查（全部在动 git 之前）---
[[ "$TREE" == "$WT_PARENT/"* ]] || die "路径不在 $WT_PARENT 下，拒绝删除：$TREE"
[[ "$(dirname "$TREE")" == "$WT_PARENT" ]] || die "路径不符合 csv-reader-wt/<名字> 模式，拒绝删除：$TREE"
[[ "$(basename "$TREE")" == "$NAME" ]] || die "路径与名字不一致，拒绝删除：$TREE"
[[ -d "$TREE" ]] || die "worktree 不存在：$TREE"

case "$(pwd -P)/" in
  "$TREE"/*) die "当前目录在要删除的 worktree 内，请先 cd 出去" ;;
esac

git -C "$MAIN_ROOT" worktree list --porcelain | grep -qxF "worktree $TREE" \
  || die "不是 git 已登记的 worktree，拒绝删除：$TREE"

RECORDED="$(git -C "$MAIN_ROOT" worktree list --porcelain | awk -v t="worktree $TREE" '
  $0 == t { found = 1; next }
  found && /^branch / { print $2; exit }
  found && /^$/ { exit }
')"
[[ "$RECORDED" == "refs/heads/$BRANCH" ]] || die "worktree 不在 $BRANCH 分支上（当前：${RECORDED:-detached}），拒绝删除"

if [[ -n "$(git -C "$TREE" status --porcelain)" ]]; then
  die "worktree 有未提交改动，先提交或清理：$TREE"
fi

# 上面那条 `git status --porcelain` 看不见 gitignore 掉的文件，但它们会随目录一起删掉。
# 人类提供的真实样本（.gitignore 的 /samples/real-*、*.private.*）绝不入库，
# 删掉就真没了，所以这里单独拦一道。target/、dist/ 这类构建产物放行。
IGNORED_SENSITIVE="$(git -C "$TREE" status --ignored=matching --porcelain 2>/dev/null \
  | sed -n 's/^!! //p' \
  | grep -E '(^|/)samples/real-|\.private\.' || true)"
if [[ -n "$IGNORED_SENSITIVE" ]]; then
  die "worktree 里有被 gitignore 的真实样本，删除会一起丢掉，拒绝删除：
$IGNORED_SENSITIVE
    先把它移出 worktree（或自行备份到别处），再重跑本脚本。"
fi

MERGED="$(git -C "$MAIN_ROOT" branch --merged main --format='%(refname:short)')"
grep -qxF "$BRANCH" <<<"$MERGED" \
  || die "分支 $BRANCH 未合并进 main，拒绝删除（先合进 main，或你手动 git branch -D）"

echo "将要删除的绝对路径：$TREE"
echo "分支：$BRANCH（已合并进 main）"
git -C "$MAIN_ROOT" worktree remove "$TREE"
git -C "$MAIN_ROOT" branch -d "$BRANCH"
git -C "$MAIN_ROOT" worktree prune
info "已删除：$TREE"
