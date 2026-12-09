# AR Portrait

把纸质照片变成动态影像的家庭 AR 相册。上传照片与视频，排版打印成实体照片，用设备端（本项目自带 web 端，android推荐 PhotonCamera-ar-portrait）对准照片即可看到照片「动」起来。

服务端是单个 Rust 二进制：axum 提供 API，Leptos（CSR/WASM）提供 Web 界面，SQLite 存元数据，Docker 单容器交付。

## 相关项目

本仓库是服务端 + Web 管理端，覆盖账号、作品、媒体、打印、家庭、分享与客户端分发。Web 端内置全屏扫描：浏览器摄像头采集 → TraceAR 图像跟踪 → 用 homography 把关联视频原位贴到实体照片上；iOS/Android 浏览器可用，SDK 约 95 KiB。设备端客户端提供更稳的连续跟踪与性能，本服务通过 `/api/v1`、`/api/app/*` 把素材、匹配与分发能力开放给包括 PhotonCamera-ar-portrait、ar-portrait-Android 在内的任何客户端。

- [PhotonCamera-ar-portrait](https://github.com/Dimerry/PhotonCamera-ar-portrait)：**后续推荐的 Android 客户端**。通过对 PhotonCamera 非官方修改而来，基于 Camera2，可探测厂商公开与隐藏相机 ID，直接切换超广角/主摄/长焦；包体明显更大，功能更多（LUT/色彩配方、不限张数高速连拍、多帧合成/超分辨率、多厂商动态照片、AI 虚化、幻影模式、AI 仿色、TraceAR 扫描/叠加）。
- [ar-portrait-Android](https://github.com/Dimerry/ar-portrait-Android)：历史 Android 客户端。`main` 1.3.0 是**最后一个版本**，基于 CameraX，连接本服务后获得云端素材库、家庭、回收站、打印等功能，两者详细对比见 [Android 客户端版本比较](https://github.com/Dimerry/ar-portrait-Android#客户端版本比较)。；`offline` 1.3.0 起只做有限维护，是纯本地版本，不依赖也不能连接本服务。


各仓库独立开发、独立发版，代码不混放：本仓库不含 Android 客户端代码，Android 仓库也不含本服务端与 Web 前端；Web 前端只在 `web/`，不是 Android 项目的一部分。

---

## 功能

| 模块 | 能力 |
|---|---|
| 账号 | 首次启动自动创建管理员；Argon2id 口令哈希；Cookie / Bearer 双通道会话；CSRF 双提交校验；登录限速；改密踢出其它会话 |
| 作品 | 记录增删改查、分页检索、状态筛选、软删除与回收站恢复、容量统计 |
| 媒体 | 流式上传（不整包进内存）、magic bytes 校验真实类型、HTTP Range 断点读取；**HEIC 入库即转 JPEG**（libheif `heif-convert`）；**动态照片自动拆成照片+视频**（抽出内嵌 MP4，见 `docs/20`）；视频转 H.264（ffmpeg）；上传文件按 `uploads` 表记录归属，建条目/补挂视频只能引用本人上传的文件（旧数据按作品 owner 回填） |
| 打印 | 4×6 单片打印、2～9 张拼版；按打印机记录自动建 CUPS 队列（内置 cupsd 或外部 CUPS）；连接时读取 IPP 型号/状态；按 IPP/Socket 走网络，USB 打印机需先在网络侧转成 IPP/Socket；失败重试、打印记录留档 |
| 家庭 | 家庭组共享作品，按成员权限隔离 |
| 分享 | 生成带时效的分享链接与二维码，对外地址由 `AR_PUBLIC_URL` 决定 |
| 目标识别 | 浏览器 TraceAR 图像跟踪 / Android 客户端 TraceAR native；不依赖外部模型 |
| 客户端分发 | App 版本与最低版本管控，`/api/app/latest` 与 `/api/app/download/{name}` 提供客户端下载（Android 客户端自 1.0.50 起默认改用 GitHub Releases；自建迭代可让客户端指向 `/api/app/latest`，见 Android README） |
| 运维 | `/healthz` 存活、`/readyz` 就绪（数据库与目录检查）、存储用量、衍生缓存清理、残留任务巡检回收 |
| 部署 | 默认 HTTP `8090`；上传证书后同时监听 HTTPS `8091`，也可继续由反向代理终结 TLS；见「系统 → 网络与 HTTPS」 |

> 打印链路已在实际打印机上验证基本出纸。不同机型的 PPD/驱动、纸张规格和边距仍需按实际设备微调：无 AirPrint 的机型请优先用正确的 `driver`（PPD），`raw` 只适合自己认识 PDF 的机型。

## 技术架构

```
                 ┌──────────────────────────── ar-portrait (容器, :8090) ────────────────────────────┐
  浏览器 / App →  │ axum 路由层  /api/v1/*   /f/*   /next/*   /                      │
                 │      │                                                              │
                 │      ├─ auth   会话 / CSRF / 限速                                     │
                 │      ├─ items  作品与回收站         ┌─ SQLite (WAL, ar-portrait.db) │
                 │      ├─ media  流式上传 / Range 读   │                              │
                 │      ├─ print  队列 / 拼版 / CUPS    └─ media 目录（原图、衍生图、视频）│
                 │      └─ static Leptos CSR 产物 + 分享页                                  │
                 └──────────────────────────────────────────────────────────────────────────┘
```

- 后端：Rust 2021 / axum 0.8 / tokio / sqlx 0.8（SQLite, WAL）
- 前端：Leptos 0.7 CSR + WASM，gloo-net 调 API，产物由 `wasm-bindgen` 生成
- 媒体：ffmpeg（视频转码与抽帧）、libheif（HEIC）
- 交付：多阶段 Docker 构建，运行时 Debian slim + tini，非 root 用户

## 目录结构

```
.
├── app/                 后端服务
│   ├── src/
│   │   ├── main.rs      启动、路由装配、AppState
│   │   ├── config.rs    环境变量配置
│   │   ├── db.rs        连接池与库文件接管
│   │   ├── auth.rs      口令、会话、CSRF
│   │   ├── transcode.rs 转码与任务回收
│   │   └── routes/      各业务路由（items/media/print/printers/families/share/ai/system/app/web/health）
│   ├── migrations/      SQLx 迁移脚本（按序执行，启动时自动跑）
│   ├── static/          分享页、前端 dist（构建生成，不入库）
│   ├── Dockerfile
│   └── docker-compose.yml
├── web/                 Leptos 前端源码（CSR）
├── scripts/
│   ├── build_web.sh     构建前端并落到 app/static/web/dist
│   └── migrate_legacy.py 历史数据导入工具
├── deploy/              拉取镜像的 compose 模板与 .env 示例
├── docs/                设计与运维文档
└── mockups/             UI 方案与预览图
```

## 快速开始

镜像发布在 GHCR（`linux/amd64`）：

```bash
# 1. 拉镜像并启动
cd deploy
cp .env.example .env
# 编辑 .env，至少把 AR_PUBLIC_URL 改成客户端可访问的地址
docker compose up -d

# 2. 首次启动
docker logs ar-portrait | grep -i admin   # 密码写入 /data/initial-admin-password（0600），或显式指定 AR_ADMIN_PASSWORD
```

访问 `http://<host>:8090`，用管理员账号登录。

### 网页全屏扫描

- 相册、回收站等页面右上角都有「扫描」入口；进入后使用浏览器摄像头。
- 进入扫描后会把当前用户可见的带视频作品编译成 TraceAR 目标（512px，浏览器内完成，不落库）。
- TraceAR 检测到实体照片后返回 homography；前端把它和摄像头 cover 变换合成 CSS `matrix3d`，把关联视频按透视原位贴回照片区域，并对四角做运动自适应平滑。
- 摄像头由 TraceAR 自己打开；默认 `cover` 铺满取景框。默认只显示摄像头与 AR 视频覆盖；**长按画面**显示控制层，**再长按**隐藏控制层；退出用右上角 `×` 或浏览器返回。控制层含闪光灯、静音、关闭：闪光灯默认关闭，点击常亮（需设备支持）；覆盖视频默认静音，可点击切换。需要 HTTPS 并允许相机权限（`localhost` 除外）。
- 网页端跟踪运行在手机浏览器里，性能与稳定性弱于原生 Android 客户端；对角度变化很大、遮挡严重的画面，建议仍用客户端。
- 网络与证书：Web「系统 → 网络与 HTTPS」可上传 PEM 证书链和私钥。默认 HTTP `8090`、HTTPS `8091` 双监听；上传后需重启容器才会在 8091 监听 HTTPS，8090 仍保留 HTTP。修改端口需同步调整 compose 的端口映射。内置双监听不发送 HSTS，避免 HSTS 把 `http://host:8090` 升级到不存在的 HTTPS 8090。

### 从源码构建

前端产物不入库（体积大、可复现），`docker build` 前要先准备好：

```bash
bash scripts/build_web.sh      # Leptos → WASM，生成 app/static/web/dist（会带上 scan-tracear.js）
cd app
AR_DATA_HOST=/srv/ar-portrait/data \
AR_PUBLIC_URL=http://localhost:8090 \
docker compose up -d --build
```

缺前端产物时 `Dockerfile` 会在构建阶段直接报错，不会打出空壳镜像。CI 打 tag 时自动构建前端。

### 本地开发

```bash
# 前端
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
bash scripts/build_web.sh

# 后端
cd app && AR_DATA_DIR=./data cargo run
```

## 配置

全部通过环境变量注入，前缀 `AR_`。

| 变量 | 默认 | 说明 |
|---|---|---|
| `AR_PORT` | `8090` | HTTP 监听端口 |
| `AR_TLS_PORT` | `8091` | HTTPS 监听端口（证书/私钥都存在时启用） |
| `AR_TLS_CERT` | `<数据目录>/tls/cert.pem` | 证书链路径；Web 系统页上传后写入这里 |
| `AR_TLS_KEY` | `<数据目录>/tls/key.pem` | 私钥路径；Web 系统页上传后写入这里 |
| `AR_TLS_REDIRECT_PORT` | 空 | 可选：额外监听一个明文端口并 308 跳到 HTTPS；默认不启用 |
| `AR_DATA_DIR` | `/data` | 数据根目录（库、媒体、备份、临时文件） |
| `AR_PUBLIC_URL` | `http://127.0.0.1:<port>` | 对外基址，用于分享链接、二维码、APK 下载 |
| `AR_TRUST_PROXY` | `false` | 信任反向代理的转发头取真实 IP |
| `AR_SESSION_DAYS` | `30` | 会话有效期（天） |
| `AR_ADMIN_PASSWORD` | 随机 | 首次启动创建管理员的初始口令 |
| `AR_MAX_UPLOAD_MB` | `1024` | 单文件上传上限 |
| `AR_TRANSCODE_CONCURRENCY` | `4` | 转码 worker 数；每个 worker 同一时间跑一个 ffmpeg 任务，4K 转码单任务可能占用 1GB+ 内存 |
| `AR_PRINT_BACKEND` | `cups` | `cups` / `ipp` / `raw` |
| `AR_PRINTER_HOST` | 空 | 可选兜底：未在 Web 里添加打印机时使用的 `IP` 或 `IP:port`；留空则完全按 Web 里的打印机记录派发 |
| `AR_PRINT_MEDIA_DEFAULT` | `4x6` | 默认相纸规格（Web「打印与保留」里也可改，保存后优先） |
| `AR_PRINT_PPD_MODEL` | 空 | 建 CUPS 队列时的 PPD/驱动型号（`lpadmin -m`）；空则 IPP 自动用 `everywhere`，raw 队列用 `raw` |
| `AR_PRINT_TIMEOUT_MIN` | `15` | 「打印中」超过多少分钟仍未完成就取消 CUPS 作业并标失败 |
| `AR_SCAN_CONCURRENCY` | `64` | 局域网打印机扫描并发数；调低更稳、调高更快 |
| `AR_SCAN_TIMEOUT_MS` | `700` | 单个 IP:端口探测超时（毫秒） |
| `AR_FONT_DIR` | `/app/fonts` | 边框字体目录；本地运行可指向仓库内字体目录 |
| `CUPS_SERVER` | 空 | 填 `host:631` 使用外部 CUPS；留空则用容器内 cupsd |
| `AR_DB_POOL` | `24` | SQLite 连接池上限；连接会占内存 |
| `AR_DB_CACHE_MB` | `64` | SQLite 每连接页缓存（计入进程 RSS）；默认已按小内存收紧 |
| `AR_LOG_FORMAT` | `json` | `json` / `text` |
| `AR_WEB_DIST` | `/app/static/web/dist` | 前端产物目录 |

### 小内存机器怎么调

`AR_TRANSCODE_CONCURRENCY` 按内存下调；`AR_DB_POOL` / `AR_DB_CACHE_MB` 也建议同步收紧：

| 内存 | `AR_TRANSCODE_CONCURRENCY` | `AR_DB_POOL` |
|---|---|---|
| 2 GB | `1`（不建议跑视频转码） | `4` |
| 4 GB | `1~2` | `6~8` |
| 8 GB | `2` | `12` |
| 16 GB+ | `4`（默认） | `24`（默认） |

- `AR_TRANSCODE_CONCURRENCY` 是**同时运行的转码 worker 数**，不是队列长度；调小后多余任务会在 `jobs` 表里排队，不会丢。
- `AR_DB_CACHE_MB` 是**单个 SQLite 连接的上限**（`cache_size`），不是全池总量；默认 64，低内存建议 32~64。
- 在 `deploy.env` 或 compose 环境里设置这些变量即可；`app/docker-compose.yml` 已改成 `${VAR:-默认值}`，不需要改镜像。

### 打印属性从打印机读取

新建打印预览默认 **4×6、质量高、照片纸、无边距**；单张还支持「自定义边框」：
底部白边加居中文字，可选 9 款可再分发字体（Gen 系列 5 款：源云明体/源流明体/源云圆体/源石黑体/源流圆体；有爱圆体 Nowar、思源宋体、Unifont、峄山碑篆体）和 6~72pt 字号，打印时由 ffmpeg `drawtext` 渲染；预览文字也由服务端渲染成透明 PNG 叠加，浏览器不需要安装这些字体。字体来源与许可见下节。
手机照片的 EXIF Orientation 6/8 会按转正后的显示尺寸判断横竖，避免竖版照片被横置裁切。

### 打印字体来源与许可

打印边框的字体随镜像分发（容器内 `/app/fonts`），均可商用/再分发。来源、许可与完整声明见
[`app/fonts/LICENSES.md`](app/fonts/LICENSES.md)（镜像内同一路径）。

| 字体 | 来源 | 许可 | 说明 |
|---|---|---|---|
| 源云明体 GenYo（默认）、源流明体 GenRyu、源云圆体 GenWan、源石黑体 GenSeki、源流圆体 GenSen | ButTaiwan「源」系列（Source Han 衍生） | SIL OFL 1.1 | 已做常用字子集 |
| 有爱圆体 Nowar Subset | Nowar / 有爱系列 | SIL OFL 1.1 | 子集版；内部族名仍含保留名 Nowar，再分发前需改名 |
| 思源宋体 Source Han Serif | 实际文件为 Debian `fonts-noto-cjk` 中的 `NotoSerifCJK-Regular.ttc` | SIL OFL 1.1 | 完整许可见镜像内 `NotoSerifCJK-LICENSE.txt` |
| Unifont | GNU Unifont | GPLv2+（字体嵌入例外），另提供 OFL 1.1 双许可 | 按 OFL 分发并保留许可 |
| 峄山碑篆体（完整版） | 字传 · 猫啃网 · [字体页面](https://www.maoken.com/freefonts/21952.html) | 作者声明：个人/企业免费商用、允许嵌入；禁止修改或制作衍生版、禁止单独出售字库 | 保留授权说明，不修改字体文件 |

- 字体只用于服务端渲染打印边框和预览 PNG，不下载到浏览器。
- 只打包可再分发授权的字体；“个人免费、商用需授权”的字体不内置。新增或替换字体时，同步更新
  `app/fonts/LICENSES.md`、本表与 [docs/19](docs/19-打印队列与联调.md)。

打印预览会通过 `GET /api/v1/printers/{id}/capabilities` 读取 CUPS 为该打印机生成的 PPD，
不再把纸张/质量选项写死：

- **无边距**：如果 PPD 有 `4x6.Borderless` / `A4.Borderless` 等选项，页边距选「无边距」时
  发送 `lp -o media=4x6.Borderless`；没有对应选项时页面会提示该纸张不支持无边距，实际会保留边距。
- **打印质量**：`cupsPrintQuality=Draft|Normal|High`。
- **颜色**：`ColorModel=Gray`（黑白）或默认 RGB。
- **纸张类型**：`MediaType=PhotographicGlossy|StationeryInkjet|...`。
- **打印默认值**：「打印队列 → 默认设置」可保存默认纸张、页边距、打印质量、色彩和纸张类型；相册的单张、拼版、证件照三类预览都会带入（证件照纸张固定 4×6），预览里的临时修改优先于队列默认值。

Brother DCP-T425W 的 PPD 实测有 `4x6.Borderless`、`A4.Borderless`、`5x7.Borderless`、`A6.Borderless`，
IPP 的 `media-col-database` 也对 4×6 给出了四边 margin=0 的条目；选无边距时会走 `.Borderless` 选项。
如果换到不支持无边距的打印机，页面会明确提示，不会假装无边距。

### USB 打印机：先在网络侧转成 IPP/Socket，不要直通给本容器

本服务只认网络地址（`IP:port` + IPP/Socket），**不提供 USB 直通、也不识别 `usb://` 设备 URI**。
把 `/dev/usb/lp0` 映射进容器会和宿主机 CUPS、`brltty`、`usblp` 抢设备，容器重建后设备号还会变，
问题远比收益多。推荐先让 USB 口在网络上可用，再当普通网络打印机接入：

- **printer-ipp 之类的容器/打印服务器**（推荐，已实机验证）：USB 打印机接在另一台机器或 NAS 上，
  由它把设备暴露成 IPP/Socket 服务；本服务在「打印机 → 手动连接」里填它的 `IP`、
  端口 `631`（IPP）或 `9100`（Socket）即可。
- **带 USB 口的 OpenWrt 路由器**：装 `kmod-usb-printer` + `p910nd`，按 `IP:9100` 接入。
- **宿主机 CUPS**：宿主机添加 USB 打印机并共享，本服务用 `CUPS_SERVER=<宿主机IP>:631`，
  或直接填 `ipp://<宿主机IP>:631/printers/<队列名>` 接入。

这样设备只被网络侧那一台独占，本容器只走网络，换机/迁移也不用重新 attach USB。

### 打印机扫描速度与 USB/网络打印服务器建议

**优先手动输入地址**（打印机 → 手动连接，填 `IP` + `631`/`9100`），扫描只用于不知道 IP 时：

- 默认扫描参数已改为 **192 并发 / 300ms 超时**，单个 `/24` 实测约 **1.3 秒**；旧参数 64 / 700ms 约 7.7 秒。
- 手动指定网段（页面里填 `192.168.1`）时**只扫这个 /24**，不再追加 4 个常见网段兜底。
- 如果使用 USB 转网络打印服务器 / 老式打印服务器，扫描时建议降低并发、放宽超时：

  ```bash
  AR_SCAN_CONCURRENCY=16 AR_SCAN_TIMEOUT_MS=800
  ```

  实测 K20 Pro 所在网段的打印机（Brother 类网络打印服务器，192.168.1.52）：
  - 631/9100/515 单连接中位延迟约 8~10ms；
  - 16 并发时三个端口都稳定成功；
  - 64 并发开始出现连接丢弃，128 并发丢得更多。
   
  因此扫描整体可以高并发（每次只对同一台打印机发 3 个连接），但**不要同时向打印服务器本身灌几十个连接**；USB 转网络设备建议 16 并发。

参数放在 `deploy.env` 或 compose 环境里即可，重建容器后生效。

## 数据与备份

- 数据库：`$AR_DATA_DIR/ar-portrait.db`（WAL 模式，另有 `-wal` / `-shm` 边车文件）
- 媒体：`$AR_DATA_DIR/media`，按哈希命名，原始文件与衍生图分离
- 备份：`$AR_DATA_DIR/backups`，管理接口生成的库快照为 `ar-portrait-<时间戳>.db`；自动保留最近 10 份，恢复仍需手工替换数据库
- 若数据目录内存在历史命名的库文件，启动时会自动接管为新库名，无需手工搬迁

## API 概览

前缀 `/api/v1`，写操作需带 `X-CSRF-Token`。

| 分组 | 端点 |
|---|---|
| 认证 | `POST /auth/login`、`POST /auth/logout`、`GET /auth/me`、`POST /auth/password` |
| 作品 | `GET/POST /items`、`GET/PATCH/DELETE /items/{id}`、`POST /items/{id}/restore`、`GET /items/stats` |
| 媒体 | `POST /media?name=`、`DELETE /media/{name}`（删未引用的孤儿上传）、`GET /f/{name}`（支持 Range） |
| 打印 | `GET /api/v1/printers`、`POST /api/v1/printers/probe-all`、`POST /api/v1/printers/connect`、`PATCH/DELETE /api/v1/printers/{id}`、`POST /api/v1/printers/scan`、`POST /api/v1/printers/{id}/probe`、`POST /api/v1/items/{id}/print`、`GET/DELETE /api/v1/print-jobs`（DELETE 清空已结束记录）、`POST /api/v1/print-jobs/{id}/{cancel,retry,release}` |
| 家庭 | `GET/POST /families`、`POST /families/{id}/members` |
| 分享 | `GET/POST /items/{id}/shares`、`GET /shares`、`DELETE /shares/{id}`、`GET /api/public/shares/{token}`、`GET /s/{token}`（分享页） |
| 系统 | `GET /system/stats`、`POST /system/cleanup`、`POST /system/backup` |
| 客户端 | `GET /api/app/latest`、`GET /api/app/download/{name}` |
| 探针 | `GET /healthz`、`GET /readyz` |

### 客户端分发

Android 客户端默认从 GitHub Releases 更新。自建迭代时：把 APK 放进 `$AR_DATA_DIR/releases`，以管理员身份调用 `POST /api/v1/app/releases` 登记版本，再让客户端用 `AR_UPDATE_FEED_URL=http://<host>:8090/api/app/latest` 构建；具体步骤见 [ar-portrait-Android README](https://github.com/Dimerry/ar-portrait-Android#发布与更新)。

> `ar-portrait-Android` 主线 1.3.0 已收尾，后续推荐使用 [PhotonCamera-ar-portrait](https://github.com/Dimerry/PhotonCamera-ar-portrait)。`/api/app/*` 仍对任何客户端开放，不绑定特定客户端。

## 已知问题

> 下表是 `0.2.18` 实验系列的修复记录，已随 `0.3.0` 合入主线，保留作审计记录。主线当前仍存在的已知限制见下方。

### 尚未修复 / 已知限制

- **打印机型差异**：4×6 无边距、打印质量、纸张类型等 PPD 选项只在部分机型（如 Brother DCP-T425W）上实测；换机型需按实际驱动、纸张和边距调整，`raw` 后端只记录任务，不保证真正出纸。
- **USB 打印机**：只支持网络打印机（IPP/Socket）；USB 打印机需先在网络侧转成 IPP/Socket，服务端不提供 USB 直通。
- **浏览器扫描**：使用 TraceAR，需要 HTTPS 与相机权限；低端机帧率与稳定性仍弱于原生 Android 客户端，大角度、强遮挡场景建议用客户端。
- **TLS 与反向代理**：默认 HTTP `8090` + HTTPS `8091` 双监听、不发送 HSTS；反向代理、可信来源和分享 token 的安全边界需按实际部署收紧（见 `docs/` 中的威胁模型）。
- **HEIC / 动态照片**：依赖镜像内 ffmpeg / libheif；异常或超大文件可能转码失败，接口会返回错误，不会静默丢数据。

### 实验分支已修复、主线尚未包含

| 问题 | 影响 | 修复（实验构件 / 提交） |
|---|---|---|
| 成员没有自己的账号入口；自己的行仍显示删除/禁用/角色控件 | 普通成员无法改用户名、显示名、密码；管理员删除自己会被后端拒绝但按钮仍可见 | `0.2.18-exp1` / `12b6a7c` |
| 部署模板默认以 uid 10001 运行，但 bind mount 的 `./data` 由 root 创建；内置 CUPS 需要 root；只映射 8090；版本号 0.2.16/0.2.15 落后主线 | 新部署可能起不来、打不了印、HTTPS 8091 从宿主机访问不到 | `0.2.18-exp15` / `ad8e31e` |
| 备份下载先 `tokio::fs::read` 整个文件再回包 | 大库备份下载可能把进程内存打满并 abort | `0.2.18-exp15` / `ad8e31e` |
| 创建无视频作品入队的 probe 晚于补挂视频执行时，会无条件把 `processing` 改回 `ready` 并写入视频宽高 | 转码产物被丢弃，作品停在未转码原片、尺寸错误；并发补视频时偶发 | `0.2.18-exp15` / `ad8e31e` |
| 清空回收站的管理员文案写“所有成员”，后端只删管理员自己；拼版任务删除成员照片后 `transforms` 不重算；活动 CUPS 任务随行删除；tracear 缓存不清理 | 用户以为清空全部但成员回收站还在；拼版后续照片套错微调、打印任务失跟踪 | `0.2.18-exp15` / `ad8e31e` |
| 普通成员的打印机列表清空 host 后，前端仍拼出 `:631` | 打印对话框显示假地址 | `0.2.18-exp15` / `ad8e31e` |
| 家庭 viewer 打开共享作品详情时仍显示申请打印/重命名/分享/添加视频/移入回收站 | 点击后才 403，误以为可用 | `0.2.18-exp15` / `ad8e31e` |
| 成员照片管理请求 `pageSize=1000` 被后端钳到 100；家庭相册 500、打印队列 100、分享管理 500 等列表静默截断 | 超过上限的照片/任务看不到且无提示 | `0.2.18-exp15` / `ad8e31e` |
| 多选上限写死 9，1 寸证件照模板有 12 个位置 | 1 寸证件照最多只能选 9 张 | `0.2.18-exp15` / `ad8e31e` |
| 编辑打印任务时选“跟随默认”发 `printerId: null`，serde 无法与字段缺省区分 | 旧打印机保留，“跟随默认”无效 | `0.2.18-exp15` / `ad8e31e` |
| `GET /printers/{id}/capabilities` 会执行 `lpadmin`/`cupsaccept`/`cupsenable` 建队列，且普通成员可触发 | 读接口有 20s+ 副作用，打开打印预览即可占住 CUPS | `0.2.18-exp15` / `ad8e31e` |
| 镜像内 `AR_DB_CACHE_MB=512` 与代码默认和文档的 64 冲突 | 小内存 NAS 上 24 连接页缓存有 OOM 风险 | `0.2.18-exp15` / `ad8e31e` |
| 动态照片抽取在 async handler 里整段读入 64 MB 并逐字节倒扫，ffprobe 无超时 | 并发上传占满 worker、抬高内存峰值，畸形文件可能挂住请求 | `0.2.18-exp15` / `ad8e31e` |
| Web 扫描单次目标上限 100 | 带视频作品超过 100 个时后面的目标扫不到 | `0.2.18-exp15` / `ad8e31e`（上限改为 200） |
| 非法 `?subnet=` 静默回退全量扫描 | 填错网段时仍扫最多 6 个 /24、无任何提示 | `0.2.18-exp15` / `6d2aae9` |
| 首次启动用 `trim()` 判断管理员口令长度却存原串；legacy DB 先搬主库再搬 WAL/SHM | 带首尾空白的口令入库与输入不一致；迁移中途崩溃可能遗留旧 WAL | `0.2.18-exp15` / `6d2aae9` |
| `marker.html` 打印提示仍只让确认 `AR_PRINTER_HOST`；前端未构建页仍教旧 trunk 流程 | 用户找不到 Web 打印机管理入口；按提示构建的产物路径不对 | `0.2.18-exp15` / `6d2aae9` |
| 目标图打印页/PNG/`variant=marker`/`target_name` 仍存在 | 主线仍能打开 `/marker/{id}`、生成/打印目标图 | `0.2.18-exp16` / `ed9fa0a`（整链移除，含迁移 0023） |
| `taken_at` 混合时区按文本排序、更新接口不校验 | 跨时区作品错序，更新可写任意字符串 | `0.2.18-exp16` / `ed9fa0a`（统一 UTC + `datetime()` 排序） |
| 过期会话/作业/审计/tmp 无回收；概览把过期会话算活动；备份无保留 | 数据长期增长，备份堆满磁盘 | `0.2.18-exp16` / `ed9fa0a`（janitor 回收 + 备份留 10 份） |
| 分享 meta GET 每次 +1，刷新/预取消耗次数 | 分享链接很快耗尽 `max_uses` | `0.2.18-exp16` / `ed9fa0a`（grant cookie 去重、预取不计数） |
| 字体目录硬编码、前端硬编码字体列表 | 自定义镜像/本地运行选到缺失字体才 400 | `0.2.18-exp16` / `ed9fa0a`（`AR_FONT_DIR` + `/border-fonts`） |
| marker 缓存 v1、空文件返回 206 bytes 0-0/0、重启自动重排 submitted 打印 | EXIF 修复前旧 marker 复用；空文件语义非法；可能重复出纸 | `0.2.18-exp16` / `ed9fa0a`（v2、200/416、失败待人工确认） |
| 登录时间侧信道、users 里同步跑 Argon2、取消默认打印机被立刻设回 | 可探测账号是否存在；阻塞 worker；取消默认无效 | `0.2.18-exp16` / `ed9fa0a` |
| toast 闭包泄漏；兜底构建丢主题；暗色排序弹层白底；窄屏四控件一行；扫描控制层默认可见 | 长时间使用内存涨、主题失效、暗色刺眼、滑块难操作、与 README 不符 | `0.2.18-exp16` / `ed9fa0a` |
| compose 未透传多数调优参数 | README 小内存调优表在模板里配不上 | `0.2.18-exp16` / `ed9fa0a` |

### 想先试最新功能与修复？可以基于实验分支自行构建

如果希望使用 `experimental` 上的最新功能与修复，并且**已备份全部数据**（`$AR_DATA_DIR` 下的数据库、`media`、`backups`，以及 compose / `.env` 配置），可以自行构建和部署实验版；实验分支允许 rebase / force-push / reset，不保证稳定或数据兼容：

```bash
git clone https://github.com/Dimerry/ar-portrait.git
cd ar-portrait
git checkout experimental

# 前端产物不入库，构建镜像前必须先构建
bash scripts/build_web.sh

cd app
# 按实际环境修改数据目录与对外地址
AR_DATA_HOST=/srv/ar-portrait/data \
AR_PUBLIC_URL=http://localhost:8090 \
docker compose up -d --build
```

- 升级前先备份；回滚可用旧镜像（重建前的镜像 tag 保留为 `ar-portrait:<version>-prev` 或自行 `docker tag`）。
- 实验版本号 = 主线版本 + `0.0.1` 并带 `-exp<N>`（主线 `0.3.1` → `0.3.2-exp1`、`0.3.2-exp2`……，`N` 每个版本从 1 开始），文件名沿用该版本号；仅供自建尝鲜，不承接正式发布。

## 分支与版本

- `main`：稳定发布线，发布 tag 打在 main 上。**不接受直接提交或推送**；只通过合并验证过的 `experimental` 更新。README 等文档更新可直接提交到 `main`（不含代码）。
- `experimental`：实验分支，所有代码改动先提交并推送到这里；可随时 rebase / force-push / reset，不保证稳定或数据兼容，不承接发布，验证后再合回 main。**功能改动提交到这里**

当前主线版本 `0.3.1`（`app/Cargo.toml` / `web/Cargo.toml`）；下一个实验系列从 `0.3.2-exp1` 开始（当前未构建）。

## 发布与镜像

- 镜像：`ghcr.io/dimerry/ar-portrait`。推送 `v*` tag 后由 GitHub Actions 构建并推送，当前主线镜像 `0.3.1`，仅 `linux/amd64`。
- 发布物：GitHub Release 记录镜像坐标与升级/备份说明，见 [Releases](https://github.com/Dimerry/ar-portrait/releases)。
- CUPS、ffmpeg、libheif 已包含在镜像内。

## 开源项目与参考

本项目构建于以下开源软件之上，遵循各自许可证：

| 项目 | 用途 | 许可证 |
|---|---|---|
| [axum](https://github.com/tokio-rs/axum) | HTTP 框架与路由 | MIT |
| [tokio](https://github.com/tokio-rs/tokio) | 异步运行时 | MIT |
| [tower-http](https://github.com/tower-rs/tower-http) | 中间件（gzip、追踪、限流） | MIT |
| [sqlx](https://github.com/launchbadge/sqlx) | SQLite 访问与迁移 | MIT / Apache-2.0 |
| [Leptos](https://github.com/leptos-rs/leptos) | 前端框架（CSR） | MIT |
| [wasm-bindgen](https://github.com/rustwasm/wasm-bindgen) | Rust ↔ JS 绑定 | MIT / Apache-2.0 |
| [gloo-net](https://github.com/rustwasm/gloo) | 浏览器 fetch 封装 | MIT / Apache-2.0 |
| [image-rs](https://github.com/image-rs/image) | 图像解码与缩放 | MIT / Apache-2.0 |
| [argon2](https://github.com/RustCrypto/password-hashes) / [scrypt](https://github.com/RustCrypto/password-hashes) | 口令哈希 | MIT / Apache-2.0 |
| [FFmpeg](https://ffmpeg.org/) | 视频转码与抽帧 | LGPL-2.1+（依构建选项） |
| [libheif](https://github.com/strukturag/libheif) | HEIC 解码 | LGPL-3.0 |
| [CUPS](https://github.com/OpenPrinting/cups) | 打印队列 | Apache-2.0 |
| [tini](https://github.com/krallin/tini) | 容器 PID 1 | MIT |
| [TraceAR](https://github.com/CagKebabi/TraceAR) | 网页扫描的图像跟踪 / 6DoF 位姿 | MIT |
| [打印边框字体](app/fonts/LICENSES.md)（Gen 系列、Nowar、Source Han Serif、Unifont、峄山碑篆体） | 打印边框文字 | SIL OFL 1.1、GPLv2+（字体例外）、作者声明授权 |

## 许可证

本项目以 MIT 许可证开源，见 [LICENSE](LICENSE)。

镜像内含 FFmpeg、libheif、CUPS、打印字体等第三方组件，分别遵循各自许可证（见上表、[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) 与 `app/fonts/LICENSES.md`）。
