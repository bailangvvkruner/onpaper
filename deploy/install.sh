#!/usr/bin/env bash
# OnPaper 一键部署（systemd + 独立用户）
# 用法：sudo ./deploy/install.sh https://blog.example.com
set -euo pipefail

DOMAIN="${1:-http://127.0.0.1:8080}"
PORT="${PORT:-8080}"
APP_DIR=/opt/onpaper
DATA_DIR=/var/lib/onpaper
SERVICE_USER=onpaper

if [[ $EUID -ne 0 ]]; then
  echo "请用 root 或 sudo 运行" >&2
  exit 1
fi

command -v cargo >/dev/null || { echo "未找到 cargo，请先安装 Rust" >&2; exit 1; }

echo "== 1/5 编译 release 版本 =="
cargo build --release

echo "== 2/5 安装文件到 $APP_DIR =="
install -d "$APP_DIR/templates" "$APP_DIR/assets"
cp -r templates/. "$APP_DIR/templates/"
cp -r assets/. "$APP_DIR/assets/"

echo "== 3/5 创建运行用户与数据目录 =="
id -u "$SERVICE_USER" >/dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin "$SERVICE_USER"
install -d -o "$SERVICE_USER" -g "$SERVICE_USER" "$DATA_DIR"
# 程序与静态资源归运行用户所有：后台「设置 → 程序更新」要原子替换它们。
# 放在 /usr/local/bin 且属 root 的话，非 root 服务装不上更新包。
install -m755 -o "$SERVICE_USER" -g "$SERVICE_USER" target/release/onpaper "$APP_DIR/onpaper"
chown -R "$SERVICE_USER:$SERVICE_USER" "$APP_DIR"

echo "== 4/5 写入 systemd 单元 =="
cat >/etc/systemd/system/onpaper.service <<EOF
[Unit]
Description=OnPaper Blog Engine
After=network.target

[Service]
Type=simple
User=$SERVICE_USER
Group=$SERVICE_USER
WorkingDirectory=$APP_DIR
Environment=ONPAPER_ADDR=127.0.0.1:$PORT
Environment=ONPAPER_DATA=$DATA_DIR
Environment=ONPAPER_BASE_URL=$DOMAIN
Environment=ONPAPER_WORKERS=$(nproc)
Environment=RUST_LOG=onpaper=info
# 后台安装更新后优雅退出，由下面的 Restart=always 拉起新版本
Environment=ONPAPER_AUTO_RESTART=1
ExecStart=$APP_DIR/onpaper
Restart=always
RestartSec=2
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=$DATA_DIR $APP_DIR
LimitNOFILE=65535

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable --now onpaper
sleep 1
systemctl --no-pager --lines=12 status onpaper || true

echo
echo "== 5/5 完成 =="
echo "站点地址：$DOMAIN   （本机监听 127.0.0.1:$PORT，请用 Nginx 反代）"
echo "初始密码：$DATA_DIR/initial-admin.txt  —— 登录后请删除该文件"
echo
echo "Nginx 反代片段："
echo "  location / {"
echo "    proxy_pass http://127.0.0.1:$PORT;"
echo "    proxy_http_version 1.1;"
echo "    proxy_set_header Host \$host;"
echo "    proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;"
echo "    proxy_set_header X-Forwarded-Proto \$scheme;"
echo "  }"
