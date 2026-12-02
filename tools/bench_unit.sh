#!/bin/bash
# 对指定 systemd 单元压测：吞吐 + 每请求 CPU。用于改动前后同机对比。
# 用法：bash bench_unit.sh <unit> <port> [轮数]
set -u
UNIT=${1:-onpaper}
PORT=${2:-18080}
N=${3:-3}
B="http://127.0.0.1:$PORT"

PID=$(systemctl show -p MainPID --value "$UNIT")
TICK=$(getconf CLK_TCK)
cpu() { awk '{print $14+$15}' /proc/"$PID"/stat 2>/dev/null; }

measure() {
  local label="$1"; shift
  local best_q=0 best_us=0 q us b a r
  for _ in $(seq 1 "$N"); do
    b=$(cpu)
    r=$(wrk -t2 -c200 -d12s "$@" 2>&1 | awk '/requests in/{print $1}')
    a=$(cpu)
    q=$(awk -v r="${r:-0}" 'BEGIN{printf "%.0f", r/12.0}')
    us=$(awk -v a="$a" -v b="$b" -v r="${r:-0}" -v t="$TICK" \
         'BEGIN{if (r>0) printf "%.1f", (a-b)/t/r*1000000; else print "0"}')
    if awk -v q="$q" -v best="$best_q" 'BEGIN{exit !(q>best)}'; then best_q=$q; fi
    if [ "$best_us" = "0" ] || awk -v u="$us" -v best="$best_us" 'BEGIN{exit !(u<best)}'; then
      best_us=$us
    fi
  done
  printf '%-22s %8s req/s   %6s µs/req\n' "$label" "$best_q" "$best_us"
}

echo "== 单元 $UNIT（PID $PID） 端口 $PORT =="
measure "文章页 identity" "$B/post/static-blog-builder"
measure "文章页 br" -H "Accept-Encoding: br" "$B/post/static-blog-builder"
measure "首页 identity" "$B/"
measure "首页 gzip" -H "Accept-Encoding: gzip" "$B/"
measure "素材 CSS" "$B/assets/style.css"
measure "healthz" "$B/healthz"
