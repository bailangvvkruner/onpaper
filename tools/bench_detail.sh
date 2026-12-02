#!/bin/bash
# 补充测量：kite 的启动预热成本、每请求 CPU、常驻内存。
# 用法：bash bench_detail.sh
set -u

echo "===== 1. Kite 启动预热（--cache 的 warm 阶段） ====="
systemctl stop kite-bench 2>/dev/null
systemctl reset-failed kite-bench 2>/dev/null
journalctl --rotate >/dev/null 2>&1
journalctl --vacuum-time=1s >/dev/null 2>&1
systemd-run --unit=kite-bench --working-directory=/root/kite-site \
  --setenv=HOME=/root \
  /root/kite/kite serve --addr 0.0.0.0:18090 --cache --live-reload=false --watch=false >/dev/null 2>&1

for i in $(seq 1 100); do
  if journalctl -u kite-bench --no-pager -o cat 2>/dev/null | grep -q 'pages warmed'; then break; fi
  sleep 0.1
done
journalctl -u kite-bench --no-pager -o cat 2>/dev/null | grep -E 'pages warmed|site loaded'

echo "===== 2. 每请求 CPU 开销（wrk -t2 -c200 -d12s，无压缩） ====="
cpu() { awk '{print $14+$15}' /proc/"$1"/stat; }
TICK=$(getconf CLK_TCK)

probe() {
  local name=$1 pid=$2 url=$3
  local b a r
  b=$(cpu "$pid")
  r=$(wrk -t2 -c200 -d12s "$url" 2>&1 | awk '/requests in/{print $1}')
  a=$(cpu "$pid")
  awk -v n="$name" -v r="$r" -v a="$a" -v b="$b" -v t="$TICK" \
    'BEGIN{printf "  %-10s %8.0f req/s   %6.1f µs CPU/req\n", n, r/12.0, (a-b)/t/r*1000000}'
}

OP_PID=$(systemctl show -p MainPID --value onpaper-bench)
KITE_PID=$(systemctl show -p MainPID --value kite-bench)
echo "  onpaper pid=$OP_PID  kite pid=$KITE_PID"
probe "OnPaper" "$OP_PID" http://127.0.0.1:18092/
probe "Kite"    "$KITE_PID" http://127.0.0.1:18090/

echo "===== 3. 常驻内存（VmRSS） ====="
for n in onpaper-bench kite-bench; do
  pid=$(systemctl show -p MainPID --value "$n")
  printf '  %-14s %s\n' "$n" "$(awk '/VmRSS/{print $2" "$3}' /proc/$pid/status)"
done

echo "===== 4. 首页响应头对比 ====="
for u in http://127.0.0.1:18092/ http://127.0.0.1:18090/; do
  echo "  [$u]"
  curl -sI -H 'Accept-Encoding: gzip' "$u" | grep -iE '^(HTTP|content-length|content-encoding|cache-control|etag|vary)' | sed 's/^/    /'
done
