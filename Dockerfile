# syntax=docker/dockerfile:1

# ---------- 构建阶段 ----------
# Alpine 版 rust 镜像的默认 target 就是 x86_64-unknown-linux-musl，
# 产物是**完全静态**的二进制（ldd 显示 not a dynamic executable），
# 所以运行阶段不需要任何 libc / libgcc，镜像能压到 ~20MB。
ARG RUST_VERSION=1.100
FROM rust:${RUST_VERSION}-alpine AS builder

# 只用于链接（musl 的 cc 驱动）与产物自检（file）；
# 本项目全部依赖都是纯 Rust，flate2 走 rust_backend、brotli 也是纯 Rust，
# 不需要 zlib/openssl。
RUN apk add --no-cache musl-dev gcc file

# **必须显式打开 crt-static**：从 Rust 1.71 起 `*-linux-musl` 默认是
# 动态链接 musl（`ldd` 会显示 `/lib/ld-musl-x86_64.so.1`），产物仍然依赖
# 运行时的 loader。加上这个特性后才是真正自包含的单文件，镜像我才能
# 说「没有任何动态依赖」。
# 只在这里设，不写进 .cargo/config.toml —— 服务器是 gnu target，
# 带 +crt-static 去静态链 glibc 会直接链接失败。
ENV RUSTFLAGS="-C target-feature=+crt-static"

WORKDIR /build

# 先只拷贝清单，用空 main 把依赖编译好并缓存成一层。
# 之后改业务代码只会重编本 crate，重建镜像快很多。
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY src ./src
COPY templates ./templates
COPY assets ./assets

# 用真实源码重新编译（touch 保证 cargo 认为 main.rs 变了）
RUN touch src/main.rs && cargo build --release --locked

# 静态产物自检：真正自包含的二进制，`file` 应该报 "statically linked"。
# 这一条不是摆设 —— Rust 1.71 之后 musl 默认动态链接，漏了 crt-static
# 就会在这里断掉，而不是等到运行时才发现镜像里少了 loader。
RUN file target/release/onpaper | tee /tmp/file.txt \
    && grep -q "statically linked" /tmp/file.txt

# ---------- 运行阶段 ----------
FROM alpine:3.21 AS runtime

LABEL org.opencontainers.image.title="OnPaper" \
      org.opencontainers.image.description="纸上 · 高性能 Rust 博客引擎" \
      org.opencontainers.image.source="https://github.com/q815881722/onpaper" \
      org.opencontainers.image.licenses="MIT"

# ca-certificates：出站 HTTPS 要用；tzdata：compose 里的 TZ 需要 zoneinfo
# 装完立刻清 apk 索引，别把索引层留在镜像里
RUN apk add --no-cache ca-certificates tzdata \
    && addgroup -g 10001 -S onpaper \
    && adduser -u 10001 -S -D -H -G onpaper -s /sbin/nologin onpaper

WORKDIR /app

COPY --from=builder /build/target/release/onpaper /usr/local/bin/onpaper
COPY --from=builder /build/templates /app/templates
COPY --from=builder /build/assets /app/assets
# 许可证与说明随镜像分发：LABEL 里写了 MIT，镜像里就该有对应文件
COPY LICENSE README.md /app/

# 数据目录（redb 数据库 + uploads 上传文件）
RUN mkdir -p /data && chown 10001:10001 /data
VOLUME ["/data"]

ENV ONPAPER_ADDR=0.0.0.0:8080 \
    ONPAPER_DATA=/data \
    ONPAPER_BASE_URL=http://localhost:8080 \
    ONPAPER_WORKERS=2 \
    RUST_LOG=onpaper=info

USER 10001:10001
EXPOSE 8080

# busybox 的 wget 就够了，不必为 HEALTHCHECK 装 curl
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD wget -q -O /dev/null http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/onpaper"]
