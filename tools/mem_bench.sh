#!/usr/bin/env bash
# 内存对比：同一份数据、同一份压测，分别跑新旧二进制，读内核记的峰值 RSS。
# 与 ab_bench.sh 一样顺序执行，避免两个服务互相抢 CPU。
set -u
NEW=${1:-/root/onpaper/target/release/onpaper}
OLD=${2:-/root/before/target/release/onpaper}
PORT=18099
B="http://127.0.0.1:$PORT"

measure() { # $1=label $2=bin $3=cwd $4=data
  local label=$1 bin=$2 cwd=$3 data=$4
  rm -rf "$data"
  mkdir -p "$data"
  cp -a /root/onpaper/data/. "$data/"
  systemctl reset-failed "mem$label" 2>/dev/null
  systemd-run --unit="mem$label" --working-directory="$cwd" \
    --setenv=ONPAPER_ADDR=127.0.0.1:$PORT --setenv=ONPAPER_DATA="$data" \
    --setenv=ONPAPER_RATE_DYNAMIC=100000000 --setenv=ONPAPER_RATE_ASSETS=100000000 \
    --setenv=RUST_LOG=onpaper=warn "$bin" >/dev/null 2>&1
  for _ in $(seq 1 80); do curl -sf -o /dev/null "$B/" && break; sleep 0.2; done
  local pid
  pid=$(systemctl show -p MainPID --value "mem$label")
  local rss0
  rss0=$(awk '/VmRSS/{print $2}' "/proc/$pid/status")
  wrk -t2 -c100 -d20s "$B/" >/dev/null 2>&1
  wrk -t2 -c100 -d10s "$B/post/media-in-post" >/dev/null 2>&1
  local hwm rss1
  hwm=$(awk '/VmHWM/{print $2}' "/proc/$pid/status")
  rss1=$(awk '/VmRSS/{print $2}' "/proc/$pid/status")
  printf '%-6s 启动后RSS=%6s kB  峰值RSS=%6s kB  压测后RSS=%6s kB\n' "$label" "$rss0" "$hwm" "$rss1"
  systemctl stop "mem$label" 2>/dev/null
  systemctl reset-failed "mem$label" 2>/dev/null
}

echo "内存对比 · 20s 首页 + 10s 文章页 · c100 t2"
measure new "$NEW" "${NEW_CWD:-/root/onpaper}" /root/mem-new-data
measure old "$OLD" "${OLD_CWD:-/root/before}" /root/mem-old-data
