#!/usr/bin/env bash
# 冷启动与构建耗时：不碰线上 18080，用 18082 / 18091 两个旁路端口。
set -u
KITE_BIN=/root/kite/kite-new
KITE_DIR=/root/kite-site

probe() { # $1=url -> 毫秒
  local t0 t1
  t0=$(date +%s%N)
  for _ in $(seq 1 3000); do
    curl -sf -o /dev/null "$1" && break
    sleep 0.01
  done
  t1=$(date +%s%N)
  echo $(( (t1 - t0) / 1000000 ))
}

echo "== 进程启动到第一个 200 =="
for i in 1 2 3; do
  systemctl reset-failed cold-op >/dev/null 2>&1
  systemd-run --unit=cold-op --working-directory=/root/onpaper \
    --setenv=ONPAPER_ADDR=0.0.0.0:18082 --setenv=ONPAPER_DATA=/root/ab-new \
    --setenv=ONPAPER_RATE_DYNAMIC=100000000 --setenv=ONPAPER_RATE_ASSETS=100000000 \
    --setenv=RUST_LOG=onpaper=warn /root/onpaper/target/release/onpaper >/dev/null 2>&1
  echo "  onpaper #$i $(probe http://127.0.0.1:18082/)ms"
  systemctl stop cold-op >/dev/null 2>&1
  sleep 0.5
done

for i in 1 2 3; do
  ( cd "$KITE_DIR" && setsid nohup "$KITE_BIN" run -p 18091 --quiet \
      --open=false --watch=false --live-reload=false >/tmp/kite-cold.log 2>&1 & )
  echo "  kite    #$i $(probe http://127.0.0.1:18091/)ms"
  # 第二次请求：进程已热、站点已建好
  echo "  kite    #$i 第二次 $(curl -s -o /dev/null -w '%{time_total}' http://127.0.0.1:18091/)s"
  pkill -f "$KITE_BIN run" >/dev/null 2>&1
  sleep 0.6
done

echo "== kite build 全量构建（同一份站点） =="
for i in 1 2 3; do
  t0=$(date +%s%N)
  ( cd "$KITE_DIR" && "$KITE_BIN" build --quiet >/dev/null 2>&1 )
  t1=$(date +%s%N)
  echo "  build #$i $(( (t1 - t0) / 1000000 ))ms"
done

echo "== 页面体积 =="
curl -s -o /dev/null -w "  onpaper 首页 %{size_download}B\n" http://127.0.0.1:18080/
echo "DONE"
