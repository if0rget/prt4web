#!/usr/bin/env bash
# 端到端冒烟测试：启动 Agent，申请令牌，用 /v1/preview 把一段中文 HTML 渲染成 PDF，检查纸张尺寸。
#
# 用法：scripts/ci-e2e.sh [Agent 可执行文件]（默认 target/debug/prt4web-agent）
# 需要图形环境；没有显示器时用 `xvfb-run -a dbus-run-session -- scripts/ci-e2e.sh`。
# 设置 E2E_EXPECT_TRANSLATED=1 时，要求当前语言下 GTK 的文件打印机名有译文（验证非英文桌面）。
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
bin=${1:-$root/target/debug/prt4web-agent}
origin=http://localhost:5500
page_w=100
page_h=150

work=$(mktemp -d)
agent_pid=
cleanup() {
  if [ -n "$agent_pid" ]; then
    kill "$agent_pid" 2>/dev/null || true
    wait "$agent_pid" 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

echo "== 环境"
echo "LANG=${LANG:-} DISPLAY=${DISPLAY:-} WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-}"
file_printer=$(gettext -d gtk30 "Print to File" 2>/dev/null || echo "Print to File")
echo "GTK 文件打印机名（gtk30 译文）：$file_printer"
if [ "${E2E_EXPECT_TRANSLATED:-0}" = 1 ] && [ "$file_printer" = "Print to File" ]; then
  echo "失败：当前语言下 gtk30 没有 \"Print to File\" 的译文，测不到非英文桌面" >&2
  exit 1
fi

# Agent 自己的配置、缓存、数据目录用 PRT4WEB_HOME 隔离；预先放好允许的来源，免去授权弹窗。
# XDG 变量仍要保留：WebKitGTK/GTK 自己的数据（设置窗口的浏览数据等）不经过 PRT4WEB_HOME。
export PRT4WEB_HOME=$work/home
export XDG_CONFIG_HOME=$work/xdg-config XDG_CACHE_HOME=$work/xdg-cache XDG_DATA_HOME=$work/xdg-data
config=$PRT4WEB_HOME/config
mkdir -p "$config"
printf '{"origins":["%s"]}\n' "$origin" > "$config/allowed-origins.json"

echo "== 启动 Agent：$bin"
"$bin" > "$work/agent.log" 2>&1 &
agent_pid=$!

port=
for _ in $(seq 1 120); do
  port=$(sed -n 's|.*本地服务已启动：http://127.0.0.1:\([0-9]*\).*|\1|p' "$work/agent.log" | head -n1)
  [ -n "$port" ] && break
  if ! kill -0 "$agent_pid" 2>/dev/null; then
    echo "失败：Agent 已退出" >&2
    cat "$work/agent.log" >&2
    exit 1
  fi
  sleep 0.5
done
if [ -z "$port" ]; then
  echo "失败：60 秒内没有看到服务端口" >&2
  cat "$work/agent.log" >&2
  exit 1
fi
base=http://127.0.0.1:$port
echo "Agent 端口：$port"

echo "== 申请令牌"
token=$(curl -sS --fail-with-body -X POST -H "Origin: $origin" "$base/v1/auth/request" |
  sed -n 's/.*"token":"\([^"]*\)".*/\1/p')
if [ -z "$token" ]; then
  echo "失败：没有拿到令牌" >&2
  exit 1
fi
echo "拿到令牌（${#token} 个字符）"

echo "== 预览中文 HTML（${page_w}x${page_h} mm）"
cat > "$work/request.json" <<EOF
{"content":{"kind":"html","html":"<!doctype html><meta charset=utf-8><h1>中文打印测试</h1><p>收货人：张三，电话 138-0000-0000</p>","page":{"width":$page_w,"height":$page_h,"marginMm":5}}}
EOF
status=$(curl -sS -o "$work/out.pdf" -w '%{http_code}' -X POST \
  -H "Origin: $origin" -H "Authorization: Bearer $token" -H "Content-Type: application/json" \
  --data-binary @"$work/request.json" "$base/v1/preview")
echo "HTTP $status，$(wc -c < "$work/out.pdf") 字节"
if [ "$status" != 200 ]; then
  echo "失败：预览没有返回 PDF：" >&2
  cat "$work/out.pdf" >&2
  echo >&2
  cat "$work/agent.log" >&2
  exit 1
fi

info=$(cargo run -q --manifest-path "$root/Cargo.toml" -p pdfinfo -- "$work/out.pdf")
echo "pdfinfo：$info"
size=${info#*size_mm=}
w=${size%x*}
h=${size#*x}
awk -v w="$w" -v h="$h" -v ew="$page_w" -v eh="$page_h" 'BEGIN {
  dw = w - ew; dh = h - eh
  if (dw < 0) dw = -dw
  if (dh < 0) dh = -dh
  exit !(dw <= 0.5 && dh <= 0.5)
}' || {
  echo "失败：纸张 ${w}x${h} mm，期望 ${page_w}x${page_h} mm（误差 0.5 mm）" >&2
  exit 1
}
echo "通过：HTML 在 LANG=${LANG:-} 下渲染成 ${w}x${h} mm 的 PDF"
