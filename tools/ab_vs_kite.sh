#!/usr/bin/env bash
# OnPaper（优化后）vs Kite 同机对比。
# 关键点：顺序执行 —— 同一时刻只有一个被测服务在跑，各自独占 2 vCPU；
# 线上 onpaper 服务不停机，压测实例走 18081，Kite 走 18090。
set -u

OP=http://127.0.0.1:18081
KT=http://127.0.0.1:18090
KITE_DIR=/root/kite-site
KITE_BIN=${KITE_BIN:-/root/kite/kite-new}
ROUNDS=${ROUNDS:-2}
LIVE=http://127.0.0.1:18080

OPPOST=$(curl -s -m 5 "$LIVE"/ | grep -o 'href="/post/[^"]*"' | head -1 | sed 's/href="//;s/"//')
[ -z "$OPPOST" ] && OPPOST=/
KTPOST=/posts/post-01/

cleanup() {
  systemctl stop bench-op >/dev/null 2>&1
  systemctl reset-failed bench-op >/dev/null 2>&1
  pkill -f "$KITE_BIN run" >/dev/null 2>&1
  sleep 0.6
}
trap cleanup EXIT

start_op() {
  systemctl reset-failed bench-op >/dev/null 2>&1
  systemd-run --unit=bench-op --working-directory=/root/onpaper \
    --setenv=ONPAPER_ADDR=0.0.0.0:18081 --setenv=ONPAPER_DATA=/root/ab-new \
    --setenv=ONPAPER_RATE_DYNAMIC=100000000 --setenv=ONPAPER_RATE_ASSETS=100000000 \
    --setenv=RUST_LOG=onpaper=warn /root/onpaper/target/release/onpaper >/dev/null 2>&1
  for _ in $(seq 1 80); do curl -sf -o /dev/null "$OP/" && return 0; sleep 0.2; done
  echo "onpaper 启动失败"; return 1
}

start_kite() { # $1 = 额外参数（空 或 --cache）
  ( cd "$KITE_DIR" && setsid nohup "$KITE_BIN" run -p 18090 --quiet \
      --open=false --watch=false --live-reload=false $1 >/tmp/kite.log 2>&1 & )
  for _ in $(seq 1 200); do curl -sf -o /dev/null "$KT/" && return 0; sleep 0.25; done
  echo "kite 启动失败（$1）"; tail -5 /tmp/kite.log; return 1
}

rss() { # $1 = unit 或进程名
  local pid
  if [ "$1" = bench-op ]; then
    pid=$(systemctl show bench-op -p MainPID --value 2>/dev/null)
  else
    pid=$(pgrep -f "$KITE_BIN run" | head -1)
  fi
  [ -n "${pid:-}" ] && [ "$pid" != "0" ] && ps -o rss= -p "$pid" 2>/dev/null | awk '{printf "%.1f", $1/1024}' || printf "-"
}

bench() { # url threads conns tries -> "bestqps p99"
  local best=0 lat=0 q p out
  for _ in $(seq 1 "$4"); do
    out=$(wrk -t"$2" -c"$3" -d8s --latency "$1" 2>&1)
    q=$(echo "$out" | awk '/Requests\/sec:/{print $2}')
    p=$(echo "$out" | awk '/^ +99%/{print $2}')
    [ -z "$q" ] && continue
    if awk -v q="$q" -v b="$best" 'BEGIN{exit !(q>b)}'; then best=$q; lat=$p; fi
  done
  printf '%s %s' "$best" "$lat"
}

warm() { wrk -t1 -c50 -d2s "$1" >/dev/null 2>&1; }

echo "ROUNDS=$ROUNDS  OPPOST=$OPPOST  KTPOST=$KTPOST"
echo "variant round scenario qps p99 rss_mb"

for round in $(seq 1 "$ROUNDS"); do
  for v in op kite kite-cache; do
    cleanup
    case "$v" in
      op)         start_op || break ;;
      kite)       start_kite "" || break ;;
      kite-cache) start_kite "--cache" || break ;;
    esac

    if [ "$v" = op ]; then S=$OP; P=$OPPOST; U=bench-op; else S=$KT; P=$KTPOST; U=kite; fi
    M=$(rss "$U")

    warm "$S/"; warm "$S$P"

    read -r q p <<<"$(bench "$S/"        2 200 3)"; echo "$v $round home_c200 $q $p $M"
    read -r q p <<<"$(bench "$S/"        1 100 3)"; echo "$v $round home_c100 $q $p $M"
    read -r q p <<<"$(bench "$S$P"       1 100 3)"; echo "$v $round post_c100 $q $p $M"
    read -r q p <<<"$(bench "$S/"        1 1   2)"; echo "$v $round home_c1   $q $p $M"
  done
done

cleanup
echo "DONE"
