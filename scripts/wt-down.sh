#!/usr/bin/env bash
# 删除 CONTRACT §5 的 worktree 与对应 feat/<名字> 分支。
#
# 安全线（全部在动 git 之前）：
#   1. 只删 <workspace>/csv-reader-wt/<名字>，路径对不上就拒绝；
#   2. 只删已登记的、挂在 feat/<名字> 上的 worktree（review-* 的 detached HEAD 不归这里管）；
#   3. 分支必须已合并进 main（git branch --merged main），未合并就拒绝，--force 也不放行；
#   4. 有未跟踪或被 ignore 的内容就拒绝：git status --porcelain 看不见 ignored 文件，
#      而真实业务样本（samples/real-*、*.private.*）恰恰是 ignored 的，删了就真没了。
#      例外只有写死的构建产物目录 target/、dist/：它们会被打出来再删，其余一律拒绝。
#      确认不要了请显式 --force，脚本会先打印完整清单再删。
# 删除前打印绝对路径。
# 用法：bash scripts/wt-down.sh <名字> [--force]
set -euo pipefail

. "$(dirname "${BASH_SOURCE[0]}")/_env.sh"

FORCE=0
NAME=""
for arg in "$@"; do
  case "$arg" in
    --force) FORCE=1 ;;
    -*) printf '未知选项: %s\n' "$arg" >&2; exit 1 ;;
    *)
      if [[ -n "$NAME" ]]; then
        printf '只能给一个名字（已有 %s，又来 %s）\n' "$NAME" "$arg" >&2
        exit 1
      fi
      NAME="$arg"
      ;;
  esac
done
if [[ -z "$NAME" ]]; then
  printf '用法: %s <名字> [--force]\n例: %s f3-view\n' "$0" "$0" >&2
  exit 1
fi
[[ "$NAME" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || die "名字只允许字母、数字、点、下划线、连字符：$NAME"

BRANCH="feat/$NAME"
TREE="$(realpath -m -- "$WT_PARENT/$NAME")"

# --- 路径与身份检查 ---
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

# --- 未跟踪 / ignored 内容检查 ---
# `git status --porcelain` 默认不列 ignored 文件，必须加 --ignored，
# 否则 samples/real-*.csv 这类真实样本会被静默删掉。
# 必须显式 --untracked-files=normal：若用户/CI 的 git 配置里有
# status.showUntrackedFiles=no，连 `!!` 行都会被吞掉，检查形同虚设。
#
# 构建产物 target/、dist/ 是写死的白名单前缀（不接受参数、环境变量或通配）：
# 它们每次构建都在，若也拒绝，--force 就会变成肌肉记忆，反而更危险。
# 但放行不等于悄悄删——删除前必须把路径和文件数打印出来。
PENDING="$(git -C "$TREE" status --porcelain --ignored --untracked-files=normal)"
BUILD_ARTIFACTS=()
REFUSED=()
while IFS= read -r line; do
  [[ -z "$line" ]] && continue
  status="${line:0:2}"
  path="${line:3}"
  case "$path" in
    target/ | target/* | dist/ | dist/*)
      if [[ "$status" == "!!" ]]; then
        BUILD_ARTIFACTS+=("$path")
      else
        REFUSED+=("$line")
      fi
      ;;
    *) REFUSED+=("$line") ;;
  esac
done <<<"$PENDING"

# assume-unchanged / skip-worktree 的文件在 status 里永远看不见，本地改动会被一起删掉，同样要拦。
ASSUMED="$(git -C "$TREE" ls-files -v | sed -n \
  -e 's/^[a-z] /[assume-unchanged] /p' \
  -e 's/^S /[skip-worktree] /p')"
if [[ -n "$ASSUMED" ]]; then
  while IFS= read -r line; do
    [[ -n "$line" ]] && REFUSED+=("$line")
  done <<<"$ASSUMED"
fi


if [[ ${#REFUSED[@]} -gt 0 ]]; then
  if [[ "$FORCE" -eq 0 ]]; then
    die "worktree 里有未跟踪或被 ignore 的内容，删除会一起丢掉，拒绝删除：
$(printf '%s\n' "${REFUSED[@]}")
    确认都不要了，用 --force 重跑（脚本会先打印同一份清单再删）。"
  fi
  echo "以下内容将随 worktree 一起删除（--force）："
  printf '%s\n' "${REFUSED[@]}"
  echo
fi

if [[ ${#BUILD_ARTIFACTS[@]} -gt 0 ]]; then
  echo "将删除的构建产物："
  for path in "${BUILD_ARTIFACTS[@]}"; do
    count="$(find "$TREE/$path" -type f 2>/dev/null | wc -l)"
    printf '  %s（%s 个文件）\n' "$path" "$count"
  done
  echo
fi

# --- 分支必须已合并 ---
MERGED="$(git -C "$MAIN_ROOT" branch --merged main --format='%(refname:short)')"
grep -qxF "$BRANCH" <<<"$MERGED" \
  || die "分支 $BRANCH 未合并进 main，拒绝删除（先合进 main，或你手动 git branch -D）"

echo "将要删除的绝对路径：$TREE"
echo "分支：$BRANCH（已合并进 main）"
REMOVE_OPTS=()
[[ "$FORCE" -eq 1 ]] && REMOVE_OPTS+=(--force)
git -C "$MAIN_ROOT" worktree remove "${REMOVE_OPTS[@]}" "$TREE"
git -C "$MAIN_ROOT" branch -d "$BRANCH"
git -C "$MAIN_ROOT" worktree prune
info "已删除：$TREE"
