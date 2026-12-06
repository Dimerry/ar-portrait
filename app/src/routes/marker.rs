//! 目标图（marker）：单页打印版式生成
//!
//! 部分喷墨打印机无边距能力受限（后端固定 3mm 白边），因此目标图不做满版，
//! 统一留白居中 + 四角定位角标，保证打印出来可用于识别/对位。
//!
//! 版式由 ffmpeg 生成（运行时镜像内已有 ffmpeg），结果缓存到 `data/derived/`。

use std::path::PathBuf;
use std::sync::OnceLock;

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;
use sqlx::Row;
use tokio::sync::Semaphore;

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct MarkerQuery {
    /// a4 / a6(4x6) / 5x7 / a5
    pub paper: Option<String>,
    /// 输出 dpi，缺省 300
    pub dpi: Option<u32>,
}

/// 纸张物理尺寸（英寸）
fn paper_inches(paper: &str) -> (&'static str, f32, f32) {
    match paper {
        "a6" | "4x6" => ("a6", 4.0, 6.0),
        "5x7" => ("5x7", 5.0, 7.0),
        "a5" => ("a5", 5.83, 8.27),
        _ => ("a4", 8.27, 11.69),
    }
}

/// 归一化 paper 参数
pub fn clean_paper(p: Option<&str>) -> String {
    let v = p.unwrap_or("a4").trim().to_ascii_lowercase();
    match v.as_str() {
        "a4" | "a5" | "a6" | "4x6" | "5x7" => v,
        _ => "a4".to_string(),
    }
}

/// 目标图像素尺寸（宽, 高）
pub fn marker_size(paper: &str, dpi: u32) -> (u32, u32) {
    let (_, w, h) = paper_inches(paper);
    let dpi = dpi.clamp(150, 600);
    (
        ((w * dpi as f32).round()) as u32,
        ((h * dpi as f32).round()) as u32,
    )
}

/// 目标图/拼版渲染的全局并发闸门：600dpi A4 单张解码+缩放内存可达数百 MB，
/// 多人同时触发会把容器（10 GB）打爆，统一限 2 路。
pub fn render_sem() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(2))
}

pub fn derived_dir(st: &AppState) -> PathBuf {
    st.cfg.data_dir.join("derived")
}

/// 目标图版式版本：版式/边距/文字规则变化时递增，旧缓存自动失效。
const MARKER_LAYOUT_VERSION: &str = "v2";

/// 生成（或复用）单页目标图，返回本地路径
pub async fn ensure_marker(
    st: &AppState,
    item_id: &str,
    image_name: &str,
    paper: &str,
    dpi: u32,
) -> anyhow::Result<PathBuf> {
    let dir = derived_dir(st);
    std::fs::create_dir_all(&dir)?;
    let (w, h) = marker_size(paper, dpi);
    let out = dir.join(format!(
        "marker-{}-{}-{}-{}-{}.png",
        item_id, paper, dpi, h, MARKER_LAYOUT_VERSION
    ));
    if out.exists() && std::fs::metadata(&out)?.len() > 1024 {
        return Ok(out);
    }

    let _permit = render_sem()
        .acquire()
        .await
        .map_err(|_| anyhow::anyhow!("渲染队列已关闭"))?;
    // 拿到闸门后复检：并发请求里可能已有别的请求生成完毕
    if out.exists() && std::fs::metadata(&out)?.len() > 1024 {
        return Ok(out);
    }

    let src = st.cfg.media_dir().join(image_name);
    if !src.exists() {
        anyhow::bail!("原图不存在：{}", image_name);
    }

    // 四周留 4% 白边 + 居中，白底 pad；-1 保证一次性出图
    let inner_w = ((w as f32) * 0.92).round() as u32;
    let inner_h = ((h as f32) * 0.92).round() as u32;
    let vf = format!(
        "scale={iw}:{ih}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=white",
        iw = inner_w,
        ih = inner_h,
        w = w,
        h = h
    );

    // 固定 ".part.png" 在并发/上次失败残留时会互踩；每次用独立临时名，
    // 成功才 rename，失败/超时清理。
    let tmp = out.with_file_name(format!(
        ".{}.{}.part.png",
        out.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        uuid::Uuid::new_v4()
    ));
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args(["-y", "-loglevel", "error", "-i"])
        .arg(&src)
        .args(["-vf", &vf, "-frames:v", "1"])
        .arg(&tmp)
        .kill_on_drop(true);
    let out_res =
        match tokio::time::timeout(std::time::Duration::from_secs(180), cmd.output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(anyhow::anyhow!("目标图生成失败：{e}"));
            }
            Err(_) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(anyhow::anyhow!("目标图渲染超时（180s）"));
            }
        };
    if !out_res.status.success() {
        let err = String::from_utf8_lossy(&out_res.stderr)
            .chars()
            .take(300)
            .collect::<String>();
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("目标图生成失败：{err}");
    }
    if let Err(e) = std::fs::rename(&tmp, &out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::anyhow!("保存目标图失败：{e}"));
    }
    Ok(out)
}

/// 拼版格数 → (列, 行)
///
/// 双拼固定上下两张（1 列 ×2 行），不再左右并排。
pub fn sheet_grid(count: usize) -> (usize, usize) {
    match count {
        0 | 1 => (1, 1),
        2 => (1, 2),
        3 | 4 => (2, 2),
        _ => (3, 3),
    }
}

/// 拼版照片之间的留白（毫米）。四周页边距由任务参数 margin_mm 控制。
const PRINT_GAP_MM: f32 = 3.0;

/// 自定义边框（目标图样式）：底部文字条 + 四周安全边距。
#[derive(Clone, Debug)]
pub struct BorderSpec {
    pub text: String,
    /// sans | serif | mono
    pub font: String,
    /// 字号（pt）
    pub size_pt: i64,
}

pub fn border_bottom_mm(size_pt: i64) -> f32 {
    let text_mm = size_pt.max(6) as f32 * 25.4 / 72.0;
    (3.0 + text_mm + 3.0).max(12.0)
}

/// 自定义边框下的照片区域：左右/上 3mm，底部留给文字。
pub fn custom_photo_rect(w: u32, h: u32, dpi: u32, spec: &BorderSpec) -> (u32, u32, u32, u32) {
    let side = mm_to_px(3.0, dpi).min(w / 6).min(h / 6);
    let bottom = mm_to_px(border_bottom_mm(spec.size_pt), dpi).min(h / 3);
    let iw = w.saturating_sub(2 * side).max(1);
    let ih = h.saturating_sub(side + bottom).max(1);
    (side, side, iw, ih)
}

