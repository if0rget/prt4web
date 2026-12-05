#!/usr/bin/env bash
# 在 WSL 里构建/测试 Windows 版本：把仓库同步到 Windows 侧目录，再用 cmd.exe 在那里执行命令。
#
# 用法：scripts/win.sh [--no-sync] <命令...>
#   scripts/win.sh cargo test --workspace
#   scripts/win.sh --no-sync cargo test -p prt-core
#
# 环境变量：PRT4WEB_WIN_DIR  Windows 侧目录的 WSL 路径，默认 /mnt/c/dev/prt4web
# 退出码：等于命令的退出码；参数含 cmd.exe 会曲解的字符、不在 Windows 上、缺少 rsync、目录不合法、同步或读取 PATH 失败时为 2。
set -euo pipefail

sync=1
if [ "${1:-}" = "--no-sync" ]; then
  sync=0
  shift
fi
if [ "$#" -eq 0 ]; then
  echo "用法：scripts/win.sh [--no-sync] <命令...>" >&2
  exit 2
fi
# cmd.exe 会曲解这些字符（& 命令连接、管道、重定向、转义、变量展开、引号奇偶、换行），不尝试完美转义，直接拒绝。
for arg in "$@"; do
  case "$arg" in
    *[\|\<\>\&^%\"!]* | *$'\n'* | *$'\r'*)
      echo "win.sh：参数含有 cmd.exe 会曲解的字符（& | < > ^ % \" ! 或换行），已拒绝：$arg" >&2
      exit 2
      ;;
  esac
done
if ! command -v cmd.exe >/dev/null 2>&1; then
  echo "win.sh：找不到 cmd.exe，当前不是 WSL / Windows 环境" >&2
  exit 2
fi

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dest="${PRT4WEB_WIN_DIR:-/mnt/c/dev/prt4web}"
# 目标必须是 /mnt/<盘符>/<至少一级目录>[/...]：不能是盘符根目录，也不能在 /mnt 之外（否则 cmd.exe 的工作目录是 UNC 路径）。
if ! [[ "$dest" =~ ^/mnt/[a-zA-Z]/[^/]+(/.*)?$ ]] || [[ "$dest" == *..* ]] || [[ "$dest/" == */./* ]]; then
  echo "win.sh：PRT4WEB_WIN_DIR 必须形如 /mnt/<盘符>/<目录>（不能是盘符根目录，也不含 ..），当前是：$dest" >&2
  exit 2
fi

if [ "$sync" -eq 1 ]; then
  if ! command -v rsync >/dev/null 2>&1; then
    echo "win.sh：需要 rsync（sudo apt install rsync）" >&2
    exit 2
  fi
  mkdir -p "$dest"
  # /mnt/c 不保存 Unix 权限和属主，所以不用 -a，只用 -rlt（递归、符号链接、修改时间），
  # 没有改动时只比较大小和修改时间，很快也没有输出。
  # 被排除的目录（target/ 等）在目标侧也不会被 --delete 删除。
  # dist/ 与 node_modules/ 在任意层级都排除（packages/sdk/dist 等）；其余只排除仓库根下的同名目录。
  rsync -rlt --delete --modify-window=1 \
    --exclude='/target/' --exclude='node_modules/' --exclude='/.git/' \
    --exclude='/vendor/' --exclude='/.superpowers/' --exclude='dist/' \
    --exclude='/.win-run-*.cmd' \
    "$repo/" "$dest/" || { echo "win.sh：同步失败（rsync 退出码 $?）" >&2; exit 2; }
fi
[ -d "$dest" ] || { echo "win.sh：目标目录 $dest 不存在，先不带 --no-sync 运行一次" >&2; exit 2; }

# 从 Windows 注册表重建 PATH（WSL 启动时的 PATH 可能早于工具链的安装），
# 并保证 %USERPROFILE%\.cargo\bin 在里面。
winpath="$(cd /mnt/c && powershell.exe -NoProfile -NonInteractive -Command \
  '$p = [Environment]::GetEnvironmentVariable("Path","Machine") + ";" + [Environment]::GetEnvironmentVariable("Path","User") + ";" + $env:USERPROFILE + "\.cargo\bin"; [Environment]::ExpandEnvironmentVariables($p)' \
  | tr -d '\r')" || winpath=""
if [ -z "$winpath" ]; then
  echo "win.sh：读取 Windows 的 PATH 失败" >&2
  exit 2
fi

# 用一个临时批处理文件设置 PATH 并原样转发参数（cmd.exe 的引号规则下，这样参数最不容易被改写）。
wrapper_name=".win-run-$$.cmd"
wrapper="$dest/$wrapper_name"
trap 'rm -f "$wrapper"' EXIT
{
  printf '@echo off\r\n'
  printf 'set "PATH=%s"\r\n' "${winpath//%/%%}"
  printf '%%*\r\n'
} >"$wrapper"

cd "$dest"
set +e
cmd.exe /d /c "$wrapper_name" "$@"
code=$?
set -e
exit "$code"
