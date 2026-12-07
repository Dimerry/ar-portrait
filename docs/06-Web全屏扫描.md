# 06 · Web 全屏扫描（TraceAR）

> 2026-12-07 注：目标图打印页（`/marker/{id}`、`static/marker.html`）、单页/分享目标图 PNG 接口、`variant=marker` 打印任务和 `items.target_name` 字段已彻底移除。本文只保留仍在使用的 Web 扫描链路；`/play` 播放页也已下线，不再维护。

## 1. 入口与目标来源

- 相册、回收站等页面右上角都有「扫描」入口；进入后使用浏览器摄像头。
- 扫描目标来自 `/api/v1/scan/targets`：当前用户可见、带视频的作品；上限 200 个，超出会返回 `truncated`。
- 首次扫描时由 `scan-tracear.js` 用 `compileImage` 把目标编译成 `.tracear`（512px），不落库、不改作品数据；服务端 `/api/v1/scan/marker/{id}` 可返回预编译缓存。
- 每个目标按 `targetFound` / `targetLost` 事件切换对应视频，视频按目标比例居中裁切。

## 2. 跟踪与渲染

- 直接用 TraceAR `update` 事件的 homography 合成屏幕 cover 变换，写成 CSS `matrix3d` 贴视频。
- 四角做运动自适应平滑 + 单角离群抑制 + 凸性校验。
- 目标丢失只隐藏视频；退出扫描释放 worker、摄像头和视频纹理。

## 3. 构建与加载

构建时 `scripts/build_web.sh` 会把 `web/tracear/` 复制到 `app/static/web/dist/tracear/`，页面通过 `/next/tracear/*` 同源加载（TraceAR 的 worker/WASM 不支持 CDN）。`web/theme.js` 也会一并复制，trunk 与 cargo+wasm-bindgen 兜底产物共用同一份主题引导。

> `getUserMedia` 需要 HTTPS 或 localhost；通过 `http://<局域网 IP>:8090` 打开时浏览器会拒绝摄像头。本项目保留 HTTP 与自签名 HTTPS 的现有信任方式，不额外强制跳转或校验证书。

## 4. 已知限制

- 网页端跟踪运行在手机浏览器里，性能与稳定性弱于原生 Android 客户端；对角度变化很大、遮挡严重的画面，建议仍用客户端。
- WebXR 仍不支持 WebXR Image Tracking 标准；APK 端继续使用自己的 TraceAR native 链路。