/// 服务端实际随镜像分发的边框字体。客户端必须按这份清单展示，
/// 不在清单里的字体（例如自定义镜像删掉了字体文件）不能出现在选择器里。
pub(crate) struct BorderFontSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub path: &'static str,
}

pub(crate) const BORDER_FONTS: &[BorderFontSpec] = &[
    BorderFontSpec {
        id: "genyo",
        label: "源云明体",
        path: "/app/fonts/genyo.otf",
    },
    BorderFontSpec {
        id: "genryu",
        label: "源流明体",
        path: "/app/fonts/genryu.otf",
    },
    BorderFontSpec {
        id: "genwan",
        label: "源云圆体",
        path: "/app/fonts/genwan.otf",
    },
    BorderFontSpec {
        id: "genseki",
        label: "源石黑体",
        path: "/app/fonts/genseki.otf",
    },
    BorderFontSpec {
        id: "gensen",
        label: "源流圆体",
        path: "/app/fonts/gensen.otf",
    },
    BorderFontSpec {
        id: "nowar",
        label: "有爱圆体",
        path: "/app/fonts/nowar.otf",
    },
    BorderFontSpec {
        id: "source-han-serif",
        label: "思源宋体",
        path: "/app/fonts/NotoSerifCJK-Regular.ttc",
    },
    BorderFontSpec {
        id: "unifont",
        label: "Unifont",
        path: "/app/fonts/unifont.otf",
    },
    BorderFontSpec {
        id: "eshanbei",
        label: "峨山碑体",
        path: "/app/fonts/eshanbei.ttf",
    },
];

fn border_font_path(font: &str) -> &'static str {
    BORDER_FONTS
        .iter()
        .find(|spec| spec.id == font)
        .map(|spec| spec.path)
        .unwrap_or("/app/fonts/genyo.otf")
}

/// 当前镜像里真实存在的字体；文件缺失的不返回给客户端。
pub(crate) fn available_border_fonts() -> Vec<&'static BorderFontSpec> {
    BORDER_FONTS
        .iter()
        .filter(|spec| std::path::Path::new(spec.path).is_file())
        .collect()
}

/// 单张照片的有效区域：四周留出安全边距。
pub fn photo_rect(w: u32, h: u32, dpi: u32, margin_mm: i64) -> (u32, u32, u32, u32) {
    // -1 = 铺满（裁切）：不预留白边，由 transform_filter 的 cover 逻辑裁切。
    if margin_mm < 0 {
        return (0, 0, w.max(1), h.max(1));
    }
    let margin = mm_to_px(margin_mm.max(0) as f32, dpi).min(w / 4).min(h / 4);
    let iw = w.saturating_sub(2 * margin).max(1);
    let ih = h.saturating_sub(2 * margin).max(1);
    (margin, margin, iw, ih)
}

pub type SheetSlot = (usize, u32, u32, u32, u32);

/// 拼版槽位：四周安全边距 + 槽位间留白，输出 (列, 行, [(下标, x, y, w, h)])。
pub fn sheet_layout(
    count: usize,
    w: u32,
    h: u32,
    dpi: u32,
    margin_mm: i64,
) -> (usize, usize, Vec<SheetSlot>) {
    let (cols, rows) = sheet_grid(count);
    // -1 = 铺满（裁切）：拼版外圈不留白，但格子之间仍保留 3mm 分隔。
    let margin = if margin_mm < 0 {
        0
    } else {
        mm_to_px(margin_mm.max(0) as f32, dpi).min(w / 6).min(h / 6)
    };
    let gap = mm_to_px(PRINT_GAP_MM, dpi).min(w / 8).min(h / 8);
    let avail_w = w.saturating_sub(2 * margin + (cols.saturating_sub(1) as u32) * gap);
    let avail_h = h.saturating_sub(2 * margin + (rows.saturating_sub(1) as u32) * gap);
    let cell_w = (avail_w / cols as u32).max(1);
    let cell_h = (avail_h / rows as u32).max(1);
    let slots = (0..count)
        .map(|i| {
            let col = (i % cols) as u32;
            let row = (i / cols) as u32;
            (
                i,
                margin + col * (cell_w + gap),
                margin + row * (cell_h + gap),
                cell_w,
                cell_h,
            )
        })
        .collect();
    (cols, rows, slots)
}

/// 每张源照片的打印微调：旋转（None = 按横竖自动）、缩放、水平/垂直偏移。
/// 同一张源照片在版面里出现多次时共用一份 transform。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoTransform {
    /// None = 自动（长边对槽位长边）；0/90/180/270 为手动角度
    #[serde(default)]
    pub rotate: Option<i64>,
    #[serde(default = "one_f64")]
    pub scale: f64,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

fn one_f64() -> f64 {
    1.0
}

impl Default for PhotoTransform {
    fn default() -> Self {
        Self {
            rotate: None,
            scale: 1.0,
            x: 0.0,
            y: 0.0,
        }
    }
}

impl PhotoTransform {
    pub fn sanitized(&self) -> Self {
        let rotate = self.rotate.filter(|r| matches!(r, 0 | 90 | 180 | 270));
        Self {
            rotate,
            scale: self.scale.clamp(0.5, 2.5),
            x: self.x.clamp(-1.0, 1.0),
            y: self.y.clamp(-1.0, 1.0),
        }
    }
}

/// 渲染用的源照片元数据（宽高用于判断横竖）
#[derive(Clone, Debug)]
pub struct PrintSource {
    pub id: String,
    pub title: String,
    pub image_name: String,
    pub width: i64,
    pub height: i64,
}

/// 槽位方向提示：返回 (自动旋转角度, 是否允许 contain 留白)
///
/// 自动旋转的规则只有一条：**照片长边对槽位长边、短边对槽位短边**。
/// 横版照片放进竖版位也转 90°，不再用“横图留白”把照片缩在中间。
/// 第二个返回值保留给旧前端兼容，恒为 false；留白改由 scale < 1 控制。
pub fn slot_hints(src: &PrintSource, slot_w: u32, slot_h: u32) -> (i64, bool) {
    if src.width <= 0 || src.height <= 0 {
        return (0, false);
    }
    let image_landscape = src.width > src.height;
    let slot_landscape = slot_w > slot_h;
    if image_landscape == slot_landscape {
        (0, false)
    } else {
        (90, false)
    }
}

