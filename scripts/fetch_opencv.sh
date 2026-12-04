#!/usr/bin/env bash
# 下载网页扫描跟踪用的 OpenCV.js（约 11 MiB），放到 web/vendor/。
# 不入库；重建镜像前若缺失，scripts/build_web.sh 会失败。
# 固定版本 + SHA-256：CDN 被篡改时不能让恶意 JS 以同源身份进入页面。
set -euo pipefail
cd "$(dirname "$0")/.."
OUT="web/vendor/opencv.js"
SHA256="5ad229d2666fce6803a3af4a569121bd6da8d09d5c164dbafb0d7f758460c25e"
mkdir -p web/vendor
sha_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}
if [ -s "$OUT" ]; then
  got="$(sha_of "$OUT")"
  if [ "$got" = "$SHA256" ]; then
    echo "已存在且校验通过：$OUT"
    exit 0
  fi
  echo "已存在的 $OUT 校验不匹配（$got），重新下载" >&2
  rm -f "$OUT"
fi
URLS=(
  "https://cdn.jsdelivr.net/npm/@techstark/opencv-js@4.11.0-release.1/dist/opencv.js"
  "https://unpkg.com/@techstark/opencv-js@4.11.0-release.1/dist/opencv.js"
)
for u in "${URLS[@]}"; do
  echo "下载 $u"
  if curl -fL --connect-timeout 15 --max-time 300 --retry 2 -o "$OUT.tmp" "$u"; then
    got="$(sha_of "$OUT.tmp")"
    if [ "$got" = "$SHA256" ]; then
      mv "$OUT.tmp" "$OUT"
      echo "完成：$OUT"
      exit 0
    fi
    echo "SHA-256 不匹配：$got（期望 $SHA256），丢弃 $u" >&2
    rm -f "$OUT.tmp"
  fi
done
rm -f "$OUT.tmp"
echo "下载失败；可手动下载 OpenCV.js 到 $OUT" >&2
exit 1
