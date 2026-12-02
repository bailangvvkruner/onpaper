#!/bin/bash
PID=$(systemctl show -p MainPID --value onpaper)
TICK=$(getconf CLK_TCK)
cpu() { awk '{print $14+$15}' /proc/$PID/stat; }

sweep() {
  local url="$1"
  for c in 1 8 32 100 200 400; do
    local b=$(cpu)
    local r=$(wrk -t2 -c$c -d8s "$url" 2>&1 | grep 'requests in' | awk '{print $1}')
    local a=$(cpu)
    awk -v c="$c" -v r="$r" -v a="$a" -v b="$b" -v t="$TICK" \
      'BEGIN{printf "  c=%-4s %8.0f req/s   %6.1f µs CPU/req\n", c, r/8.0, (a-b)/t/r*1000000}'
  done
}

echo "文章页："
sweep http://127.0.0.1:18080/post/static-blog-builder
echo "healthz："
sweep http://127.0.0.1:18080/healthz