/// 生成单张照片的旋转 + 缩放/平移 + 裁切滤镜，输出尺寸固定为 slot_w × slot_h。
fn transform_filter(
    idx: usize,
    out: &str,
    slot_w: u32,
    slot_h: u32,
    src: &PrintSource,
    t: &PhotoTransform,
    fill: bool,
) -> String {
    let t = t.sanitized();
    let (auto, _) = slot_hints(src, slot_w, slot_h);
    let rotate = t.rotate.unwrap_or(auto);
    let mut f = format!("[{idx}:v]");
    match rotate {
        90 => f.push_str("transpose=1,"),
        180 => f.push_str("hflip,vflip,"),
        270 => f.push_str("transpose=2,"),
        _ => {}
    }

    // 100% 的定义：先把整张照片 contain 到槽位（短边贴边，长边留白），
    // 再乘 scale。这样 100% 附近是连续的：1.0 完整显示，>1 逐步放大，
    // 超过槽位后才开始裁切，不会从“留白”突然跳到“铺满裁切”。
    let (mut iw, mut ih) = (src.width.max(1) as f64, src.height.max(1) as f64);
    if rotate == 90 || rotate == 270 {
        std::mem::swap(&mut iw, &mut ih);
    }
    // contain：完整显示，短边贴边；cover：铺满槽位后裁切（“铺满（裁切）”）。
    let fit = if fill {
        (slot_w as f64 / iw).max(slot_h as f64 / ih)
    } else {
        (slot_w as f64 / iw).min(slot_h as f64 / ih)
    };
    let base_w = (iw * fit).round().max(1.0);
    let base_h = (ih * fit).round().max(1.0);
    let zoom_w = (base_w * t.scale).round().max(1.0) as u32;
    let zoom_h = (base_h * t.scale).round().max(1.0) as u32;
    let canvas_w = zoom_w.max(slot_w);
    let canvas_h = zoom_h.max(slot_h);
    let fx = 0.5 + 0.5 * t.x;
    let fy = 0.5 + 0.5 * t.y;
    // x/y 为正表示“照片内容向左/上移动”，与裁切方向保持一致。
    let (pad_x, crop_x) = if zoom_w < slot_w {
        (
            ((slot_w - zoom_w) as f64 * (0.5 - 0.5 * t.x)).round() as u32,
            0,
        )
    } else {
        (0, ((canvas_w - slot_w) as f64 * fx).round() as u32)
    };
    let (pad_y, crop_y) = if zoom_h < slot_h {
        (
            ((slot_h - zoom_h) as f64 * (0.5 - 0.5 * t.y)).round() as u32,
            0,
        )
    } else {
        (0, ((canvas_h - slot_h) as f64 * fy).round() as u32)
    };
    f.push_str(&format!(
        "scale={zw}:{zh},\
pad={cw}:{ch}:{px}:{py}:color=white,\
crop={w}:{h}:{cx}:{cy},setsar=1[{out}]",
        zw = zoom_w,
        zh = zoom_h,
        cw = canvas_w,
        ch = canvas_h,
        px = pad_x,
        py = pad_y,
        w = slot_w,
        h = slot_h,
        cx = crop_x,
        cy = crop_y,
        out = out
    ));
    f
}

fn transform_json(ts: &[PhotoTransform]) -> String {
    serde_json::to_string(&ts.iter().map(|t| t.sanitized()).collect::<Vec<_>>())
        .unwrap_or_else(|_| "[]".into())
}

/// 生成（或复用）拼版图：多张作品原图按网格排列到同一张纸上
///
/// 用于一次打印多张作品原图，省纸。每格四周留白，格与格之间自然形成白边分隔。
pub async fn ensure_sheet(
    st: &AppState,
    sources: &[PrintSource],
    transforms: &[PhotoTransform],
    paper: &str,
    dpi: u32,
    margin_mm: i64,
) -> anyhow::Result<PathBuf> {
    if sources.is_empty() {
        anyhow::bail!("拼版内容为空");
    }
    if sources.len() > 9 {
        anyhow::bail!("单张拼版最多 9 张");
    }

    let dir = derived_dir(st);
    std::fs::create_dir_all(&dir)?;
    let ids: Vec<&str> = sources.iter().map(|s| s.id.as_str()).collect();
    let key = format!(
        "{}|{}|{}|{}|{}|v4",
        ids.join(","),
        paper,
        dpi,
        margin_mm,
        transform_json(transforms)
    );
    let hash = crate::auth::sha256_hex(key.as_bytes());
    let out = dir.join(format!("sheet-{}-{}-{}.png", &hash[..16], paper, dpi));
    if out.exists() && std::fs::metadata(&out)?.len() > 1024 {
        return Ok(out);
    }

    let _permit = render_sem()
        .acquire()
        .await
        .map_err(|_| anyhow::anyhow!("渲染队列已关闭"))?;
    if out.exists() && std::fs::metadata(&out)?.len() > 1024 {
        return Ok(out);
    }

    let (w, h) = marker_size(paper, dpi);
    let (_, _, slots) = sheet_layout(sources.len(), w, h, dpi, margin_mm);
    let (_, _, _, cell_w, cell_h) = slots[0];
    let fill = margin_mm < 0;

    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args(["-y", "-loglevel", "error"]);
    for src in sources {
        let path = st.cfg.media_dir().join(&src.image_name);
        if !path.exists() {
            anyhow::bail!("原图不存在：{}", src.image_name);
        }
        cmd.arg("-i").arg(&path);
    }

    let mut filter = String::new();
    let mut labels = String::new();
    for (i, src) in sources.iter().enumerate() {
        let t = transforms.get(i).cloned().unwrap_or_default();
        filter.push_str(&transform_filter(
            i,
            &format!("c{i}"),
            cell_w,
            cell_h,
            src,
            &t,
            fill,
        ));
        filter.push(';');
        labels.push_str(&format!("[c{i}]"));
    }

    if sources.len() == 1 {
        let (_, x, y, _, _) = slots[0];
        filter.push_str(&format!(
            "[c0]pad={w}:{h}:{x}:{y}:color=white[out]",
            w = w,
            h = h,
            x = x,
            y = y
        ));
    } else {
        let layout = slots
            .iter()
            .map(|(_, x, y, _, _)| format!("{x}_{y}"))
            .collect::<Vec<_>>()
            .join("|");
        filter.push_str(&format!(
            "{labels}xstack=inputs={n}:layout={layout}:fill=white[stack];\
[stack]pad={w}:{h}:0:0:color=white[out]",
            labels = labels,
            n = sources.len(),
            layout = layout,
            w = w,
            h = h
        ));
    }

    let tmp = out.with_file_name(format!(
        ".{}.{}.part.png",
        out.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        uuid::Uuid::new_v4()
    ));
    cmd.args([
        "-filter_complex",
        &filter,
        "-map",
        "[out]",
        "-frames:v",
        "1",
    ])
    .arg(&tmp)
    .kill_on_drop(true);
    let res = match tokio::time::timeout(std::time::Duration::from_secs(240), cmd.output()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            anyhow::bail!("拼版渲染超时（240s）");
        }
    };
    if !res.status.success() {
        let err = String::from_utf8_lossy(&res.stderr)
            .chars()
            .take(300)
            .collect::<String>();
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("拼版生成失败：{err}");
    }
    if let Err(e) = std::fs::rename(&tmp, &out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(out)
}

