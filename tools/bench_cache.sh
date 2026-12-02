#!/bin/bash
# 缓存命中路径的并发对比。两边都已预热，测的是稳态吞吐。
# 用法：bash bench_cache.sh [每项秒数] [轮数]
set -u
D=${1:-20}
N=${2:-2}

parse() {
  awk '
    /Requests\/sec:/ {qps=$2}
    /Socket errors/  {err=$4+$6+$8+$10}
    /^ +50%/ {p50=$2}
    /^ +99%/ {p99=$2}
    END{printf "%s %s %s %s", qps, p50, p99, err+0}
  ' /tmp/wrk.out
}

run() {
  local tag="$1" url="$2" c="$3" enc="$4"
  local extra=()
  [ -n "$enc" ] && extra=(-H "Accept-Encoding: $enc")
  for r in $(seq 1 "$N"); do
    wrk -t2 -c"$c" -d"${D}s" --latency "${extra[@]}" "$url" >/tmp/wrk.out 2>&1
    read -r qps p50 p99 err < <(parse)
    printf '%-26s c=%-4s r=%s  %9s req/s  p50 %-8s p99 %-8s err %s\n' \
      "$tag" "$c" "$r" "$qps" "$p50" "$p99" "$err"
  done
}

echo "===== 无压缩（wrk 默认） ====="
run "OnPaper 首页"   http://127.0.0.1:18092/              100 ""
run "Kite   首页"    http://127.0.0.1:18090/              100 ""
run "OnPaper 首页"   http://127.0.0.1:18092/              400 ""
run "Kite   首页"    http://127.0.0.1:18090/              400 ""
run "OnPaper 文章页" http://127.0.0.1:18092/post/post-01   100 ""
run "Kite   文章页"  http://127.0.0.1:18090/posts/post-01/ 100 ""

echo "===== gzip（贴近真实浏览器） ====="
run "OnPaper 首页"   http://127.0.0.1:18092/              100 "gzip"
run "Kite   首页"    http://127.0.0.1:18090/              100 "gzip"
run "OnPaper 首页"   http://127.0.0.1:18092/              400 "gzip"
run "Kite   首页"    http://127.0.0.1:18090/              400 "gzip"
run "OnPaper 文章页" http://127.0.0.1:18092/post/post-01   100 "gzip"
run "Kite   文章页"  http://127.0.0.1:18090/posts/post-01/ 100 "gzip"
