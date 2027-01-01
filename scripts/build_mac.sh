#!/bin/bash
# Build from the checkout, then replace and verify the local macOS installation.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"
app=/Applications/Jcowork.app
bundle="${CARGO_TARGET_DIR:-$root/target}/release/bundle/macos/Jcowork.app"
process='^/Applications/Jcowork[.]app/Contents/MacOS/jcowork-desktop( |$)'
base=http://127.0.0.1:3000

source scripts/build_unix.sh
[[ "$(uname -s)" == Darwin ]] || fail "仅支持 macOS"
case "${1:-}" in
  --help|-h) echo "用法：$0 [--build-only]  默认构建、安装、重启并验证 Jcowork"; exit 0 ;;
  --build-only|'') ;;
  *) fail "未知参数 $1" ;;
esac
if ! xcrun --find clang >/dev/null 2>&1; then
  xcode-select --install || true
  fail "Complete the Apple developer tools installation, then rerun this script."
fi
for cmd in codesign ditto curl lsof shasum; do
  command -v "$cmd" >/dev/null || fail "Missing macOS tool: $cmd"
done
prepare_toolchain
node scripts/build_desktop.mjs
codesign --force --sign - "$bundle"
verify_bundle() {
  codesign --verify --deep --strict "$1"
  cmp scripts/web_search.py "$1/Contents/Resources/web_search.py"
  diff -qr web/dist "$1/Contents/Resources/_up_/_up_/web/dist"
}
verify_bundle "$bundle"
echo "构建完成 $bundle"
if [[ "${1:-}" == --build-only ]]; then exit 0; fi

running() { pgrep -f "$process" >/dev/null; }
quit_app() {
  if running; then
    osascript -e 'tell application id "com.jcowork.desktop" to quit' || return 1
    for ((n=0; n<20; n++)); do
      if ! running; then return 0; fi
      sleep 1
    done
    return 1
  fi
}
echo "3/4 安装到 $app"
[[ ! -L "$app" ]] || fail "安装位置是符号链接，已停止"
if [[ -e "$app" ]]; then
  [[ -x "$app/Contents/MacOS/jcowork-desktop" ]] || fail "安装位置不是 Jcowork"
fi
stage=$(mktemp -d /Applications/.jcowork-install.XXXXXXXX)
was_running=0
installed=0
cleanup() {
  local status=$?
  trap - EXIT
  if (( status != 0 )); then
    if (( installed )); then
      quit_app && mv "$app" "$stage/failed.app" || { echo "请检查 $stage 和 $app" >&2; exit 1; }
    fi
    if [[ -d "$stage/previous.app" ]]; then
      mv "$stage/previous.app" "$app" || { echo "原应用位于 $stage/previous.app" >&2; exit 1; }
      echo "已恢复原应用" >&2
    fi
    if (( was_running )) && ! running; then open "$app" || true; fi
  fi
  rm -rf -- "$stage"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
ditto "$bundle" "$stage/Jcowork.app"
verify_bundle "$stage/Jcowork.app"
if running; then was_running=1; fi
quit_app || fail "Jcowork 未正常退出，未强制结束"
if lsof -nP -iTCP:3000 -sTCP:LISTEN; then fail "3000 端口被占用"; fi
if [[ -d "$app" ]]; then mv "$app" "$stage/previous.app"; fi
mv "$stage/Jcowork.app" "$app"
installed=1
open "$app"

echo "4/4 检查进程、健康接口和前端资源"
get_local() { curl -q --noproxy '*' -fs --max-time 2 "$base/$1"; }
for ((n=0; n<40; n++)); do
  if running && [[ "$(get_local api/health)" == ok ]]; then
    get_local '' | cmp - web/dist/index.html
    for file in web/dist/assets/index-*.js; do
      get_local "${file#web/dist/}" | cmp - "$file"
    done
    verify_bundle "$app"
    echo "Jcowork 已更新并通过验证 $base"
    exit 0
  fi
  sleep 1
done
fail "新版启动或健康检查超时"