/// 单张打印：把照片按选定的旋转/缩放/平移铺满整张相纸，输出 300dpi 图。
pub async fn ensure_photo(
    st: &AppState,
    src: &PrintSource,
    paper: &str,
    t: &PhotoTransform,
    dpi: u32,
    margin_mm: i64,
    border: Option<&BorderSpec>,
) -> anyhow::Result<PathBuf> {
    let dpi = dpi.clamp(72, 600);
    let (w, h) = marker_size(paper, dpi);
    let dir = derived_dir(st);
    std::fs::create_dir_all(&dir)?;
    let key = format!(
        "{}|{}|{}|{}|{}|{}|v5",
        src.id,
        paper,
        dpi,
        margin_mm,
        border
            .map(|b| format!("{}|{}|{}", b.text, b.font, b.size_pt))
            .unwrap_or_default(),
        transform_json(std::slice::from_ref(t))
    );
    let hash = crate::auth::sha256_hex(key.as_bytes());
    let out = dir.join(format!("photo-{}-{}-{}.png", &hash[..16], paper, dpi));
    if out.exists() && std::fs::metadata(&out)?.len() > 1024 {
        return Ok(out);
    }

    let _permit = render_sem()
        .acquire()
        .await
        .map_err(|_| anyhow::anyhow!("渲染队列已关闭"))?;
    if out.exists() && std::fs::metadata(&out)?.len() > 1024 {
        return Ok(out);
    }

    let path = st.cfg.media_dir().join(&src.image_name);
    if !path.exists() {
        anyhow::bail!("原图不存在：{}", src.image_name);
    }
    let fill = margin_mm < 0 && border.is_none();
    let (x, y, iw, ih) = match border {
        Some(spec) => custom_photo_rect(w, h, dpi, spec),
        None => photo_rect(w, h, dpi, margin_mm),
    };
    let mut filter = transform_filter(0, "ph", iw, ih, src, t, fill);
    filter.push_str(&format!(
        ";[ph]pad={w}:{h}:{x}:{y}:color=white[canvas]",
        w = w,
        h = h,
        x = x,
        y = y
    ));
    let mut border_tmp: Option<PathBuf> = None;
    if let Some(spec) = border.filter(|b| !b.text.trim().is_empty()) {
        let text_path = dir.join(format!(".border-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&text_path, spec.text.as_bytes())?;
        let size_px = ((spec.size_pt.max(6) * dpi as i64) / 72).max(8);
        let bottom_px = mm_to_px(border_bottom_mm(spec.size_pt), dpi).min(h / 3);
        filter.push_str(&format!(
            ";[canvas]drawtext=fontfile={font}:textfile={text}:fontcolor=black:fontsize={size}:x=(w-text_w)/2:y=h-{bottom}+({bottom}-text_h)/2-h*1/100[out]",
            font = border_font_path(&spec.font),
            text = text_path.display(),
            size = size_px,
            bottom = bottom_px
        ));
        border_tmp = Some(text_path);
    } else {
        filter.push_str(";[canvas]null[out]");
    }
    let tmp = out.with_file_name(format!(
        ".{}.{}.part.png",
        out.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        uuid::Uuid::new_v4()
    ));
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args(["-y", "-loglevel", "error"])
        .arg("-i")
        .arg(&path)
        .args([
            "-filter_complex",
            &filter,
            "-map",
            "[out]",
            "-frames:v",
            "1",
        ])
        .arg(&tmp)
        .kill_on_drop(true);
    let res = match tokio::time::timeout(std::time::Duration::from_secs(180), cmd.output()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            if let Some(p) = border_tmp.as_ref() {
                let _ = std::fs::remove_file(p);
            }
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Err(_) => {
            if let Some(p) = border_tmp.as_ref() {
                let _ = std::fs::remove_file(p);
            }
            let _ = std::fs::remove_file(&tmp);
            anyhow::bail!("单张打印渲染超时（180s）");
        }
    };
    if let Some(p) = border_tmp.as_ref() {
        let _ = std::fs::remove_file(p);
    }
    if !res.status.success() {
        let err = String::from_utf8_lossy(&res.stderr)
            .chars()
            .take(300)
            .collect::<String>();
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("单张打印生成失败：{err}");
    }
    if let Err(e) = std::fs::rename(&tmp, &out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(out)
}

/// 生成预览用的透明文字层（只画自定义边框文字，供前端叠加在照片上）。
/// 这样浏览器端不需要安装 Noto/URW 等字体，预览和实际打印使用同一套服务端字体。
pub async fn ensure_border_overlay(
    st: &AppState,
    text: &str,
    font: &str,
    size_pt: i64,
    width: u32,
    height: u32,
    dpi: u32,
) -> anyhow::Result<PathBuf> {
    let dir = derived_dir(st);
    std::fs::create_dir_all(&dir)?;
    // v2：旧版本失败时可能留下被 ">128B" 永久复用的坏 PNG，换 key 让旧缓存自然失效。
    let key = format!(
        "{}|{}|{}|{}|{}|{}|v2",
        text, font, size_pt, width, height, dpi
    );
    let hash = crate::auth::sha256_hex(key.as_bytes());
    let out = dir.join(format!("border-{}-{}.png", &hash[..16], dpi));
    if out.exists() && std::fs::metadata(&out)?.len() > 128 {
        return Ok(out);
    }
    let _permit = render_sem()
        .acquire()
        .await
        .map_err(|_| anyhow::anyhow!("渲染队列已关闭"))?;
    // 拿闸门后复检，避免并发请求重复渲染。
    if out.exists() && std::fs::metadata(&out)?.len() > 128 {
        return Ok(out);
    }
    let text_path = dir.join(format!(".border-overlay-{}.txt", uuid::Uuid::new_v4()));
    let tmp = out.with_file_name(format!(
        ".{}.{}.part.png",
        out.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        uuid::Uuid::new_v4()
    ));
    let cleanup = |a: &std::path::Path, b: &std::path::Path| {
        let _ = std::fs::remove_file(a);
        let _ = std::fs::remove_file(b);
    };
    if let Err(e) = std::fs::write(&text_path, text.as_bytes()) {
        cleanup(&tmp, &text_path);
        return Err(anyhow::anyhow!("写边框文字临时文件失败：{e}"));
    }
    let size_px = ((size_pt.max(6) * dpi as i64) / 72).max(8);
    let bottom = mm_to_px(border_bottom_mm(size_pt), dpi).min(height / 3);
    let vf = format!(
        "drawtext=fontfile={font}:textfile={text}:fontcolor=black:fontsize={size}:x=(w-text_w)/2:y=h-{bottom}+({bottom}-text_h)/2-h*1/100",
        font = border_font_path(font),
        text = text_path.display(),
        size = size_px,
        bottom = bottom
    );
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg(format!("color=c=black@0.0:s={width}x{height},format=rgba"))
        .args(["-vf", &vf, "-frames:v", "1", "-pix_fmt", "rgba"])
        .arg(&tmp)
        .kill_on_drop(true);
    let res = match tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            cleanup(&tmp, &text_path);
            return Err(anyhow::anyhow!("边框文字渲染失败：{e}"));
        }
        Err(_) => {
            cleanup(&tmp, &text_path);
            return Err(anyhow::anyhow!("边框文字渲染超时"));
        }
    };
    let _ = std::fs::remove_file(&text_path);
    if !res.status.success() {
        let err = String::from_utf8_lossy(&res.stderr)
            .chars()
            .take(300)
            .collect::<String>();
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("边框文字渲染失败：{err}");
    }
    if let Err(e) = std::fs::rename(&tmp, &out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::anyhow!("保存边框文字失败：{e}"));
    }
    Ok(out)
}

