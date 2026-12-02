#!/bin/bash
# 预热两站缓存，并记录每轮每个 URL 的 TTFB，用来验证「预热后是否真的命中」。
# 用法：bash warm_bench.sh [轮数]
set -u
ROUNDS=${1:-3}

collect() {
  local base=$1
  {
    curl -s "$base/sitemap.xml" | grep -oE '<loc>[^<]+' | sed 's/<loc>//'
    curl -s "$base/" | grep -oE '(href|src)="[^"]+"' | sed 's/.*="//;s/"$//'
  } | sed "s#^$base##" | grep -E '^/' | grep -vE '^/(admin|logout)' | sort -u
}

warm() {
  local port=$1 base="http://127.0.0.1:$1"
  local out=/tmp/warm-$port.tsv
  : >"$out"
  local urls
  urls=$(collect "$base")
  echo "=== $base 共 $(echo "$urls" | wc -l) 个 URL ==="
  for r in $(seq 1 "$ROUNDS"); do
    for u in $urls; do
      local t
      t=$(curl -s -o /dev/null -w '%{time_starttransfer}' "$base$u")
      echo -e "$r\t$u\t$t" >>"$out"
    done
    local med
    med=$(awk -F'\t' -v r="$r" '$1==r{print $3}' "$out" | sort -n | awk '{a[NR]=$1} END{printf "%.2f", a[int((NR+1)/2)]*1000}')
    echo "  第 $r 轮中位 TTFB ${med} ms"
  done
}

warm 18092
warm 18090

echo "=== 首击 vs 命中（同一 URL 第 1 轮 vs 第 3 轮，ms）==="
for p in 18092 18090; do
  echo "[$p]"
  awk -F'\t' '
    $1==1{a[$2]=$3*1000}
    $1==3{b[$2]=$3*1000}
    END{
      for (u in a) if (u in b) printf "  %-34s %8.2f -> %8.2f\n", u, a[u], b[u]
    }' /tmp/warm-$p.tsv | sort -k2 -nr | head -8
done
