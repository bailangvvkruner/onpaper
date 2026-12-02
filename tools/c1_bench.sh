#!/usr/bin/env bash
# 单连接下的每请求成本：c=1 时吞吐≈1/CPU时间，几乎没有排队与调度噪声。
set -u
NEW=${1:-/root/onpaper/target/release/onpaper}
OLD=${2:-/root/before/target/release/onpaper}
URL=${3:-/}
PORT=18080
B="http://127.0.0.1:$PORT"

start() { # $1=binary $2=cwd $3=unit
  systemctl reset-failed "$3" >/dev/null 2>&1
  systemd-run --unit="$3" --working-directory="$2" \
    --setenv=ONPAPER_ADDR=0.0.0.0:$PORT --setenv=ONPAPER_DATA=/root/ab-new \
    --setenv=ONPAPER_RATE_DYNAMIC=100000000 --setenv=ONPAPER_RATE_ASSETS=100000000 \
    --setenv=RUST_LOG=onpaper=warn "$1" >/dev/null 2>&1
  for _ in $(seq 1 60); do curl -sf -o /dev/null "$B/" && return 0; sleep 0.2; done
  return 1
}
stop() { systemctl stop "$1" >/dev/null 2>&1; systemctl reset-failed "$1" >/dev/null 2>&1; }

one() { # $1=binary $2=cwd
  start "$1" "$2" c1 >/dev/null 2>&1 || { echo 0; return; }
  wrk -t1 -c1 -d6s "$B$URL" >/dev/null 2>&1
  local best=0 q
  for _ in 1 2 3; do
    q=$(wrk -t1 -c1 -d5s --latency "$B$URL" 2>&1 | awk '/Requests\/sec:/{print $2}')
    awk -v q="$q" -v b="$best" 'BEGIN{exit !(q>b)}' && best=$q
  done
  stop c1
  echo "$best"
}

systemctl stop onpaper >/dev/null 2>&1
echo "路径 $URL · 单连接 c=1 · 3 次 5s 取最好"
for i in 1 2 3; do
  n=$(one "$NEW" "${NEW_CWD:-/root/onpaper}")
  o=$(one "$OLD" "${OLD_CWD:-/root/before}")
  printf '轮 %s  新 %10s  旧 %10s   %s\n' "$i" "$n" "$o" \
    "$(awk -v n="$n" -v o="$o" 'BEGIN{ if(o>0) printf "%+.1f%%", (n/o-1)*100; else print "-" }')"
done
systemctl start onpaper