/* ---------------- 证件照排版（4×6 相纸） ---------------- */

/// 证件照物理尺寸（毫米）：国内常用 1 寸 25×35，2 寸 35×49。
pub fn idphoto_size_mm(spec: &str) -> Option<(f32, f32)> {
    match spec {
        "1" => Some((25.0, 35.0)),
        "2" => Some((35.0, 49.0)),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct IdPhotoSlot {
    /// 对应 items 里的下标
    pub image: usize,
    pub x: i64,
    pub y: i64,
    pub w: u32,
    pub h: u32,
}

struct IdRow {
    h: u32,
    items: Vec<(usize, u32, u32)>,
}

fn mm_to_px(mm: f32, dpi: u32) -> u32 {
    if mm <= 0.0 {
        return 0;
    }
    (mm / 25.4 * dpi as f32).round().max(1.0) as u32
}

/// 平均分配：total 张分给 n 张照片，余数从前往后各多 1 张。
pub fn split_even(total: usize, n: usize) -> Vec<usize> {
    if n == 0 {
        return Vec::new();
    }
    let base = total / n;
    let rem = total % n;
    (0..n).map(|i| base + if i < rem { 1 } else { 0 }).collect()
}

fn build_id_rows(shares: &[usize], w: u32, h: u32, per_row: usize) -> Vec<IdRow> {
    let mut rows = Vec::new();
    let mut cur: Vec<(usize, u32, u32)> = Vec::new();
    for (image, count) in shares.iter().enumerate() {
        for _ in 0..*count {
            cur.push((image, w, h));
            if cur.len() == per_row {
                rows.push(IdRow {
                    h,
                    items: std::mem::take(&mut cur),
                });
            }
        }
    }
    if !cur.is_empty() {
        rows.push(IdRow { h, items: cur });
    }
    rows
}

/// 证件照模板（固定张数，不让用户填 1 寸/2 寸各几张）：
/// - 1 寸：3×4 = 12 张
/// - 2 寸：2×3 = 6 张
/// - 混合：左列 3 张 2 寸 + 右侧 2×4 = 8 张 1 寸，2 寸:1 寸 ≈ 1:2.7
pub fn idphoto_template(size: &str) -> (usize, usize) {
    match size {
        "2" => (0, 8),
        "mixed" => (8, 3),
        _ => (12, 0),
    }
}

/// 模板能容纳的最大照片数（混合受 2 寸只有 3 个位置限制）
pub fn idphoto_max_photos(size: &str) -> usize {
    match size {
        "2" => 8,
        "mixed" => 3,
        _ => 12,
    }
}

fn expand_images(shares: &[usize]) -> Vec<usize> {
    let mut out = Vec::new();
    for (image, count) in shares.iter().enumerate() {
        for _ in 0..*count {
            out.push(image);
        }
    }
    out
}

/// 2 寸 8 张横版模板：单张 49×35mm（横放），2 列 ×4 行。
/// 打印出来是一张竖版 4×6，把相纸旋转 90° 后就是 4 列 ×2 行的 8 张 2 寸。
fn twoinch_landscape_layout(n: usize, dpi: u32) -> anyhow::Result<(u32, u32, Vec<IdPhotoSlot>)> {
    let dpi = dpi.clamp(72, 600);
    let width = mm_to_px(4.0 * 25.4, dpi);
    let height = mm_to_px(6.0 * 25.4, dpi);
    let margin = mm_to_px(1.0, dpi) as i64;
    let gap = mm_to_px(1.5, dpi) as i64;
    let (portrait_w, portrait_h) =
        idphoto_size_mm("2").ok_or_else(|| anyhow::anyhow!("缺少 2 寸尺寸定义"))?;
    // 横放：宽 = 49mm，高 = 35mm
    let (w, h) = (mm_to_px(portrait_h, dpi), mm_to_px(portrait_w, dpi));
    let grid_w = 2 * w as i64 + gap;
    let grid_h = 4 * h as i64 + 3 * gap;
    if grid_w > width as i64 - 2 * margin || grid_h > height as i64 - 2 * margin {
        anyhow::bail!("4×6 相纸放不下 8 张 2 寸横版模板");
    }
    let x0 = (width as i64 - grid_w) / 2;
    let y0 = (height as i64 - grid_h) / 2;
    let images = expand_images(&split_even(8, n));
    let mut slots = Vec::with_capacity(8);
    for (i, image) in images.iter().enumerate() {
        let col = i % 2;
        let row = i / 2;
        slots.push(IdPhotoSlot {
            image: *image,
            x: x0 + col as i64 * (w as i64 + gap),
            y: y0 + row as i64 * (h as i64 + gap),
            w,
            h,
        });
    }
    Ok((width, height, slots))
}

/// 混合模板：左列 3 张 2 寸竖排，右侧 2×4 张 1 寸；整体居中，边距尽量窄。
fn mixed_template_layout(n: usize, dpi: u32) -> anyhow::Result<(u32, u32, Vec<IdPhotoSlot>)> {
    let dpi = dpi.clamp(72, 600);
    let width = mm_to_px(4.0 * 25.4, dpi);
    let height = mm_to_px(6.0 * 25.4, dpi);
    let margin = mm_to_px(1.0, dpi) as i64;
    let gap = mm_to_px(1.5, dpi) as i64;
    let (w1, h1) = idphoto_size_mm("1")
        .map(|(w, h)| (mm_to_px(w, dpi), mm_to_px(h, dpi)))
        .unwrap();
    let (w2, h2) = idphoto_size_mm("2")
        .map(|(w, h)| (mm_to_px(w, dpi), mm_to_px(h, dpi)))
        .unwrap();

    let left_h = 3 * h2 as i64 + 2 * gap;
    let right_h = 4 * h1 as i64 + 3 * gap;
    let comp_w = w2 as i64 + gap + 2 * w1 as i64 + gap;
    let comp_h = left_h.max(right_h);
    if comp_w > width as i64 - 2 * margin || comp_h > height as i64 - 2 * margin {
        anyhow::bail!("4×6 相纸放不下混合模板");
    }

    let x0 = (width as i64 - comp_w) / 2;
    let y0 = (height as i64 - comp_h) / 2;
    let images1 = expand_images(&split_even(8, n));
    let images2 = expand_images(&split_even(3, n));
    let mut slots = Vec::with_capacity(11);

    let left_y = y0 + (comp_h - left_h) / 2;
    for (i, image) in images2.iter().enumerate() {
        slots.push(IdPhotoSlot {
            image: *image,
            x: x0,
            y: left_y + i as i64 * (h2 as i64 + gap),
            w: w2,
            h: h2,
        });
    }
    let right_x = x0 + w2 as i64 + gap;
    let right_y = y0 + (comp_h - right_h) / 2;
    for (i, image) in images1.iter().enumerate() {
        let col = i % 2;
        let row = i / 2;
        slots.push(IdPhotoSlot {
            image: *image,
            x: right_x + col as i64 * (w1 as i64 + gap),
            y: right_y + row as i64 * (h1 as i64 + gap),
            w: w1,
            h: h1,
        });
    }
    Ok((width, height, slots))
}

/// 计算 4×6 相纸上的证件照排版。
///
/// 2 寸先排（每行 2 张），1 寸后排（每行 3 张），整体水平/垂直居中；
/// 这样混合排版时两张 2 寸在上、1 寸在下，裁切时不会互相压边。
pub fn idphoto_layout(
    n: usize,
    c1: usize,
    c2: usize,
    dpi: u32,
) -> anyhow::Result<(u32, u32, Vec<IdPhotoSlot>)> {
    if n == 0 {
        anyhow::bail!("至少选择 1 张照片");
    }
    if c1 + c2 == 0 {
        anyhow::bail!("张数至少为 1");
    }
    let dpi = dpi.clamp(72, 600);
    // 新模板的混合排版：左列 3 张 2 寸、右侧 2×4 张 1 寸
    if c1 == 8 && c2 == 3 {
        return mixed_template_layout(n, dpi);
    }
    // 2 寸 8 张：横版排版（2 列 ×4 行，单张 49×35mm），打印后把相纸转 90° 再裁
    if c1 == 0 && c2 == 8 {
        return twoinch_landscape_layout(n, dpi);
    }
    let width = mm_to_px(4.0 * 25.4, dpi);
    let height = mm_to_px(6.0 * 25.4, dpi);
    let margin = mm_to_px(1.0, dpi) as i64;
    let gap = mm_to_px(1.5, dpi) as i64;
    let (w1, h1) = idphoto_size_mm("1")
        .map(|(w, h)| (mm_to_px(w, dpi), mm_to_px(h, dpi)))
        .unwrap();
    let (w2, h2) = idphoto_size_mm("2")
        .map(|(w, h)| (mm_to_px(w, dpi), mm_to_px(h, dpi)))
        .unwrap();

    let shares1 = split_even(c1, n);
    let shares2 = split_even(c2, n);
    let mut rows = build_id_rows(&shares2, w2, h2, 2);
    // 1 寸列数：纯 1 寸且 ≤4 张排 2 列（2×2 更整齐）；混合排版或 5 张以上排 3 列，
    // 给 2 寸留出纵向空间（3 张照片 × 1 寸 + 2 寸只有 3 列才能放下）。
    let per1 = if c1 <= 4 && (c2 == 0 || n <= 2) { 2 } else { 3 };
    rows.extend(build_id_rows(&shares1, w1, h1, per1));

    let inner_w = width as i64 - margin * 2;
    let inner_h = height as i64 - margin * 2;
    let total_h: i64 =
        rows.iter().map(|r| r.h as i64).sum::<i64>() + gap * (rows.len() as i64 - 1).max(0);

    for row in &rows {
        let row_w = row.items.len() as i64 * row.items[0].1 as i64
            + gap * (row.items.len() as i64 - 1).max(0);
        if row_w > inner_w {
            anyhow::bail!("相纸宽度放不下当前排版");
        }
    }
    if total_h > inner_h {
        anyhow::bail!("4×6 相纸放不下：1 寸 {c1} 张 + 2 寸 {c2} 张，请减少张数或改小尺寸");
    }

    let mut slots = Vec::with_capacity(c1 + c2);
    let mut y = margin + (inner_h - total_h) / 2;
    for row in &rows {
        let row_w = row.items.len() as i64 * row.items[0].1 as i64
            + gap * (row.items.len() as i64 - 1).max(0);
        let mut x = margin + (inner_w - row_w) / 2;
        for (image, w, h) in &row.items {
            slots.push(IdPhotoSlot {
                image: *image,
                x,
                y: y + (row.h as i64 - *h as i64) / 2,
                w: *w,
                h: *h,
            });
            x += *w as i64 + gap;
        }
        y += row.h as i64 + gap;
    }
    Ok((width, height, slots))
}

/// 生成（或复用）4×6 证件照拼版图。count1 / count2 是整张相纸上的总张数，
/// 会平均分配给 items 里的每张照片（余数从前往后各多 1 张）。
pub async fn ensure_idphoto(
    st: &AppState,
    sources: &[PrintSource],
    transforms: &[PhotoTransform],
    count1: usize,
    count2: usize,
    dpi: u32,
) -> anyhow::Result<PathBuf> {
    let (width, height, slots) = idphoto_layout(sources.len(), count1, count2, dpi)?;
    if slots.is_empty() {
        anyhow::bail!("没有可打印的证件照");
    }
    let dpi = dpi.clamp(72, 600);
    let dir = derived_dir(st);
    std::fs::create_dir_all(&dir)?;
    let ids: Vec<&str> = sources.iter().map(|s| s.id.as_str()).collect();
    // 版式版本：调整排版/加裁剪线/加照片微调后递增，避免命中旧缓存
    const LAYOUT_VERSION: u32 = 5;
    let key = format!(
        "{}|{}|{}|{}|{}|v{}",
        ids.join(","),
        count1,
        count2,
        dpi,
        transform_json(transforms),
        LAYOUT_VERSION
    );
    let hash = crate::auth::sha256_hex(key.as_bytes());
    let out = dir.join(format!("idphoto-{}-{}.png", &hash[..16], dpi));
    if out.exists() && std::fs::metadata(&out)?.len() > 1024 {
        return Ok(out);
    }

    let _permit = render_sem()
        .acquire()
        .await
        .map_err(|_| anyhow::anyhow!("渲染队列已关闭"))?;
    if out.exists() && std::fs::metadata(&out)?.len() > 1024 {
        return Ok(out);
    }

    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args(["-y", "-loglevel", "error"]);
    for slot in &slots {
        let src = st.cfg.media_dir().join(&sources[slot.image].image_name);
        if !src.exists() {
            anyhow::bail!("原图不存在：{}", sources[slot.image].image_name);
        }
        cmd.arg("-i").arg(&src);
    }

    let mut filter = format!("color=c=white:s={width}x{height}:d=1[base];");
    for (i, slot) in slots.iter().enumerate() {
        // 证件照铺满画幅：自动/手动旋转 + 缩放 / 平移，再按相纸尺寸裁切
        let t = transforms.get(slot.image).cloned().unwrap_or_default();
        filter.push_str(&transform_filter(
            i,
            &format!("p{i}"),
            slot.w,
            slot.h,
            &sources[slot.image],
            &t,
            true,
        ));
        filter.push(';');
    }
    let mut last = String::from("base");
    for (i, slot) in slots.iter().enumerate() {
        let next = format!("b{i}");
        filter.push_str(&format!(
            "[{last}][p{i}]overlay={x}:{y}[{next}];",
            x = slot.x,
            y = slot.y
        ));
        last = next;
    }
    // 在照片外侧 2px 画 1px 浅灰裁剪参考线（落在白边里，不会压到人脸）
    for (i, slot) in slots.iter().enumerate() {
        let next = format!("g{i}");
        filter.push_str(&format!(
            "[{last}]drawbox=x={x}:y={y}:w={w}:h={h}:color=0xD0D0D0@0.85:t=1[{next}];",
            x = (slot.x - 2).max(0),
            y = (slot.y - 2).max(0),
            w = slot.w + 4,
            h = slot.h + 4
        ));
        last = next;
    }
    // 末尾多出的分号会被 ffmpeg 当成一个空滤镜链（No such filter: ''）
    let filter = filter.trim_end_matches(';').to_string();

    let tmp = out.with_file_name(format!(
        ".{}.{}.part.png",
        out.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        uuid::Uuid::new_v4()
    ));
    cmd.args([
        "-filter_complex",
        &filter,
        "-map",
        &format!("[{last}]"),
        "-frames:v",
        "1",
    ])
    .arg(&tmp)
    .kill_on_drop(true);
    let res = tokio::time::timeout(std::time::Duration::from_secs(240), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("证件照排版渲染超时（240s）"))??;
    if !res.status.success() {
        let err = String::from_utf8_lossy(&res.stderr)
            .chars()
            .take(300)
            .collect::<String>();
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("证件照排版失败：{err}");
    }
    std::fs::rename(&tmp, &out)?;
    Ok(out)
}

/// 权限：本人 / 管理员 / 家庭成员（owner、editor、viewer 均可查看）
pub async fn load_item(
    st: &AppState,
    user: &AuthUser,
    item_id: &str,
) -> ApiResult<sqlx::sqlite::SqliteRow> {
    let row = sqlx::query(
        "SELECT id, owner_id, title, image_name, family_id FROM items WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(item_id)
    .fetch_optional(&st.pool)
    .await?
    .ok_or_else(|| ApiError::NotFound("记录不存在".into()))?;

    let owner: String = row.get("owner_id");
    let mut allowed = owner == user.id || user.is_admin();
    if !allowed {
        if let Some(fid) = row.get::<Option<String>, _>("family_id") {
            let hit: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM family_members WHERE family_id = ? AND user_id = ?",
            )
            .bind(fid)
            .bind(&user.id)
            .fetch_optional(&st.pool)
            .await?;
            allowed = hit.is_some();
        }
    }
    if !allowed {
        return Err(ApiError::Forbidden);
    }
    Ok(row)
}

/// GET /api/v1/items/{id}/marker.png?paper=a4&dpi=300
pub async fn image(
    State(st): State<AppState>,
    user: AuthUser,
    Path(item_id): Path<String>,
    Query(q): Query<MarkerQuery>,
) -> ApiResult<Response> {
    let row = load_item(&st, &user, &item_id).await?;
    let image_name: String = row.get("image_name");
    let paper = clean_paper(q.paper.as_deref());
    let dpi = q.dpi.unwrap_or(300).clamp(150, 600);

    let path = ensure_marker(&st, &item_id, &image_name, &paper, dpi)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("目标图生成失败：{e}")))?;
    // 600dpi 的 PNG 可达数十 MB，整体读进内存会在并发下吃爆容器，改为流式输出
    crate::routes::media::file_response(&path, &Default::default(), "private, max-age=86400").await
}

