#!/usr/bin/env bash
# 构建 Leptos 前端（CSR）并落到 app/static/web/dist，供 Docker build 打进去
#
# 首选：trunk（自动 hash、压缩、modulepreload）
# 兜底：cargo + wasm-bindgen（无 trunk 时可用，产物不带 hash，同样能跑）
#
# 产物 index.html 用 /next/ 绝对路径引用 wasm/js，因此 / 与 /next/ 共用同一份产物；
# 同时后端为 ar-portrait-web.js / ar-portrait-web_bg.wasm / style.css 注册了根路径别名。
#
# 依赖：rustup（wasm32-unknown-unknown）、trunk 或 wasm-bindgen-cli
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(pwd)"
WEB="$ROOT/web"
OUT="$ROOT/app/static/web/dist"
PUBLIC_URL="/next/"

rustup target list --installed 2>/dev/null | grep -q wasm32-unknown-unknown || \
  rustup target add wasm32-unknown-unknown

mkdir -p "$OUT"

if command -v trunk >/dev/null 2>&1; then
  echo "==> 使用 trunk 构建"
  (cd "$WEB" && trunk build --release --dist "$OUT" --public-url "$PUBLIC_URL")
else
  echo "==> 未找到 trunk，改用 cargo + wasm-bindgen"
  command -v wasm-bindgen >/dev/null 2>&1 || {
    echo "缺少 wasm-bindgen。安装：cargo install wasm-bindgen-cli --version <与 Cargo.lock 中 wasm-bindgen 同版本>" >&2
    exit 1
  }
  TARGET_DIR="${CARGO_TARGET_DIR:-$WEB/target}"
  (cd "$WEB" && CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --target wasm32-unknown-unknown)
  wasm-bindgen --target web --no-typescript \
    --out-dir "$OUT" --out-name ar-portrait-web \
    "$TARGET_DIR/wasm32-unknown-unknown/release/ar-portrait-web.wasm"
  cp "$WEB/style.css" "$OUT/style.css"
  cat > "$OUT/index.html" <<HTML
<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
    <meta name="theme-color" content="#f7f5f2" />
    <title>AR Portrait</title>
    <link rel="icon" type="image/png" href="${PUBLIC_URL}logo.png" />
    <link rel="apple-touch-icon" href="${PUBLIC_URL}logo.png" />
    <link rel="stylesheet" href="${PUBLIC_URL}style.css" />
    <link rel="modulepreload" href="${PUBLIC_URL}ar-portrait-web.js" />
    <script src="${PUBLIC_URL}scan-tracear.js"></script>
    <script src="${PUBLIC_URL}theme.js"></script>
  </head>
  <body>
    <script type="module">
      import init from "${PUBLIC_URL}ar-portrait-web.js";
      init();
    </script>
  </body>
</html>
HTML
fi

# Web 扫描跟踪：TraceAR（Rust/WASM），扫描覆盖视频用 homography 直接贴。
cp "$WEB/scan-tracear.js" "$OUT/scan-tracear.js"
# 主题引导脚本：trunk 与兜底产物共用，避免兜底路径丢主题切换。
cp "$WEB/theme.js" "$OUT/theme.js"

# Web 端扫图引擎：TraceAR（Rust/WASM）。
# 产物不进 git 的 dist，构建时复制；扫描页通过 /next/tracear/* 加载。
mkdir -p "$OUT/tracear"
cp -R "$WEB/tracear/." "$OUT/tracear/"

# 浏览器 favicon / PWA 图标统一复用 Android 客户端 logo
cp "$WEB/logo.png" "$OUT/logo.png"

echo
echo "产物目录：$OUT"
ls -lh "$OUT"
