# 21 Web 播放与动态照片修复（0.2.11）

> 2026-12-06 注：本文是 0.2.11 的历史修复记录。`/play` 播放页与作品详情的「目标图」入口后来已下线；文末 `curl /play/<id>` 仅用于当时验收，现行 Web 扫描见 `docs/06` §5.1。

本轮处理三个 Web 端反馈，其中第三个的根因不在拆轨本身，而在「拆出来的视频没被作品引用」。

## 一、目标图「返回」跳到了播放页

现象：相册 → 点开作品 → 点「目标图」，在新标签页打开 `/marker/{id}`，点右上角「返回」
却进入了 `/play/{id}`。

原因：`app/static/marker.html` 里把返回按钮写死成：

```js
$("#back").href = "/play/" + encodeURIComponent(id);
```

这是早期「目标图 / 播放页互相跳转」的遗留假设。实际入口是相册详情，且 `target="_blank"`
打开的新标签页 `history.length` 通常为 1，没有可回退的上一页。

修复：

- 默认 `href="/"`，文案改为「返回相册」；
- 若当前标签页确实有同源上一页（同标签页导航场景），点击时 `history.back()`；
- 不再把返回目标写死成播放页。

## 二、播放页横向铺满、竖向裁切

现象：竖图/竖视频在桌面浏览器里按 100% 宽度放大，上下被裁掉，无法完整看到。

原因：`#stage` 用 `display:grid; place-items:center`，但只声明了一个隐式行。
隐式行高由内容撑开，属于「不定高」，此时子项 `max-height:100%` 的百分比无法解析，
按 `none` 处理；`max-width:100%` 仍然生效，于是媒体先横向铺满，实际高度超过视口，
再被 `body{overflow:hidden}` 上下裁切。

修复（`app/static/play.html`）：

- `#stage` 改为 `display:flex`，容器高度由 `position:fixed; inset:0` 确定为视口高度，
  百分比 `max-height` 正常解析；
- 媒体使用 `width:auto;height:auto;max-width:100%;max-height:100%;object-fit:contain`，
  等比缩放到完整可见（留黑边，不裁切）；
- 手势缩放/旋转仍作用在媒体元素上，行为不变。

## 三、HEIF / 动态照片没有拆成「JPG + 视频」

### 拆轨本身是好的

服务端 0.2.9 的流程：

1. 文件头嗅探真实类型（不信任扩展名）；
2. JPEG / HEIC 在尾部 64 MB 内从后往前找 `ftyp` + MP4 品牌；
3. 候选视频切到临时文件，`ffprobe` 验证确有视频流才认；
4. JPEG 在视频起点截断主图；HEIC 先抽轨再 `heif-convert` 转 JPEG。

用 Samsung HEIC 动态照片实测（`photo.heic` / `photo-sg22-ultra.heic`）：
HEIC 尾部确实有 `ftyp mp42`，切出 3 MB 的 HEVC MP4，`ffprobe` 能识别，
`heif-convert` 也能在带尾随 MP4 的情况下正常导出 JPEG。

### 真正的问题：视频成了孤儿

0.2.9 之前构建的客户端（例如 App 1.0.29）只读取上传响应的 `fileName`，不读取
`videoFileName`，创建作品时不传 `videoName`。结果就是：

```
media/<uuid>.jpg   ← 作品主图，已截断
media/<uuid>.mp4   ← 抽出来的视频，没有任何 items 行引用
items.video_name = NULL
```

Web 相册看到的就是「一张不会动的照片」，很容易误判成 HEIF 没拆开。

修复分两层：

1. **创建时兜底**：`POST /api/v1/items` 若没有 `videoName`，按主图同 uuid stem
   查找 `<uuid>.mp4`，存在就自动挂上并进入转码队列；
2. **启动时修复存量**：服务启动后扫描 `video_name IS NULL` 的作品，同样按 stem
   找回视频，条件更新（幂等）后入队转码。已存在的两条孤儿视频会在 0.2.11 首次启动时自动修复。

安全性：只接受 UUID stem。普通「照片 + 视频」是两次独立上传，服务端会生成两个不同
uuid，不会误配；动态照片抽轨才会刻意复用主图的上传 id。

另外 `find_motion_candidates` 补认 QuickTime 品牌 `qt  `，覆盖 MOV 形态的内嵌素材。

### Apple 实况照片仍然无法从 HEIC 里拆

iPhone 实况照片是 **HEIC + 独立 MOV 两个文件**，MOV 不在 HEIC 容器里，服务端无法
从单张 HEIC 中还原。Web 上传弹窗已明确提示：需要把同名 MOV 放到「选择视频」里一并上传。
Android Motion Photo / Samsung HEIC 动态照片才是「视频追加在文件尾部」的形态。

## 四、验收

```bash
# 静态页面
curl -s http://127.0.0.1:8090/marker/<id> | grep '返回相册'
curl -s http://127.0.0.1:8090/play/<id>  | grep 'display:flex'

# 动态照片：作品应带 videoName，且转码完成后 status=ready
curl -s -b cookie.txt http://127.0.0.1:8090/api/v1/items/<id>

# 容器日志应出现
docker logs ar-portrait 2>&1 | grep -E '已挂载孤儿动态视频|已修复孤儿动态视频'
```