# syntax=docker/dockerfile:1

# ---------- 构建阶段 ----------
# **在 glibc 宿主上交叉编译到 musl**，而不是直接用 rust:alpine。
#
# 直接用 rust:alpine 会把整个编译都放在 musl target 上，proc-macro 也要
# 编成 musl —— 但 proc-macro 必须是 dylib，musl target 不支持：
#   error: cannot produce proc-macro for `...` as the target
#   `x86_64-unknown-linux-musl` does not support these crate types
# 交叉编译时 proc-macro 按 host（gnu）构建，只有最终产物落到 musl，
# 既拿到静态二进制，又不踩这个坑。
ARG RUST_VERSION=1.100
FROM rust:${RUST_VERSION}-slim-bookworm AS builder

# musl-tools 提供 musl-gcc（链接器）与 musl 的 crt 启动文件
RUN apt-get update \
    && apt-get install -y --no-install-recommends musl-tools file \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add x86_64-unknown-linux-musl

WORKDIR /build

# 真正自包含的静态二进制靠 .cargo/config.toml 里的
# `[target.x86_64-unknown-linux-musl] rustflags = +crt-static` + musl-gcc。
# 不能改成全局 ENV RUSTFLAGS（会打断 proc-macro，见文件里的说明）。
COPY .cargo/config.toml ./.cargo/config.toml

# 先只拷贝清单，用空 main 把依赖编译好并缓存成一层。
# 之后改业务代码只会重编本 crate，重建镜像快很多。
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --target x86_64-unknown-linux-musl --locked \
    && rm -rf src

COPY src ./src
COPY templates ./templates
COPY assets ./assets

# 用真实源码重新编译（touch 保证 cargo 认为 main.rs 变了）
RUN touch src/main.rs \
    && cargo build --release --target x86_64-unknown-linux-musl --locked

# 静态产物自检：真正自包含的二进制，`file` 应该报 "statically linked"。
# 这一条不是摆设 —— 漏了 crt-static、或者只加 crt-static 但仍是 PIE，
# 都会在这里断掉（PIE 下 file 会写 interpreter /lib/ld-musl-*.so.1），
# 而不是等到运行时才发现镜像里少了 loader。
RUN BIN=target/x86_64-unknown-linux-musl/release/onpaper; \
    file "$BIN" | tee /tmp/file.txt; \
    grep -q "statically linked" /tmp/file.txt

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

# 程序、模板、资源都放在 /app 并归运行用户所有：后台「设置 → 程序更新」
# 需要在运行时原子替换它们。放 /usr/local/bin 会让非 root 容器无法自更新。
COPY --from=builder /build/target/x86_64-unknown-linux-musl/release/onpaper /app/onpaper
COPY --from=builder /build/templates /app/templates
COPY --from=builder /build/assets /app/assets
# 许可证与说明随镜像分发：LABEL 里写了 MIT，镜像里就该有对应文件
COPY LICENSE README.md /app/

# 数据目录（redb 数据库 + uploads 上传文件）
RUN mkdir -p /data && chown 10001:10001 /data \
    && chown -R 10001:10001 /app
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

ENTRYPOINT ["/app/onpaper"]
