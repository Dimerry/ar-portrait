---
AIGC:
    Label: "1"
    ContentProducer: 001191440300708461136T1XGW3
    ProduceID: 94671c18c6c18a5004571366ea691900_e14b1bc8e9b011f1b13a525400de85a5
    ReservedCode1: yzeo+0b/ceDm8RVX5yyJ//5F5+T6o9usO3WXt/HyEDsWj330AYrF2KlaY7nAJfGN9cpLcCMvOzlY0w/qIaD4+dskR4Dfvk3cOmk/dH9coIrq5D1dFTbZyH03OZh/Cw/oQAlx/8OaWUXhwXRFozAjDPtsapw7Kjls3T2yD1fzuGJFgunlQOJy1kn79is=
    ContentPropagator: 001191440300708461136T1XGW3
    PropagateID: 94671c18c6c18a5004571366ea691900_e14b1bc8e9b011f1b13a525400de85a5
    ReservedCode2: yzeo+0b/ceDm8RVX5yyJ//5F5+T6o9usO3WXt/HyEDsWj330AYrF2KlaY7nAJfGN9cpLcCMvOzlY0w/qIaD4+dskR4Dfvk3cOmk/dH9coIrq5D1dFTbZyH03OZh/Cw/oQAlx/8OaWUXhwXRFozAjDPtsapw7Kjls3T2yD1fzuGJFgunlQOJy1kn79is=
---

# 11 · AI 粗定位恢复 & 方案 A 侧栏回归

本轮针对手机端三条反馈的处理记录，版本 `ar-portrait:0.1.3`。

## 一、AI 粗定位恢复（原被关闭）

线上容器此前未挂载模型目录，`AR_REQUIRE_MODEL=false` 下引擎空转，`/api/v1/ai/identify` 不可用。

| 项 | 处理 |
|---|---|
| 模型 | 由旧工程 `ai/models/vision_model_quantized.onnx`（85 MB，CLIP ViT-B/32 Q1）复制到 `models/` |
| 挂载 | 容器 `-v models:/opt/ar-portrait/models:ro`，`AR_MODEL_PATH` 指向该文件 |
| 索引 | 启动时对 `data/media` 建索引，当前 `indexed=2` |
| 接口实测 | `GET /api/v1/ai/status` → `enabled=true, modelLoaded=true`；`POST /api/v1/ai/identify` 返回候选，命中项 `score 0.953（high）` |

前端左侧导航「AI 粗定位」已可直接拖图上传，返回候选列表并跳转播放页。

## 二、旧版残留清理（第二批）

| 位置 | 处理 |
|---|---|
| `static/share.html` | 原深色旧皮肤，改为方案 A 浅色 + 品牌蓝，与主应用一致 |
| `static/marker.html`（已删除） | 当时品牌色统一为 `#2563eb`；目标图功能已移除 |
| `static/play.html` | 保留深色沉浸播放（视频场景刻意深色，非旧版残留） |
| 主题悬浮块 | 原为「主题 A 浅色 / B 暗色 / C 暖色」长条浮窗，收为右下角 36px 圆点，点开才展开列表，不遮挡内容 |
| `/classic` | 上一轮已删除，现 404 |

## 三、方案 A 移动端布局回归

问题：手机上 `@media (max-width:880px)` 曾把侧栏折成顶部横排，与最初方案 A 的「左侧一列」不符。

修复：`880px` 以下改为 **72px 固定左栏**，与桌面 248px 同构：

| 断点 | 侧栏 | 导航方向 |
|---|---|---|
| > 880px | 248px，含 Logo/分组标题/存储条/用户卡 | 纵向 |
| ≤ 880px | 72px，图标 + 9.5px 小字，Logo 与存储条隐藏，底部头像+退出 | 纵向 |

实测：`sidebar rect = (0, 0, 72, 900)`，`nav flex-direction = column`。

## 四、验证

| 检查 | 结果 |
|---|---|
| `/` | 200 |
| `/api/v1/ai/status` | enabled=true、modelLoaded=true、indexed=2 |
| `/api/v1/ai/identify` | 200，命中 score 0.953 |
| 桌面 1440 | 侧栏 248×900，column |
| 手机 430 | 侧栏 72×900，column；相册缩略图正常 |
| 主题圆点 | 默认收起显示当前主题字母，点开三项列表 |

*（内容由AI生成，仅供参考）*