/// GET /share-marker/{token}/marker.png?paper=a4 —— 分享页直接取目标图（凭分享 token，无需登录）
pub async fn public_image(
    State(st): State<AppState>,
    Path(token): Path<String>,
    headers: axum::http::HeaderMap,
    Query(q): Query<MarkerQuery>,
) -> ApiResult<Response> {
    let item_id = crate::routes::share::resolve_granted_item(&st, &headers, &token).await?;
    let image_name: Option<String> =
        sqlx::query_scalar("SELECT image_name FROM items WHERE id = ?1 AND deleted_at IS NULL")
            .bind(&item_id)
            .fetch_optional(&st.pool)
            .await?;
    let Some(image_name) = image_name else {
        return Err(ApiError::NotFound("内容已被删除".into()));
    };

    let paper = clean_paper(q.paper.as_deref());
    let dpi = q.dpi.unwrap_or(300).clamp(150, 600);
    let path = ensure_marker(&st, &item_id, &image_name, &paper, dpi)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("目标图生成失败：{e}")))?;
    crate::routes::media::file_response(&path, &Default::default(), "private, max-age=3600").await
}

/// GET /marker/{id} —— 单页打印版式（浏览器直接打印 / 一键入队打印）
pub async fn page() -> Response {
    // 页面内联了返回逻辑，升级后必须回源校验，避免旧 HTML 仍把「返回」指向播放页。
    (
        [(header::CACHE_CONTROL, "no-cache")],
        Html(include_str!("../../static/marker.html")),
    )
        .into_response()
}

