# 20 动态照片（HEIF / Motion Photo）拆解

## 一、目标

一张「动态照片」上传后，服务端要产出**两样东西**：

1. 主图（JPEG，供浏览器、缩略图、打印使用）
2. 内嵌的那段视频（MP4，作为作品的叠加视频，手机对准照片即可播放）

这样用户在 Web 或 App 里上传一张手机动态照片，作品直接就"活"了，不需要手工再挑一段视频。

## 二、支持范围

| 来源 | 形态 | 支持 |
|---|---|---|
| Android Motion Photo（Google 相册导出、多数国产机「动态照片」） | JPEG 文件尾部追加一个完整 MP4，XMP 里有 `MicroVideoOffset` | ✅ 自动抽轨 |
| Samsung / 部分机型的 HEIC 动态照片 | HEIC 尾部追加一个完整 MP4（`MotionPhoto_Data` 标记后，`ftyp mp42`） | ✅ 自动抽轨（已用真实 HEIC 样本验证） |
| Apple Live Photo | **HEIC + 独立 MOV 两个文件**，视频不在 HEIC 里 | ❌ 需用户把 MOV 作为视频一起上传 |

Apple Live Photo 不是"内嵌"，任何服务端都没法从 HEIC 里抠出那段 MOV——这是格式差异，不是实现缺陷。Web 上传弹窗支持"照片 + 视频"分别选择，正好覆盖这种场景。

## 三、实现

```
上传 → 落临时文件 → 文件头嗅探
        ├─ HEIC/JPEG：从文件尾部 64MB 内**从后往前**找 ftyp + MP4 品牌
        │      → 每个候选按 (box 起点 … EOF) 切成临时 .mp4
        │      → ffprobe 校验「真有视频流」才认，否则丢弃继续找下一个候选
        │      → 成功：落到 media/<id>.mp4，响应返回 videoFileName
        │      → JPEG：主图在视频起点处 set_len 截断，避免带一坨二进制垃圾
        ├─ HEIC：heif-convert 转 JPEG（主图）
        └─ MP4：原样入库，交给转码 worker
```

关键取舍：

- **用 ffprobe 做最终判据**，而不是只信字节特征。EXIF/XMP 里出现 `ftyp` 字样很常见，
  只靠扫描会把普通照片误判成动态照片。
- **从后往前扫**：动态照片的视频一定在尾部，先命中、也最快。
- **失败不报错**：抽不到视频就只存照片，行为退化为普通图片上传，不会让整次上传失败。
- **视频必须被作品引用**：抽出来的视频与主图共用同一个 uuid stem；即使客户端没把
  `videoFileName` 传给创建接口，服务端也会在创建时 / 启动时按 `<uuid>.mp4` 自动挂回
  （0.2.11，见 `docs/21`）。

## 四、客户端怎么用

上传接口 `POST /api/v1/media` 的响应多了一个字段：

```json
{ "fileName": "…jpg", "mime": "image/jpeg",
  "videoFileName": "…mp4", "convertedFrom": "heic",
  "sha256": "…", "sizeBytes": 98420 }
```

`videoFileName` 为空表示这张不是动态照片。客户端创建作品时把它作为 `videoName` 传进去即可：

- Web：上传弹窗里没单独选视频时自动采用 `videoFileName`
- App：`uploadCapture()` 在没有单独录视频时自动采用它

服务端随后按普通视频流程转 H.264，作品状态从 `processing` 变为 `ready`。

## 五、客户端上传约束

App（1.0.30 起）：**一次只能上传 1 张照片，可选带 1 段视频**。

- 只选视频 → 直接提示「请上传一张照片」，不发起上传（作品必须有主图）
- 多选照片/视频 → 只保留第一张照片与第一段视频，其余忽略并提示
- 选择器同时放开 `image/*` 与 `video/*`（此前写死 `image/*`，视频根本选不进来）
- 视频 MIME 认 mp4 / mov（服务端 0.2.9 起嗅探 `qt  ` 品牌，.mov 可以直接传）

Web 上传弹窗仍是"多张照片 + 多段视频按下标配对"，与 App 的 1+1 规则不同是有意的：
桌面端批量入库更顺手，手机端一次一条更符合拍摄场景。

## 六、限制与排查

| 限制 | 说明 |
|---|---|
| 视频必须在文件**尾部 64MB** 内 | 扫描窗口上限；正常动态照片的视频只有几 MB |
| 视频必须是可独立解析的 MP4 | 部分 HEIF 把视频拆成多个 extent，切出来 ffprobe 不认，就只会保留照片 |
| 抽轨失败不影响主图 | 日志里能看到 `动态照片抽轨成功/失败`，`/api/v1/media` 响应里 `videoFileName` 为 null |

排查一条动态照片有没有被拆开：

```bash
# 容器内看抽轨日志
docker logs ar-portrait 2>&1 | grep -E '动态照片|media uploaded'
# 直接看文件里是不是真有 MP4
docker exec ar-portrait sh -c 'ffprobe -v error -select_streams v:0 -show_entries stream=codec_name -of csv=p=0 /data/media/<id>.mp4'
```

## 七、与 HEIC 转 JPEG 的关系

HEIC 的两个"坏事"要分开看：

- HEIC **主图**：浏览器（Safari 除外）与缩略图链路解不了 → 入库即转 JPEG（`docs/18` 之后的 0.2.8 起）
- HEIC **动态部分**：是 HEVC 编码的 MP4，必须单独抽出来当视频 → 本文档描述的抽轨

两件事互不影响：转 JPEG 只用主图，抽轨发生在转码之前（原始 HEIC 还在时）。