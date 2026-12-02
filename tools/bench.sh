#!/bin/bash
# 固定负载下测量「每请求 CPU 开销」——比 req/s 稳定得多
PID=$(systemctl show -p MainPID --value onpaper)
TICK=$(getconf CLK_TCK)
cpu() { awk '{print $14+$15}' /proc/$PID/stat; }

measure() {
  local label="$1"; shift
  local b=$(cpu)
  local r=$(wrk -t2 -c200 -d12s "$@" 2>&1 | grep 'requests in' | awk '{print $1}')
  local a=$(cpu)
  awk -v l="$label" -v r="$r" -v a="$a" -v b="$b" -v t="$TICK" \
    'BEGIN{printf "%-14s %8.0f req/s   %6.1f µs CPU/req\n", l, r/12.0, (a-b)/t/r*1000000}'
}

measure "文章页" http://127.0.0.1:18080/post/static-blog-builder
measure "文章页+br" -H "Accept-Encoding: br" http://127.0.0.1:18080/post/static-blog-builder
measure "首页" http://127.0.0.1:18080/
measure "素材CSS" http://127.0.0.1:18080/assets/style.css
measure "healthz" http://127.0.0.1:18080/healthz

echo "--- 冷启动首字节（清空缓存后第一次请求）---"
rm -f /tmp/c.txt
PW=$(sed -n 2p /root/onpaper/data/initial-admin.txt)
curl -s -c /tmp/c.txt -o /dev/null -X POST -d "username=admin&password=$PW" http://127.0.0.1:18080/admin/login
CSRF=$(grep op_csrf /tmp/c.txt | awk '{print $7}')
curl -s -b /tmp/c.txt -o /dev/null -X POST -d "_csrf=$CSRF" http://127.0.0.1:18080/admin/cache/clear
sleep 0.3
for u in / /post/static-blog-builder; do
  printf '%-30s ' "$u"
  curl -s -o /dev/null -w 'TTFB %{time_starttransfer}s  total %{time_total}s\n' "http://127.0.0.1:18080$u"
done