/// 供前端查询版式信息（纸张、目标尺寸、打印机状态）
#[derive(Debug, Deserialize)]
pub struct InfoQuery {
    pub paper: Option<String>,
}

pub async fn info(
    State(st): State<AppState>,
    _user: AuthUser,
    Query(q): Query<InfoQuery>,
) -> ApiResult<axum::Json<serde_json::Value>> {
    let paper = clean_paper(q.paper.as_deref());
    let (w, h) = marker_size(&paper, 300);
    Ok(axum::Json(serde_json::json!({
        "paper": paper,
        "dpi": 300,
        "widthPx": w,
        "heightPx": h,
        "printerConfigured": crate::routes::printers::available(&st).await,
        "printBackend": st.cfg.print_backend,
        "bleedMm": 3,
    })))
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    fn src(w: i64, h: i64) -> PrintSource {
        PrintSource {
            id: "test".into(),
            title: "test".into(),
            image_name: "test.jpg".into(),
            width: w,
            height: h,
        }
    }

    #[test]
    fn double_is_top_bottom() {
        assert_eq!(sheet_grid(2), (1, 2));
    }

    #[test]
    fn sheet_layout_keeps_outer_margin_and_gap() {
        let (_, _, slots) = sheet_layout(2, 1200, 1800, 300, 3);
        assert_eq!(slots.len(), 2);
        assert!(slots[0].1 > 0 && slots[0].2 > 0, "四周应有边距");
        assert_eq!(slots[0].1, slots[1].1, "双拼应上下对齐");
        assert!(slots[1].2 > slots[0].2, "双拼第二张应在下方");
        assert!(slots[1].2 + slots[1].4 < 1800, "下方应有边距");
    }

    #[test]
    fn fill_margin_is_full_bleed_and_no_outer_margin() {
        assert_eq!(photo_rect(1200, 1800, 300, -1), (0, 0, 1200, 1800));
        let (_, _, slots) = sheet_layout(2, 1200, 1800, 300, -1);
        assert_eq!(slots[0].1, 0);
        assert_eq!(slots[0].2, 0);
        // 外圈铺满，但两张之间仍保留 3mm 分隔
        assert!(slots[1].2 > slots[0].2 + slots[0].4);
    }

    #[test]
    fn fill_transform_honours_manual_position() {
        // 手动指定 0°，避免 slot_hints 把横图自动转成竖图后只剩纵向可裁。
        let t0 = PhotoTransform {
            rotate: Some(0),
            x: 0.0,
            y: 0.0,
            ..Default::default()
        };
        let t1 = PhotoTransform {
            rotate: Some(0),
            x: 0.5,
            y: 0.0,
            ..Default::default()
        };
        let f0 = transform_filter(0, "o", 100, 100, &src(200, 100), &t0, true);
        let f1 = transform_filter(0, "o", 100, 100, &src(200, 100), &t1, true);
        assert_ne!(f0, f1, "铺满时 x 必须改变裁切窗口");
    }

    #[test]
    fn zero_margin_is_full_bleed() {
        assert_eq!(photo_rect(1200, 1800, 300, 0), (0, 0, 1200, 1800));
        assert_eq!(photo_rect(1200, 1800, 300, 3), (35, 35, 1130, 1730));
        let (_, _, slots) = sheet_layout(2, 1200, 1800, 300, 0);
        assert_eq!(
            (slots[0].1, slots[0].2, slots[0].3, slots[0].4),
            (0, 0, 1200, 882)
        );
    }

    #[test]
    fn auto_rotation_matches_long_edge_to_long_edge() {
        // 横版照片进竖版槽：转 90°；竖版照片进横版槽：也转 90°。
        assert_eq!(slot_hints(&src(1920, 1080), 600, 900).0, 90);
        assert_eq!(slot_hints(&src(1080, 1920), 900, 600).0, 90);
        // 方向一致时不转
        assert_eq!(slot_hints(&src(1920, 1080), 900, 600).0, 0);
        assert_eq!(slot_hints(&src(1080, 1920), 600, 900).0, 0);
    }
}
