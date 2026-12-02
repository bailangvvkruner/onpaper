# syntax=docker/dockerfile:1

# ---------- 构建阶段 ----------
ARG RUST_VERSION=1.100
FROM rust:${RUST_VERSION}-slim-bookworm AS builder

WORKDIR /build

# 先只拷贝清单，用空 main 把依赖编译好并缓存成一层。
# 之后改业务代码只会重编本 crate，重建镜像快很多。
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release \
    && rm -rf src

COPY src ./src
COPY templates ./templates
COPY assets ./assets

# 用真实源码重新编译（touch 保证 cargo 认为 main.rs 变了）
RUN touch src/main.rs && cargo build --release

# ---------- 运行阶段 ----------
FROM debian:bookworm-slim AS runtime

LABEL org.opencontainers.image.title="OnPaper" \
      org.opencontainers.image.description="纸上 · 高性能 Rust 博客引擎" \
      org.opencontainers.image.source="https://github.com/" \
      org.opencontainers.image.licenses="MIT"

# curl 仅用于 HEALTHCHECK；装完立刻清掉 apt 索引
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates curl; \
    rm -rf /var/lib/apt/lists/*; \
    useradd --system --uid 10001 --user-group --no-create-home --shell /usr/sbin/nologin onpaper

WORKDIR /app

COPY --from=builder /build/target/release/onpaper /usr/local/bin/onpaper
COPY --from=builder /build/templates /app/templates
COPY --from=builder /build/assets /app/assets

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

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/onpaper"]
