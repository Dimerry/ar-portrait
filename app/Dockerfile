# ---------- builder ----------
FROM rust:1-slim-bookworm AS builder

# 构建依赖。fonts-noto-cjk 只装在 builder 里，用来取出 source-han-serif 需要的
# 单个 NotoSerifCJK-Regular.ttc；最终运行镜像不保留整个字体包（约 89MiB）。
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates fonts-noto-cjk \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# 先复制清单做依赖层缓存
COPY Cargo.toml Cargo.lock ./
COPY tracear-core ./tracear-core
RUN mkdir -p src && printf 'fn main(){}\n' > src/main.rs && cargo build --release || true

COPY src ./src
COPY migrations ./migrations
COPY static ./static
# 前端产物不入库：构建前先跑 scripts/build_web.sh（CI 已自动执行）。
# 缺产物时让构建直接失败，避免打出一个首页 503 的空壳镜像。
RUN test -f static/web/dist/index.html || \
    (echo "缺少前端产物 app/static/web/dist：先在仓库根目录运行 bash scripts/build_web.sh" >&2; exit 1)
RUN touch src/main.rs && cargo build --release

# ---------- runtime ----------
FROM debian:bookworm-slim AS runtime

# cups：内置 CUPS 服务端（没有外部 CUPS 时也能打印）
# cups-filters + gutenprint：常见家用喷墨/激光的通用驱动；具体型号可用 AR_PRINT_PPD_MODEL 指定
# 中文字体不装整包：source-han-serif 只从 builder 取一个 TTC（见下方 COPY），
# wqy / arphic 四个包代码里从未引用，已在 0.2.16-exp118 移除。
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates tini ffmpeg libheif1 \
      cups cups-client cups-filters printer-driver-gutenprint libheif-examples \
 && rm -rf /var/lib/apt/lists/* \
 && mkdir -p /run/cups \
 && useradd --system --uid 10001 --home /nonexistent --shell /usr/sbin/nologin arportrait

# CUPS 默认 IdleExitTimeout=60：容器里没有 launchd/socket 激活，闲置 60s 后
# cupsd 自己退出且不会有人再拉起，之后所有打印都会卡在「建队列失败」。
# 内置 CUPS 必须常驻，改成 0 关闭空闲退出。
RUN sed -i 's/^IdleExitTimeout.*/IdleExitTimeout 0/' /etc/cups/cupsd.conf \
 && grep -q '^IdleExitTimeout' /etc/cups/cupsd.conf \
 || echo 'IdleExitTimeout 0' >> /etc/cups/cupsd.conf

COPY --from=builder /src/target/release/ar-portrait /usr/local/bin/ar-portrait

# Leptos 前端产物（构建机 scripts/build_web.sh 生成到 static/web/dist）。
# 直接用 COPY --chmod，避免再跑一层 chmod 把 20MiB 静态文件复制成第二份。
COPY --from=builder --chmod=0755 /src/static /app/static
# 打印边框字体（OFL / 授权可分发字体，已做常用字子集）
COPY --chmod=0755 fonts /app/fonts
# source-han-serif 用的单个 Noto Serif CJK 字体 + OFL 许可证；不装整包 fonts-noto-cjk。
COPY --from=builder --chmod=0644 \
    /usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc \
    /app/fonts/NotoSerifCJK-Regular.ttc
COPY --from=builder --chmod=0644 \
    /usr/share/doc/fonts-noto-cjk/copyright \
    /app/fonts/NotoSerifCJK-LICENSE.txt

ENV AR_PORT=8090 \
    AR_DATA_DIR=/data \
    AR_TRANSCODE_CONCURRENCY=4 \
    AR_DB_POOL=24 \
    AR_DB_CACHE_MB=512 \
    AR_MAX_UPLOAD_MB=1024 \
    AR_LOG_FORMAT=json \
    AR_WEB_DIST=/app/static/web/dist \
    RUST_LOG=info

RUN mkdir -p /data && chown -R arportrait:arportrait /data

USER arportrait
WORKDIR /app
EXPOSE 8090 8091
VOLUME ["/data"]

# 入口先按需拉起内置 CUPS，再运行服务本体
COPY --chmod=0755 docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/docker-entrypoint.sh"]
CMD ["/usr/local/bin/ar-portrait"]
