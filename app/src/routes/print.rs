//! 打印队列：入队 / 查询 / 取消 / 后台派发
//!
//! 打印机尚未接入局域网时，`AR_PRINTER_HOST` 为空，
//! 任务保持 `queued` 并写入 `error` 说明原因，等配置后由 worker 自动接手。

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::AppState;

/// 「已提交」多久还没拿到 CUPS 作业号就判失败：lp 本身有 120s 超时，这里多留 60s。
const SUBMIT_TIMEOUT_SECS: i64 = 180;
/// 「打印中」多久还没完成就判失败并尝试取消 CUPS 作业（可用 AR_PRINT_TIMEOUT_MIN 调整）。
fn print_timeout_secs() -> i64 {
    std::env::var("AR_PRINT_TIMEOUT_MIN")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .map(|v| (v * 60.0) as i64)
        .unwrap_or(15 * 60)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintReq {
    pub copies: Option<i64>,
    /// 4x6 / 5x7 / A4 / A6
    pub paper: Option<String>,
    pub note: Option<String>,
    /// photo（默认，作品原图）/ marker（目标图单页版式）
    pub variant: Option<String>,
    /// 指定打印机（printers.id），缺省用默认打印机
    pub printer_id: Option<String>,
    #[serde(default)]
    pub transforms: Option<Vec<crate::routes::marker::PhotoTransform>>,
    /// 页边距（毫米）：0 = 无边距，3 = 四周留 3mm
    #[serde(default)]
    pub margin_mm: Option<i64>,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default)]
    pub color_mode: Option<String>,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub border_custom: Option<bool>,
    #[serde(default)]
    pub border_text: Option<String>,
    #[serde(default)]
    pub border_font: Option<String>,
    #[serde(default)]
    pub border_size: Option<i64>,
}

fn clean_variant(v: Option<&str>) -> String {
    match v.unwrap_or("photo").trim().to_ascii_lowercase().as_str() {
        "marker" => "marker".to_string(),
        _ => "photo".to_string(),
    }
}

fn clean_paper(p: Option<&str>, default: &str) -> String {
    let v = p.unwrap_or(default).trim().to_ascii_lowercase();
    match v.as_str() {
        "4x6" | "a6" | "5x7" | "a4" | "a5" => v,
        _ => default.to_string(),
    }
}

/// 页边距（毫米）：0 = 无边距，3 = 默认边距，-1 = 铺满（裁切）；
/// 其余 1~10 仍兼容旧任务，避免误传把照片缩没。
pub(crate) fn clean_margin(mm: Option<i64>) -> i64 {
    match mm {
        Some(-1) => -1,
        Some(v) => v.clamp(0, 10),
        None => 0,
    }
}

pub(crate) fn clean_quality(v: Option<&str>) -> String {
    match v.unwrap_or("high").trim().to_ascii_lowercase().as_str() {
        "draft" => "draft",
        "normal" => "normal",
        _ => "high",
    }
    .to_string()
}

pub(crate) fn clean_color_mode(v: Option<&str>) -> String {
    match v.unwrap_or("color").trim().to_ascii_lowercase().as_str() {
        "monochrome" | "gray" | "grayscale" | "black" => "monochrome",
        _ => "color",
    }
    .to_string()
}

pub(crate) fn clean_media_type(v: Option<&str>) -> String {
    match v.unwrap_or("photo").trim().to_ascii_lowercase().as_str() {
        "plain" | "stationery" => "plain",
        "inkjet" | "stationery-inkjet" => "inkjet",
        "brother-bp71" | "com.brother-bp71" => "brother-bp71",
        _ => "photo",
    }
    .to_string()
}

fn clean_border_font(v: Option<&str>) -> String {
    match v.unwrap_or("genyo").trim().to_ascii_lowercase().as_str() {
        "genryu" => "genryu",
        "genwan" => "genwan",
        "genseki" => "genseki",
        "gensen" => "gensen",
        "nowar" => "nowar",
        "source-han-serif" => "source-han-serif",
        "unifont" => "unifont",
        "eshanbei" => "eshanbei",
        _ => "genyo",
    }
    .to_string()
}

fn clean_border_size(v: Option<i64>) -> i64 {
    v.unwrap_or(12).clamp(6, 72)
}

/// 应用里的纸张名 → CUPS PPD 的 PageSize 名。
fn ppd_paper_name(paper: &str) -> &str {
    match paper {
        "a4" => "A4",
        "a5" => "A5",
        "a6" => "A6",
        "5x7" => "5x7",
        _ => "4x6",
    }
}

fn ppd_quality(q: &str) -> &'static str {
    match q {
        "draft" => "Draft",
        "high" => "High",
        _ => "Normal",
    }
}

fn ppd_media_type(v: &str) -> Option<&'static str> {
    match v {
        "photo" => Some("PhotographicGlossy"),
        "inkjet" => Some("StationeryInkjet"),
        "brother-bp71" => Some("Com.brotherBp71"),
        _ => None,
    }
}

/// 以磁盘里的原图为准读取宽高。items.width/height 可能被动态照片的
/// 视频转码结果覆盖成视频尺寸，打印方向判断不能用它。
async fn image_dims(
    st: &AppState,
    image_name: &str,
    fallback_w: i64,
    fallback_h: i64,
) -> (i64, i64) {
    let path = st.cfg.media_dir().join(image_name);
    if let Ok(probe) = crate::transcode::probe_media(&path).await {
        if let (Some(w), Some(h)) = (probe.width, probe.height) {
            if w > 0 && h > 0 {
                return (w, h);
            }
        }
    }
    (fallback_w, fallback_h)
}

/// 入队打印一张作品主图
pub async fn create(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(item_id): Path<String>,
    Json(req): Json<PrintReq>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;

    let row = sqlx::query(
        "SELECT id, owner_id, image_name, family_id FROM items WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(&item_id)
    .fetch_optional(&st.pool)
    .await?
    .ok_or_else(|| ApiError::NotFound("记录不存在".into()))?;

    let owner: String = row.get("owner_id");
    let family: Option<String> = row.get("family_id");
    let mut allowed = owner == user.id || user.is_admin();
    if !allowed {
        if let Some(fid) = family.as_deref() {
            let shared: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM family_members WHERE family_id = ? AND user_id = ? AND role IN ('owner','editor')",
            )
            .bind(fid)
            .bind(&user.id)
            .fetch_optional(&st.pool)
            .await?;
            allowed = shared.is_some();
        }
    }
    if !allowed {
        return Err(ApiError::Forbidden);
    }

    let copies = req.copies.unwrap_or(1).clamp(1, 20);
    let variant = clean_variant(req.variant.as_deref());
    let paper = if variant == "marker" {
        crate::routes::marker::clean_paper(req.paper.as_deref())
    } else {
        clean_paper(
            req.paper.as_deref(),
            &crate::routes::printers::default_media(&st).await,
        )
    };
    let note = req
        .note
        .as_deref()
        .unwrap_or("")
        .chars()
        .take(200)
        .collect::<String>();
    let id = uuid::Uuid::new_v4().to_string();
    let ts = now();

    let target = crate::routes::printers::resolve(&st, req.printer_id.as_deref()).await;
    let printer_id = target.as_ref().and_then(|t| t.0.clone());
    let transforms = normalize_transforms(req.transforms.unwrap_or_default(), 1);
    let margin_mm = clean_margin(req.margin_mm);
    let quality = clean_quality(req.quality.as_deref());
    let color_mode = clean_color_mode(req.color_mode.as_deref());
    let media_type = clean_media_type(req.media_type.as_deref());
    let border_custom = req.border_custom.unwrap_or(false) && variant == "photo";
    let border_text = if border_custom {
        req.border_text
            .unwrap_or_default()
            .chars()
            .take(120)
            .collect::<String>()
    } else {
        String::new()
    };
    let border_font = clean_border_font(req.border_font.as_deref());
    let border_size = clean_border_size(req.border_size);
    // 申请制：任何用户（含管理员）在相册点打印都只登记申请，
    // 必须由管理员在打印队列点「打印」放行后，后台 worker 才真正送出。
    let hint = "已提交打印申请，等待管理员在打印队列中确认";

    sqlx::query(
        "INSERT INTO print_jobs (id, item_id, user_id, printer_id, status, approved, error, copies, paper, note, variant, transforms, margin_mm, quality, color_mode, media_type, border_custom, border_text, border_font, border_size, created_at, updated_at)
         VALUES (?, ?, ?, ?, 'queued', 0, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&item_id)
    .bind(&user.id)
    .bind(&printer_id)
    .bind(hint)
    .bind(copies)
    .bind(&paper)
    .bind(&note)
    .bind(&variant)
    .bind(store_transforms(&transforms))
    .bind(margin_mm)
    .bind(&quality)
    .bind(&color_mode)
    .bind(&media_type)
    .bind(if border_custom { 1i64 } else { 0 })
    .bind(&border_text)
    .bind(&border_font)
    .bind(border_size)
    .bind(&ts)
    .bind(&ts)
    .execute(&st.pool)
    .await?;

    Ok(Json(json!({
        "id": id,
        "itemId": item_id,
        "status": "queued",
        "approved": false,
        "copies": copies,
        "paper": paper,
        "variant": variant,
        "printerId": printer_id,
        "printerName": target.as_ref().map(|t| t.1.clone()),
        "printerConfigured": target.is_some(),
        "message": hint,
    })))
}

/// 去重 + 限制最多 9 张（3×3）
fn clean_ids(ids: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        let id = id.trim().to_string();
        if !id.is_empty() && !out.contains(&id) {
            out.push(id);
        }
    }
    out.truncate(9);
    out
}

/// 逐张校验权限：本人 / 管理员 / 家庭 owner·editor；返回渲染所需的源照片信息
async fn authorized_items(
    st: &AppState,
    user: &AuthUser,
    ids: &[String],
) -> ApiResult<Vec<crate::routes::marker::PrintSource>> {
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        let row = sqlx::query(
            "SELECT owner_id, family_id, image_name, title, width, height
             FROM items WHERE id = ? AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("作品不存在：{id}")))?;
        let owner: String = row.get("owner_id");
        let family: Option<String> = row.get("family_id");
        let image_name: String = row.get("image_name");
        let title: String = row.get("title");
        let mut allowed = owner == user.id || user.is_admin();
        if !allowed {
            if let Some(fid) = family.as_deref() {
                let shared: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM family_members WHERE family_id = ? AND user_id = ? AND role IN ('owner','editor')",
                )
                .bind(fid)
                .bind(&user.id)
                .fetch_optional(&st.pool)
                .await?;
                allowed = shared.is_some();
            }
        }
        if !allowed {
            return Err(ApiError::Forbidden);
        }
        let (width, height) = image_dims(
            st,
            &image_name,
            row.get::<Option<i64>, _>("width").unwrap_or(0),
            row.get::<Option<i64>, _>("height").unwrap_or(0),
        )
        .await;
        items.push(crate::routes::marker::PrintSource {
            id: id.clone(),
            title,
            image_name,
            width,
            height,
        });
    }
    Ok(items)
}

/// 解析数据库里存的 JSON 微调数组，补齐/截断到 n 个。
fn parse_transforms_json(
    raw: Option<&str>,
    n: usize,
) -> Vec<crate::routes::marker::PhotoTransform> {
    let mut ts: Vec<crate::routes::marker::PhotoTransform> = raw
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    ts.truncate(n);
    while ts.len() < n {
        ts.push(Default::default());
    }
    ts.into_iter().map(|t| t.sanitized()).collect()
}

/// 前端预览用的紧凑格式：`a,100,0,0|90,150,-20,10`（旋转,缩放%,X%,Y%）
fn parse_tf(raw: Option<&str>, n: usize) -> Vec<crate::routes::marker::PhotoTransform> {
    let mut ts = Vec::new();
    for part in raw.unwrap_or("").split('|') {
        if part.trim().is_empty() {
            continue;
        }
        let mut it = part.split(',');
        let rotate = match it.next().unwrap_or("a").trim() {
            "a" | "" => None,
            v => v
                .parse::<i64>()
                .ok()
                .filter(|r| matches!(r, 0 | 90 | 180 | 270)),
        };
        let scale = it
            .next()
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(100.0)
            / 100.0;
        let x = it.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) / 100.0;
        let y = it.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) / 100.0;
        ts.push(
            crate::routes::marker::PhotoTransform {
                rotate,
                scale,
                x,
                y,
            }
            .sanitized(),
        );
    }
    ts.truncate(n);
    while ts.len() < n {
        ts.push(Default::default());
    }
    ts
}

fn store_transforms(ts: &[crate::routes::marker::PhotoTransform]) -> String {
    let clean: Vec<_> = ts.iter().map(|t| t.sanitized()).collect();
    serde_json::to_string(&clean).unwrap_or_else(|_| "[]".into())
}

fn normalize_transforms(
    mut ts: Vec<crate::routes::marker::PhotoTransform>,
    n: usize,
) -> Vec<crate::routes::marker::PhotoTransform> {
    ts.truncate(n);
    while ts.len() < n {
        ts.push(Default::default());
    }
    ts.into_iter().map(|t| t.sanitized()).collect()
}

fn parse_id_list(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

async fn png_response(path: std::path::PathBuf) -> ApiResult<axum::response::Response> {
    use axum::response::IntoResponse;
    let bytes = tokio::fs::read(&path).await?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response())
}

/// 拼版打印：一次把 1~9 张作品原图按网格排到同一张纸上（省纸，非 AR 定位版式）
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchReq {
    pub item_ids: Vec<String>,
    pub paper: Option<String>,
    pub copies: Option<i64>,
    pub note: Option<String>,
    pub printer_id: Option<String>,
    #[serde(default)]
    pub transforms: Option<Vec<crate::routes::marker::PhotoTransform>>,
    #[serde(default)]
    pub margin_mm: Option<i64>,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default)]
    pub color_mode: Option<String>,
    #[serde(default)]
    pub media_type: Option<String>,
}

pub async fn create_batch(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<BatchReq>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;

    let ids = clean_ids(req.item_ids);
    if ids.is_empty() {
        return Err(ApiError::BadRequest("拼版打印至少需要选择 1 张作品".into()));
    }
    let items = authorized_items(&st, &user, &ids).await?;
    let transforms = normalize_transforms(req.transforms.unwrap_or_default(), items.len());
    let margin_mm = clean_margin(req.margin_mm);
    let quality = clean_quality(req.quality.as_deref());
    let color_mode = clean_color_mode(req.color_mode.as_deref());
    let media_type = clean_media_type(req.media_type.as_deref());

    let copies = req.copies.unwrap_or(1).clamp(1, 20);
    let paper = crate::routes::marker::clean_paper(req.paper.as_deref());
    let note = req
        .note
        .as_deref()
        .unwrap_or("")
        .chars()
        .take(160)
        .collect::<String>();
    let id = uuid::Uuid::new_v4().to_string();
    let ts = now();

    let target = crate::routes::printers::resolve(&st, req.printer_id.as_deref()).await;
    let printer_id = target.as_ref().and_then(|t| t.0.clone());
    let hint = "已提交拼版打印申请，等待管理员在打印队列中确认";

    // job 与 sheet_items 必须同一个事务：中途作品被删/FK 失败时不能留下半个任务。
    let mut tx = st.pool.begin().await?;
    sqlx::query(
        "INSERT INTO print_jobs (id, item_id, user_id, printer_id, status, approved, error, copies, paper, note, variant, transforms, margin_mm, quality, color_mode, media_type, created_at, updated_at)
         VALUES (?, ?, ?, ?, 'queued', 0, ?, ?, ?, ?, 'sheet', ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&ids[0])
    .bind(&user.id)
    .bind(&printer_id)
    .bind(hint)
    .bind(copies)
    .bind(&paper)
    .bind(&note)
    .bind(store_transforms(&transforms))
    .bind(margin_mm)
    .bind(&quality)
    .bind(&color_mode)
    .bind(&media_type)
    .bind(&ts)
    .bind(&ts)
    .execute(&mut *tx)
    .await?;

    for (i, item_id) in ids.iter().enumerate() {
        sqlx::query("INSERT INTO print_sheet_items (job_id, item_id, ord) VALUES (?, ?, ?)")
            .bind(&id)
            .bind(item_id)
            .bind(i as i64)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    Ok(Json(json!({
        "id": id,
        "status": "queued",
        "approved": false,
        "variant": "sheet",
        "paper": paper,
        "copies": copies,
        "count": ids.len(),
        "printerId": printer_id,
        "printerName": target.as_ref().map(|t| t.1.clone()),
        "printerConfigured": target.is_some(),
        "message": hint,
    })))
}

/// 拼版预览：返回 150dpi 的排版图，实际打印用 300dpi。
#[derive(Debug, Deserialize)]
pub struct SheetPreviewQuery {
    #[serde(default)]
    pub items: Option<String>,
    #[serde(default)]
    pub paper: Option<String>,
    /// 紧凑微调：a,100,0,0|90,150,-20,10
    #[serde(default)]
    pub tf: Option<String>,
    #[serde(default)]
    pub margin_mm: Option<i64>,
}

pub async fn sheet_preview(
    State(st): State<AppState>,
    user: AuthUser,
    axum::extract::Query(q): axum::extract::Query<SheetPreviewQuery>,
) -> ApiResult<axum::response::Response> {
    let ids = clean_ids(parse_id_list(q.items.as_deref()));
    if ids.is_empty() {
        return Err(ApiError::BadRequest("缺少 items 参数".into()));
    }
    let items = authorized_items(&st, &user, &ids).await?;
    let transforms = parse_tf(q.tf.as_deref(), items.len());
    let paper = crate::routes::marker::clean_paper(q.paper.as_deref());
    let margin_mm = clean_margin(q.margin_mm);
    let path =
        crate::routes::marker::ensure_sheet(&st, &items, &transforms, &paper, 150, margin_mm)
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    png_response(path).await
}

/// 单张打印预览：一张照片铺满相纸，支持旋转/缩放/平移。
#[derive(Debug, Deserialize)]
pub struct PhotoPreviewQuery {
    #[serde(default)]
    pub item: Option<String>,
    #[serde(default)]
    pub paper: Option<String>,
    #[serde(default)]
    pub tf: Option<String>,
    #[serde(default)]
    pub margin_mm: Option<i64>,
    #[serde(default)]
    pub border_custom: Option<bool>,
    #[serde(default)]
    pub border_text: Option<String>,
    #[serde(default)]
    pub border_font: Option<String>,
    #[serde(default)]
    pub border_size: Option<i64>,
}

pub async fn photo_preview(
    State(st): State<AppState>,
    user: AuthUser,
    axum::extract::Query(q): axum::extract::Query<PhotoPreviewQuery>,
) -> ApiResult<axum::response::Response> {
    let ids = clean_ids(parse_id_list(q.item.as_deref()));
    let Some(id) = ids.first() else {
        return Err(ApiError::BadRequest("缺少 item 参数".into()));
    };
    let items = authorized_items(&st, &user, std::slice::from_ref(id)).await?;
    let transforms = parse_tf(q.tf.as_deref(), 1);
    let paper = clean_paper(
        q.paper.as_deref(),
        &crate::routes::printers::default_media(&st).await,
    );
    let margin_mm = clean_margin(q.margin_mm);
    let border = q
        .border_custom
        .unwrap_or(false)
        .then(|| crate::routes::marker::BorderSpec {
            text: q
                .border_text
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect(),
            font: clean_border_font(q.border_font.as_deref()),
            size_pt: clean_border_size(q.border_size),
        });
    let path = crate::routes::marker::ensure_photo(
        &st,
        &items[0],
        &paper,
        &transforms[0],
        150,
        margin_mm,
        border.as_ref(),
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    png_response(path).await
}

/// 预览用透明文字层：前端直接叠加在预览照片上，字体由服务端渲染。
#[derive(Debug, Deserialize)]
pub struct BorderOverlayQuery {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub font: Option<String>,
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub dpi: Option<u32>,
}

/// GET /api/v1/print-jobs/border-fonts —— 当前服务端真实可用的边框字体。
/// 客户端只展示这里返回的 id，避免自定义镜像缺少字体文件时选了也打印不出来。
pub async fn border_fonts(_user: AuthUser) -> Json<Vec<Value>> {
    let fonts = crate::routes::marker::available_border_fonts()
        .into_iter()
        .map(|spec| json!({ "id": spec.id, "label": spec.label }))
        .collect();
    Json(fonts)
}

pub async fn border_overlay(
    State(st): State<AppState>,
    _user: AuthUser,
    axum::extract::Query(q): axum::extract::Query<BorderOverlayQuery>,
) -> ApiResult<axum::response::Response> {
    let text = q
        .text
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect::<String>();
    if text.trim().is_empty() {
        return Err(ApiError::BadRequest("边框文字为空".into()));
    }
    let width = q.width.unwrap_or(600).clamp(100, 2000);
    let height = q.height.unwrap_or(900).clamp(100, 3000);
    let dpi = q.dpi.unwrap_or(150).clamp(72, 300);
    let path = crate::routes::marker::ensure_border_overlay(
        &st,
        &text,
        &clean_border_font(q.font.as_deref()),
        clean_border_size(q.size),
        width,
        height,
        dpi,
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    png_response(path).await
}

/// 预览版式元数据：返回相纸尺寸与每个槽位的位置、源照片下标、自动方向提示。
/// 前端用 DOM 按槽位渲染，滚轮/拖动可即时跟手，不再等 150dpi 服务端预览。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutQuery {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub items: Option<String>,
    #[serde(default)]
    pub paper: Option<String>,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub margin_mm: Option<i64>,
    #[serde(default)]
    pub border_custom: Option<bool>,
    #[serde(default)]
    pub border_text: Option<String>,
    #[serde(default)]
    pub border_font: Option<String>,
    #[serde(default)]
    pub border_size: Option<i64>,
}

pub async fn layout(
    State(st): State<AppState>,
    user: AuthUser,
    axum::extract::Query(q): axum::extract::Query<LayoutQuery>,
) -> ApiResult<Json<Value>> {
    let mode = match q.mode.as_deref() {
        Some("photo") => "photo",
        Some("idphoto") => "idphoto",
        _ => "sheet",
    };
    let ids = clean_ids(parse_id_list(q.items.as_deref()));
    if ids.is_empty() {
        return Err(ApiError::BadRequest("缺少 items 参数".into()));
    }
    let sources = authorized_items(&st, &user, &ids).await?;

    let paper = if mode == "idphoto" {
        "4x6".to_string()
    } else if mode == "photo" {
        clean_paper(
            q.paper.as_deref(),
            &crate::routes::printers::default_media(&st).await,
        )
    } else {
        crate::routes::marker::clean_paper(q.paper.as_deref())
    };

    let margin_mm = clean_margin(q.margin_mm);
    let border_spec = (mode == "photo" && q.border_custom.unwrap_or(false)).then(|| {
        let text = q
            .border_text
            .as_deref()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect::<String>();
        crate::routes::marker::BorderSpec {
            text,
            font: clean_border_font(q.border_font.as_deref()),
            size_pt: clean_border_size(q.border_size),
        }
    });
    type RawSlot = (usize, i64, i64, u32, u32);
    let (width, height, raw_slots): (u32, u32, Vec<RawSlot>) = match mode {
        "photo" => {
            let (w, h) = crate::routes::marker::marker_size(&paper, 150);
            let (x, y, iw, ih) = match border_spec.as_ref() {
                Some(spec) => crate::routes::marker::custom_photo_rect(w, h, 150, spec),
                None => crate::routes::marker::photo_rect(w, h, 150, margin_mm),
            };
            (w, h, vec![(0, x as i64, y as i64, iw, ih)])
        }
        "sheet" => {
            let (w, h) = crate::routes::marker::marker_size(&paper, 150);
            let (_, _, slots) =
                crate::routes::marker::sheet_layout(sources.len(), w, h, 150, margin_mm);
            let slots = slots
                .into_iter()
                .map(|(image, x, y, sw, sh)| (image, x as i64, y as i64, sw, sh))
                .collect();
            (w, h, slots)
        }
        _ => {
            let size = clean_id_size(q.size.as_deref());
            idphoto_check_photos(size, sources.len()).map_err(ApiError::BadRequest)?;
            let (c1, c2) = crate::routes::marker::idphoto_template(size);
            let (w, h, slots) = crate::routes::marker::idphoto_layout(sources.len(), c1, c2, 150)
                .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            (
                w,
                h,
                slots
                    .into_iter()
                    .map(|s| (s.image, s.x, s.y, s.w, s.h))
                    .collect(),
            )
        }
    };

    let slots: Vec<Value> = raw_slots
        .iter()
        .map(|(image, x, y, w, h)| {
            let (auto, _) = crate::routes::marker::slot_hints(&sources[*image], *w, *h);
            json!({
                "image": image,
                "x": x,
                "y": y,
                "w": w,
                "h": h,
                "autoRotate": auto,
            })
        })
        .collect();

    let border = border_spec.map(|spec| {
        json!({
            "bottomMm": crate::routes::marker::border_bottom_mm(spec.size_pt),
            "text": spec.text,
            "font": spec.font,
            "sizePt": spec.size_pt,
        })
    });
    Ok(Json(json!({
        "mode": mode,
        "paper": paper,
        "width": width,
        "height": height,
        "border": border,
        "slots": slots,
    })))
}

/* ---------------- 证件照拼版 ---------------- */

pub fn clean_id_size(v: Option<&str>) -> &'static str {
    match v.unwrap_or("1").trim().to_ascii_lowercase().as_str() {
        "2" | "2inch" | "2寸" => "2",
        "mixed" | "mix" | "混合" => "mixed",
        _ => "1",
    }
}

/// 证件照模板固定张数；所选照片数不能超过模板位置数（保证每张至少印 1 份）。
fn idphoto_check_photos(size: &str, n: usize) -> Result<(), String> {
    let max = crate::routes::marker::idphoto_max_photos(size);
    if n == 0 {
        return Err("至少选择 1 张照片".into());
    }
    if n > max {
        let label = match size {
            "2" => "2 寸模板",
            "mixed" => "混合模板（3 张 2 寸）",
            _ => "1 寸模板",
        };
        return Err(format!(
            "{label}最多放 {max} 张照片，当前选了 {n} 张，请减少选择"
        ));
    }
    Ok(())
}

/// 证件照拼版：4×6 固定，1 寸 / 2 寸 / 混合，张数在所选照片间平均分配。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdPhotoReq {
    pub item_ids: Vec<String>,
    pub copies: Option<i64>,
    pub printer_id: Option<String>,
    pub size: Option<String>,
    pub note: Option<String>,
    pub quality: Option<String>,
    pub color_mode: Option<String>,
    pub media_type: Option<String>,
    #[serde(default)]
    pub transforms: Option<Vec<crate::routes::marker::PhotoTransform>>,
}

pub async fn create_idphoto(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<IdPhotoReq>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;

    let ids = clean_ids(req.item_ids);
    if ids.is_empty() {
        return Err(ApiError::BadRequest("请至少选择 1 张照片".into()));
    }
    let items = authorized_items(&st, &user, &ids).await?;
    let n = items.len();
    let size = clean_id_size(req.size.as_deref());
    idphoto_check_photos(size, n).map_err(ApiError::BadRequest)?;
    let (count1, count2) = crate::routes::marker::idphoto_template(size);
    let transforms = normalize_transforms(req.transforms.unwrap_or_default(), n);
    // 只做排版校验，不在这里渲染；真正打印时再生成 PNG
    crate::routes::marker::idphoto_layout(n, count1, count2, 300)
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let copies = req.copies.unwrap_or(1).clamp(1, 20);
    let note = req
        .note
        .as_deref()
        .unwrap_or("")
        .chars()
        .take(160)
        .collect::<String>();
    let quality = clean_quality(req.quality.as_deref());
    let color_mode = clean_color_mode(req.color_mode.as_deref());
    let media_type = clean_media_type(req.media_type.as_deref());
    let id = uuid::Uuid::new_v4().to_string();
    let ts = now();

    let target = crate::routes::printers::resolve(&st, req.printer_id.as_deref()).await;
    let printer_id = target.as_ref().and_then(|t| t.0.clone());
    let hint = "已提交证件照打印申请，等待管理员在打印队列中确认";

    let mut tx = st.pool.begin().await?;
    sqlx::query(
        "INSERT INTO print_jobs (id, item_id, user_id, printer_id, status, approved, error, copies, paper, note, variant, id_size, id_count_1, id_count_2, quality, color_mode, media_type, transforms, created_at, updated_at)
         VALUES (?, ?, ?, ?, 'queued', 0, ?, ?, '4x6', ?, 'idphoto', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&ids[0])
    .bind(&user.id)
    .bind(&printer_id)
    .bind(hint)
    .bind(copies)
    .bind(&note)
    .bind(size)
    .bind(count1 as i64)
    .bind(count2 as i64)
    .bind(&quality)
    .bind(&color_mode)
    .bind(&media_type)
    .bind(store_transforms(&transforms))
    .bind(&ts)
    .bind(&ts)
    .execute(&mut *tx)
    .await?;

    for (i, item_id) in ids.iter().enumerate() {
        sqlx::query("INSERT INTO print_sheet_items (job_id, item_id, ord) VALUES (?, ?, ?)")
            .bind(&id)
            .bind(item_id)
            .bind(i as i64)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    Ok(Json(json!({
        "id": id,
        "status": "queued",
        "approved": false,
        "variant": "idphoto",
        "paper": "4x6",
        "copies": copies,
        "size": size,
        "count1": count1,
        "count2": count2,
        "count": n,
        "printerId": printer_id,
        "printerName": target.as_ref().map(|t| t.1.clone()),
        "printerConfigured": target.is_some(),
        "message": hint,
    })))
}

#[derive(Debug, Deserialize)]
pub struct IdPhotoPreviewQuery {
    #[serde(default)]
    pub items: Option<String>,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub tf: Option<String>,
}

pub async fn idphoto_preview(
    State(st): State<AppState>,
    user: AuthUser,
    axum::extract::Query(q): axum::extract::Query<IdPhotoPreviewQuery>,
) -> ApiResult<axum::response::Response> {
    let ids = clean_ids(parse_id_list(q.items.as_deref()));
    if ids.is_empty() {
        return Err(ApiError::BadRequest("缺少 items 参数".into()));
    }
    let items = authorized_items(&st, &user, &ids).await?;
    let size = clean_id_size(q.size.as_deref());
    idphoto_check_photos(size, items.len()).map_err(ApiError::BadRequest)?;
    let (count1, count2) = crate::routes::marker::idphoto_template(size);
    let transforms = parse_tf(q.tf.as_deref(), items.len());
    let path = crate::routes::marker::ensure_idphoto(&st, &items, &transforms, count1, count2, 150)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    png_response(path).await
}

/// 任务详情：供打印队列的「编辑」直接打开预览界面。
pub async fn detail(
    State(st): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let row = sqlx::query(
        "SELECT id, item_id, user_id, status, variant, copies, paper, note, printer_id,
                transforms, id_size, id_count_1, id_count_2, approved, margin_mm,
                quality, color_mode, media_type, border_custom, border_text, border_font, border_size
         FROM print_jobs WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&st.pool)
    .await?
    .ok_or_else(|| ApiError::NotFound("任务不存在".into()))?;
    let owner: String = row.get("user_id");
    if owner != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let variant: String = row
        .get::<Option<String>, _>("variant")
        .unwrap_or_else(|| "photo".into());
    let item_id: String = row.get("item_id");
    let items = if variant == "photo" || variant == "marker" {
        authorized_items(&st, &user, std::slice::from_ref(&item_id)).await?
    } else {
        sheet_items(&st, &id).await?
    };
    let transforms = parse_transforms_json(
        row.get::<Option<String>, _>("transforms").as_deref(),
        items.len(),
    );
    let items_json: Vec<Value> = items
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title,
                "imageName": s.image_name,
                "width": s.width,
                "height": s.height,
            })
        })
        .collect();
    Ok(Json(json!({
        "id": id,
        "itemId": item_id,
        "status": row.get::<String, _>("status"),
        "variant": variant,
        "approved": row.get::<i64, _>("approved") != 0,
        "copies": row.get::<i64, _>("copies"),
        "paper": row.get::<Option<String>, _>("paper"),
        "marginMm": row.get::<i64, _>("margin_mm"),
        "quality": row.get::<String, _>("quality"),
        "colorMode": row.get::<String, _>("color_mode"),
        "mediaType": row.get::<String, _>("media_type"),
        "borderCustom": row.get::<i64, _>("border_custom") != 0,
        "borderText": row.get::<String, _>("border_text"),
        "borderFont": row.get::<String, _>("border_font"),
        "borderSize": row.get::<i64, _>("border_size"),
        "note": row.get::<String, _>("note"),
        "printerId": row.get::<Option<String>, _>("printer_id"),
        "idSize": row.get::<Option<String>, _>("id_size"),
        "count1": row.get::<i64, _>("id_count_1"),
        "count2": row.get::<i64, _>("id_count_2"),
        "items": items_json,
        "transforms": transforms,
    })))
}

/// 修改排队中的任务：份数 / 纸张 / 打印机 / 备注。
///
/// 只允许改还没送出的任务；已提交、打印中、已结束的任务要改只能取消后重新入队，
/// 否则改完的字段对已经送到 CUPS 的作业不生效，容易造成误解。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchJob {
    #[serde(default)]
    pub copies: Option<i64>,
    #[serde(default)]
    pub paper: Option<String>,
    /// 三态：字段缺省 = 不改；null = 跟随默认；字符串 = 指定打印机。
    /// serde 对 `Option<Option<T>>` 无法区分“缺省”和 `null`，所以前端
    /// 想显式清空时同时发 `clearPrinter: true`。
    #[serde(default)]
    pub printer_id: Option<Option<String>>,
    /// 显式清空打印机，跟随默认（优先于 printerId）
    #[serde(default)]
    pub clear_printer: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub transforms: Option<Vec<crate::routes::marker::PhotoTransform>>,
    /// 证件照规格（1 / 2 / mixed），仅 idphoto 任务可改
    #[serde(default)]
    pub id_size: Option<String>,
    #[serde(default)]
    pub margin_mm: Option<i64>,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default)]
    pub color_mode: Option<String>,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub border_custom: Option<bool>,
    #[serde(default)]
    pub border_text: Option<String>,
    #[serde(default)]
    pub border_font: Option<String>,
    #[serde(default)]
    pub border_size: Option<i64>,
}

pub async fn patch(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<PatchJob>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    let row = sqlx::query(
        "SELECT user_id, status, approved, copies, paper, note, variant, printer_id,
                transforms, id_size, id_count_1, id_count_2, margin_mm,
                quality, color_mode, media_type, border_custom, border_text, border_font, border_size
         FROM print_jobs WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&st.pool)
    .await?
    .ok_or_else(|| ApiError::NotFound("任务不存在".into()))?;

    let owner: String = row.get("user_id");
    let status: String = row.get("status");
    let approved: i64 = row.get("approved");
    let variant: String = row
        .get::<Option<String>, _>("variant")
        .unwrap_or_else(|| "photo".into());
    if owner != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    if status != "queued" {
        return Err(ApiError::BadRequest(
            "只有排队中的任务可以修改；已提交或已结束的任务请先取消再重新入队".into(),
        ));
    }
    // 管理员放行后普通用户就不能再改，避免绕过审批
    if approved != 0 && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }

    let copies = body
        .copies
        .unwrap_or_else(|| row.get::<i64, _>("copies"))
        .clamp(1, 20);
    let default_paper = crate::routes::printers::default_media(&st).await;
    // 证件照固定 4×6，重新排版才有意义；不允许把纸张改成 A4 之类
    let paper = if variant == "idphoto" {
        "4x6".to_string()
    } else {
        match body.paper.as_deref() {
            Some(p) if variant == "sheet" || variant == "marker" => {
                crate::routes::marker::clean_paper(Some(p))
            }
            Some(p) => clean_paper(Some(p), &default_paper),
            None => row
                .get::<Option<String>, _>("paper")
                .unwrap_or(default_paper),
        }
    };
    let note = match body.note.as_deref() {
        Some(n) => n.chars().take(200).collect::<String>(),
        None => row.get::<String, _>("note"),
    };
    let margin_mm = if variant == "idphoto" {
        0
    } else {
        clean_margin(
            body.margin_mm
                .or_else(|| Some(row.get::<i64, _>("margin_mm"))),
        )
    };
    let cur_quality: String = row.get("quality");
    let cur_color: String = row.get("color_mode");
    let cur_media: String = row.get("media_type");
    let quality = clean_quality(body.quality.as_deref().or(Some(cur_quality.as_str())));
    let color_mode = clean_color_mode(body.color_mode.as_deref().or(Some(cur_color.as_str())));
    let media_type = clean_media_type(body.media_type.as_deref().or(Some(cur_media.as_str())));
    let cur_border_text: String = row.get("border_text");
    let cur_border_font: String = row.get("border_font");
    let cur_border_size: i64 = row.get("border_size");
    let border_custom = body
        .border_custom
        .unwrap_or_else(|| row.get::<i64, _>("border_custom") != 0)
        && variant == "photo";
    let border_text = if border_custom {
        body.border_text
            .unwrap_or(cur_border_text)
            .chars()
            .take(120)
            .collect::<String>()
    } else {
        String::new()
    };
    let border_font = clean_border_font(
        body.border_font
            .as_deref()
            .or(Some(cur_border_font.as_str())),
    );
    let border_size = clean_border_size(body.border_size.or(Some(cur_border_size)));

    let n: usize = if variant == "photo" {
        1
    } else {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM print_sheet_items WHERE job_id = ?")
            .bind(&id)
            .fetch_one(&st.pool)
            .await?
            .max(0) as usize
    };
    let transforms = match body.transforms {
        Some(ts) => normalize_transforms(ts, n),
        None => parse_transforms_json(row.get::<Option<String>, _>("transforms").as_deref(), n),
    };
    let (id_size, id_count_1, id_count_2) = if variant == "idphoto" {
        let size = body
            .id_size
            .as_deref()
            .map(|s| clean_id_size(Some(s)))
            .unwrap_or_else(|| clean_id_size(row.get::<Option<String>, _>("id_size").as_deref()));
        idphoto_check_photos(size, n).map_err(ApiError::BadRequest)?;
        let (c1, c2) = crate::routes::marker::idphoto_template(size);
        (Some(size.to_string()), c1 as i64, c2 as i64)
    } else {
        (
            row.get::<Option<String>, _>("id_size"),
            row.get::<i64, _>("id_count_1"),
            row.get::<i64, _>("id_count_2"),
        )
    };

    let mut printer_id: Option<String> = row.get("printer_id");
    let mut printer_name: Option<String> = None;
    if body.clear_printer {
        // 显式“跟随默认”：不能依赖 printerId=null（serde 会当成字段缺省）。
        printer_id = None;
    } else if let Some(next) = body.printer_id {
        match next.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            Some(pid) => {
                let name: Option<String> =
                    sqlx::query_scalar("SELECT name FROM printers WHERE id = ?")
                        .bind(&pid)
                        .fetch_optional(&st.pool)
                        .await?;
                let Some(name) = name else {
                    return Err(ApiError::BadRequest(
                        "指定的打印机不存在，请刷新后重试".into(),
                    ));
                };
                printer_id = Some(pid);
                printer_name = Some(name);
            }
            None => printer_id = None,
        }
    }
    if printer_name.is_none() {
        if let Some(pid) = printer_id.as_deref() {
            printer_name = sqlx::query_scalar("SELECT name FROM printers WHERE id = ?")
                .bind(pid)
                .fetch_optional(&st.pool)
                .await?;
        }
    }

    let ts = now();
    let res = sqlx::query(
        "UPDATE print_jobs SET copies = ?, paper = ?, note = ?, printer_id = ?,
                transforms = ?, id_size = ?, id_count_1 = ?, id_count_2 = ?, margin_mm = ?,
                quality = ?, color_mode = ?, media_type = ?,
                border_custom = ?, border_text = ?, border_font = ?, border_size = ?, updated_at = ?
         WHERE id = ? AND status = 'queued'",
    )
    .bind(copies)
    .bind(&paper)
    .bind(&note)
    .bind(&printer_id)
    .bind(store_transforms(&transforms))
    .bind(&id_size)
    .bind(id_count_1)
    .bind(id_count_2)
    .bind(margin_mm)
    .bind(&quality)
    .bind(&color_mode)
    .bind(&media_type)
    .bind(if border_custom { 1i64 } else { 0 })
    .bind(&border_text)
    .bind(&border_font)
    .bind(border_size)
    .bind(&ts)
    .bind(&id)
    .execute(&st.pool)
    .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::BadRequest("任务状态已变化，请刷新后再试".into()));
    }
    tracing::info!(job = %id, by = %user.username, copies, %paper, "print job updated");

    Ok(Json(json!({
        "ok": true,
        "id": id,
        "copies": copies,
        "paper": paper,
        "marginMm": margin_mm,
        "quality": quality,
        "colorMode": color_mode,
        "mediaType": media_type,
        "borderCustom": border_custom,
        "borderText": border_text,
        "borderFont": border_font,
        "borderSize": border_size,
        "note": note,
        "printerId": printer_id,
        "printerName": printer_name,
    })))
}

/// 打印任务列表：本人可见，管理员可看全部
pub async fn list(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    // 管理员与普通用户只在 WHERE 上不同，统一成一条 SQL，避免两份 14 列字段漂移。
    let filter = if user.is_admin() {
        ""
    } else {
        " WHERE j.user_id = ?1"
    };
    let sql = format!(
        "SELECT j.id, j.item_id, j.user_id, j.printer_id, j.status, j.error, j.copies, j.paper, j.note, j.variant, j.approved,
                j.id_size, j.id_count_1, j.id_count_2,
                j.created_at, j.updated_at, j.finished_at, i.title, i.image_name, p.name AS printer_name,
                (SELECT COUNT(*) FROM print_sheet_items si WHERE si.job_id = j.id) AS sheet_count
         FROM print_jobs j LEFT JOIN items i ON i.id = j.item_id LEFT JOIN printers p ON p.id = j.printer_id
         {filter}
         ORDER BY j.created_at DESC LIMIT 100"
    );
    let mut q = sqlx::query(&sql);
    if !user.is_admin() {
        q = q.bind(&user.id);
    }
    let rows = q.fetch_all(&st.pool).await?;
    let count_sql = format!("SELECT COUNT(*) FROM print_jobs j {filter}");
    let mut cq = sqlx::query_scalar::<_, i64>(&count_sql);
    if !user.is_admin() {
        cq = cq.bind(&user.id);
    }
    let total = cq.fetch_one(&st.pool).await?;

    let jobs: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<String, _>("id"),
                "itemId": r.get::<String, _>("item_id"),
                "title": r.get::<Option<String>, _>("title"),
                "imageName": r.get::<Option<String>, _>("image_name"),
                "status": r.get::<String, _>("status"),
                "error": r.get::<Option<String>, _>("error"),
                "copies": r.get::<i64, _>("copies"),
                "paper": r.get::<Option<String>, _>("paper"),
                "note": r.get::<String, _>("note"),
                "variant": r.get::<Option<String>, _>("variant"),
                "approved": r.get::<i64, _>("approved") != 0,
                "printerId": r.get::<Option<String>, _>("printer_id"),
                "printerName": r.get::<Option<String>, _>("printer_name"),
                "idSize": r.get::<Option<String>, _>("id_size"),
                "idCount1": r.get::<i64, _>("id_count_1"),
                "idCount2": r.get::<i64, _>("id_count_2"),
                "sheetCount": r.get::<i64, _>("sheet_count"),
                "createdAt": r.get::<String, _>("created_at"),
                "finishedAt": r.get::<Option<String>, _>("finished_at"),
            })
        })
        .collect();

    // resolve() 已经返回默认打印机的 id，不再单独查一次 printers。
    let resolved = crate::routes::printers::resolve(&st, None).await;
    let printer_configured = resolved.is_some();
    let default_id = resolved.and_then(|(id, _, _)| id);

    Ok(Json(json!({
        "jobs": jobs,
        "total": total,
        "printerConfigured": printer_configured,
        "backend": st.cfg.print_backend,
        "defaultId": default_id,
    })))
}

/// DELETE /api/v1/print-jobs —— 清空已结束的任务记录（管理员清全部，普通用户只清自己的）
///
/// 只删 `done / failed / canceled`：排队中、已提交、正在打印的任务保留，
/// 避免误删正在跑或待审批的记录。
pub async fn clear(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    let res = if user.is_admin() {
        sqlx::query("DELETE FROM print_jobs WHERE status IN ('done','failed','canceled')")
            .execute(&st.pool)
            .await?
    } else {
        sqlx::query(
            "DELETE FROM print_jobs WHERE status IN ('done','failed','canceled') AND user_id=?1",
        )
        .bind(&user.id)
        .execute(&st.pool)
        .await?
    };
    tracing::info!(by = %user.username, removed = res.rows_affected(), "print jobs cleared");
    Ok(Json(json!({ "ok": true, "removed": res.rows_affected() })))
}

/// 取消：除「已完成 / 已取消」外的任何状态都可取消。
///
/// `submitted / printing` 会先尝试 `cancel <cups_job>` 撤掉 CUPS 队列里的作业；
/// 已经送到打印机的字节无法收回，所以返回文案里会说明「可能仍会输出」。
pub async fn cancel(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    let row = sqlx::query("SELECT user_id, status, cups_job FROM print_jobs WHERE id = ?")
        .bind(&id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or_else(|| ApiError::NotFound("任务不存在".into()))?;
    let owner: String = row.get("user_id");
    let status: String = row.get("status");
    let cups_job: Option<String> = row.get("cups_job");
    if owner != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    if status == "done" || status == "canceled" {
        return Err(ApiError::BadRequest("任务已经结束，无需取消".into()));
    }

    let had_sent = status == "submitted" || status == "printing";
    if had_sent {
        if let Some(job) = cups_job.as_deref() {
            cancel_cups(job).await;
        }
    }
    let ts = now();
    let note = had_sent.then_some("已取消；已经送入打印机的部分可能仍会输出");
    let res = sqlx::query(
        "UPDATE print_jobs SET status = 'canceled', error = ?, updated_at = ?, finished_at = ?
         WHERE id = ? AND status NOT IN ('done','canceled')",
    )
    .bind(note)
    .bind(&ts)
    .bind(&ts)
    .bind(&id)
    .execute(&st.pool)
    .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError::BadRequest("任务刚已结束，请刷新列表".into()));
    }
    tracing::info!(job = %id, by = %user.username, prev = %status, "print job canceled");
    Ok(Json(json!({
        "ok": true,
        "status": "canceled",
        "message": note.unwrap_or("已取消"),
    })))
}

/// 撤销 CUPS 队列中的作业（尽力而为，失败不影响本地状态收敛）
pub(crate) async fn cancel_cups(job: &str) {
    let mut cmd = tokio::process::Command::new("cancel");
    cmd.arg(job).kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
        Ok(Ok(o)) if o.status.success() => tracing::info!(cups_job = job, "已取消 CUPS 作业"),
        Ok(Ok(o)) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            tracing::warn!(cups_job = job, %err, "取消 CUPS 作业失败（可能已完成）");
        }
        Ok(Err(e)) => tracing::warn!(cups_job = job, error = %e, "无法执行 cancel"),
        Err(_) => tracing::warn!(cups_job = job, "cancel 超时"),
    }
}

/// 失败任务重试：清空错误、重新排到队尾（created_at 刷新）
pub async fn retry(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    let row = sqlx::query("SELECT user_id, status FROM print_jobs WHERE id = ?")
        .bind(&id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or_else(|| ApiError::NotFound("任务不存在".into()))?;
    let owner: String = row.get("user_id");
    let status: String = row.get("status");
    if owner != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    if status != "failed" && status != "canceled" {
        return Err(ApiError::BadRequest(
            "只有失败或已取消的任务可以重试".into(),
        ));
    }
    let stored_printer: Option<String> =
        sqlx::query_scalar("SELECT printer_id FROM print_jobs WHERE id = ?")
            .bind(&id)
            .fetch_optional(&st.pool)
            .await?
            .flatten();
    let alive: Option<(String,)> = sqlx::query_as(
        "SELECT i.id FROM print_jobs j JOIN items i ON i.id = j.item_id \
         WHERE j.id = ? AND i.deleted_at IS NULL",
    )
    .bind(&id)
    .fetch_optional(&st.pool)
    .await?;
    if alive.is_none() {
        return Err(ApiError::BadRequest("作品已删除，无法重试".into()));
    }

    let ts = now();
    // 管理员重试视为已确认，直接放行；普通用户重试回到「待打印」，需管理员再点一次
    let approved = if user.is_admin() { 1 } else { 0 };
    // 绑回当前实际可用的打印机：原打印机被删除时 resolve 会回落到默认机，
    // 避免重试后再次出现「任务没有指定打印机」。
    let resolved_id = crate::routes::printers::resolve(&st, stored_printer.as_deref())
        .await
        .and_then(|t| t.0);
    sqlx::query(
        "UPDATE print_jobs SET status = 'queued', approved = ?, error = NULL, created_at = ?, updated_at = ?, finished_at = NULL, printer_id = ? WHERE id = ?",
    )
    .bind(approved)
    .bind(&ts)
    .bind(&ts)
    .bind(&resolved_id)
    .bind(&id)
    .execute(&st.pool)
    .await?;
    Ok(Json(
        json!({ "ok": true, "status": "queued", "approved": approved == 1 }),
    ))
}

/// 管理员确认打印：放行「待打印」的申请，后台 worker 才会真正派发到打印机
pub async fn release(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let row = sqlx::query("SELECT status, approved, printer_id FROM print_jobs WHERE id = ?")
        .bind(&id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or_else(|| ApiError::NotFound("任务不存在".into()))?;
    let status: String = row.get("status");
    let printer_id: Option<String> = row.get("printer_id");
    if status != "queued" {
        return Err(ApiError::BadRequest("只有待打印的任务可以确认打印".into()));
    }
    // 入队时还没有打印机、之后才添加的任务：放行时把实际要用的打印机写回任务，
    // 否则列表一直显示「默认打印机」，改默认机后也说不清这单最终去了哪台。
    let resolved = crate::routes::printers::resolve(&st, printer_id.as_deref()).await;
    if resolved.is_none() {
        return Err(ApiError::BadRequest(
            "尚未添加可用打印机，请先在「打印机」中添加或手动填写地址".into(),
        ));
    }
    let resolved_id = resolved.and_then(|t| t.0);
    let ts = now();
    sqlx::query(
        "UPDATE print_jobs SET approved = 1, error = NULL, updated_at = ?, printer_id = ? WHERE id = ?",
    )
    .bind(&ts)
    .bind(&resolved_id)
    .bind(&id)
    .execute(&st.pool)
    .await?;
    Ok(Json(json!({
        "ok": true,
        "id": id,
        "status": "queued",
        "approved": true,
        "printerId": resolved_id,
    })))
}

/// 后台 worker：每 5 秒扫一次队列。
///
/// - 状态收敛不再依赖「当前有没有打印机」：否则打印机被删/换之后，卡在 printing 的任务永远没人收尾
/// - 派发只在有可用打印机时进行
pub fn spawn_worker(st: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        let mut ticks: u32 = 0;
        loop {
            ticker.tick().await;
            ticks = ticks.wrapping_add(1);
            // 回查 CUPS 每 15 秒一次即可，避免频繁起 lpstat 子进程
            if ticks % 3 == 0 {
                if let Err(e) = reconcile_jobs(&st).await {
                    tracing::warn!(error = %e, "打印状态收敛失败");
                }
            }
            if !crate::routes::printers::available(&st).await {
                continue; // 打印机未接入，任务静默留在队列
            }
            if let Err(e) = dispatch_once(&st).await {
                tracing::warn!(error = %e, "打印派发失败");
            }
        }
    });
}

fn age_secs(ts: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(ts)
        .map(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds())
        .unwrap_or(0)
}

/// 有 CUPS 作业号时回查真实状态；查不到/卡住时按超时收敛。
///
/// 1. 在 completed 列表里 → done
/// 2. 在 not-completed 列表里但超过 `AR_PRINT_TIMEOUT_MIN`（默认 15 分钟）→ 取消 CUPS 作业并置 failed
/// 3. 两个列表都没有且已过 2 分钟宽限 → failed（队列可能被重建/作业被清掉，无法确认）
/// 4. lpstat 报错（队列不存在、CUPS 没跑）且已过 2 分钟 → failed
/// 5. 旧任务没有 cups_job → 10 分钟后兜底 done（升级前的任务无法回查）
async fn reconcile_jobs(st: &AppState) -> anyhow::Result<()> {
    let rows = sqlx::query(
        "SELECT id, status, cups_job, cups_queue, updated_at FROM print_jobs
         WHERE status IN ('submitted','printing')",
    )
    .fetch_all(&st.pool)
    .await?;

    for r in rows {
        let id: String = r.get("id");
        let status: String = r.get("status");
        let cups_job: Option<String> = r.get("cups_job");
        let cups_queue: Option<String> = r.get("cups_queue");
        let age = age_secs(&r.get::<String, _>("updated_at"));

        // 提交阶段卡住：worker 在 lp 之前/之间退出，状态会永远停在 submitted
        if status == "submitted" {
            if age > SUBMIT_TIMEOUT_SECS {
                set_status(
                    st,
                    &id,
                    "submitted",
                    "failed",
                    Some("提交超时：3 分钟未收到 CUPS 作业号，请检查 CUPS 是否在运行后重试"),
                )
                .await?;
            }
            continue;
        }

        let Some(job) = cups_job.filter(|s| !s.trim().is_empty()) else {
            // 旧版本升级上来的任务：没有作业号，10 分钟后按完成处理，避免永久「打印中」
            if age > 600 {
                set_status(st, &id, "printing", "done", None).await?;
            }
            continue;
        };
        let queue = cups_queue.unwrap_or_default();
        if queue.is_empty() {
            // 旧任务没有队列名，同样按时间兜底
            if age > 600 {
                set_status(st, &id, "printing", "done", None).await?;
            }
            continue;
        }

        let not_done = lpstat(&["-W", "not-completed", "-o", &queue]).await;
        let completed = lpstat(&["-W", "completed", "-o", &queue]).await;

        if let Ok(list) = &completed {
            if job_in(list, &job) {
                set_status(st, &id, "printing", "done", None).await?;
                continue;
            }
        }

        match &not_done {
            Ok(list) if job_in(list, &job) => {
                let timeout = print_timeout_secs();
                if age > timeout {
                    cancel_cups(&job).await;
                    let mins = timeout / 60;
                    let msg = format!(
                        "打印超时：超过 {mins} 分钟仍未完成，已尝试取消 CUPS 作业；请检查打印机是否缺纸、离线或队列卡住"
                    );
                    set_status(st, &id, "printing", "failed", Some(&msg)).await?;
                }
            }
            // 队列还在但作业不见了：CUPS 已清掉记录，无法确认有没有打出来
            Ok(_) => {
                if age > 120 {
                    set_status(
                        st,
                        &id,
                        "printing",
                        "failed",
                        Some("CUPS 中已找不到该作业（队列可能被重建或作业记录被清除），无法确认是否打印，请重试"),
                    )
                    .await?;
                }
            }
            Err(e) => {
                if age > 120 {
                    let msg = format!("无法查询打印状态（{e}），请重新检测打印机后重试");
                    set_status(st, &id, "printing", "failed", Some(&msg)).await?;
                }
            }
        }
    }
    Ok(())
}

async fn lpstat(args: &[&str]) -> anyhow::Result<String> {
    let mut cmd = tokio::process::Command::new("lpstat");
    cmd.args(args).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("lpstat 超时"))??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!(
            "{}",
            if err.is_empty() {
                "lpstat 返回非零"
            } else {
                &err
            }
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn job_in(list: &str, job: &str) -> bool {
    list.lines()
        .any(|l| l.split_whitespace().next() == Some(job))
}

/// 条件更新状态：`from` 不匹配时不覆盖，避免和「取消」并发时把 canceled 改回 failed/done。
async fn set_status(
    st: &AppState,
    id: &str,
    from: &str,
    to: &str,
    error: Option<&str>,
) -> anyhow::Result<u64> {
    let ts = now();
    let n = sqlx::query(
        "UPDATE print_jobs SET status = ?, error = ?, updated_at = ?, finished_at = ? WHERE id = ? AND status = ?",
    )
    .bind(to)
    .bind(error)
    .bind(&ts)
    .bind(if to == "failed" || to == "done" || to == "canceled" {
        Some(ts.as_str())
    } else {
        None
    })
    .bind(id)
    .bind(from)
    .execute(&st.pool)
    .await?
    .rows_affected();
    if n > 0 && (to == "failed" || to == "done") {
        tracing::info!(job = id, %to, ?error, "打印任务状态收敛");
    }
    Ok(n)
}

/// 读取拼版任务关联的作品（按 ord 排序）
async fn sheet_items(
    st: &AppState,
    job_id: &str,
) -> anyhow::Result<Vec<crate::routes::marker::PrintSource>> {
    let rows = sqlx::query(
        "SELECT si.item_id, i.image_name, i.title, i.width, i.height
         FROM print_sheet_items si
         JOIN items i ON i.id = si.item_id
         WHERE si.job_id = ?1 ORDER BY si.ord",
    )
    .bind(job_id)
    .fetch_all(&st.pool)
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let image_name: String = r.get("image_name");
        let (width, height) = image_dims(
            st,
            &image_name,
            r.get::<Option<i64>, _>("width").unwrap_or(0),
            r.get::<Option<i64>, _>("height").unwrap_or(0),
        )
        .await;
        items.push(crate::routes::marker::PrintSource {
            id: r.get("item_id"),
            title: r.get("title"),
            image_name,
            width,
            height,
        });
    }
    Ok(items)
}

async fn dispatch_once(st: &AppState) -> anyhow::Result<()> {
    // raw 是「只入队不真打」的应急/调试后端：批准后直接收尾，
    // 不能永远停在 queued（前端会一直显示“排队中”）。
    if st.cfg.print_backend == "raw" {
        let ts = now();
        sqlx::query(
            "UPDATE print_jobs SET status='done', error='raw 后端：仅记录，未实际提交打印机',
                    updated_at=?, finished_at=? WHERE status='queued' AND approved=1",
        )
        .bind(&ts)
        .bind(&ts)
        .execute(&st.pool)
        .await?;
        return Ok(());
    }
    let rows = sqlx::query(
        "SELECT j.id, j.item_id, j.copies, j.paper, j.variant, j.printer_id,
                j.id_count_1, j.id_count_2, j.transforms, j.margin_mm,
                j.quality, j.color_mode, j.media_type,
                j.border_custom, j.border_text, j.border_font, j.border_size,
                i.image_name, i.title, i.width, i.height
         FROM print_jobs j JOIN items i ON i.id = j.item_id
         WHERE j.status = 'queued' AND j.approved = 1 ORDER BY j.created_at LIMIT 2",
    )
    .fetch_all(&st.pool)
    .await?;

    for r in rows {
        let id: String = r.get("id");
        let copies: i64 = r.get("copies");
        let mut paper: Option<String> = r.get("paper");
        let item_id: String = r.get("item_id");
        let image: String = r.get("image_name");
        let title: String = r.get("title");
        let width: i64 = r.get::<Option<i64>, _>("width").unwrap_or(0);
        let height: i64 = r.get::<Option<i64>, _>("height").unwrap_or(0);
        let job_printer: Option<String> = r.get("printer_id");
        let variant: String = r
            .get::<Option<String>, _>("variant")
            .unwrap_or_else(|| "photo".into());
        let stored = r.get::<Option<String>, _>("transforms");
        let margin_mm = clean_margin(Some(r.get::<i64, _>("margin_mm")));
        let quality: String = r.get("quality");
        let color_mode: String = r.get("color_mode");
        let media_type: String = r.get("media_type");
        let border_custom = r.get::<i64, _>("border_custom") != 0 && variant == "photo";
        let border_text: String = r.get("border_text");
        let border_font: String = r.get("border_font");
        let border_size: i64 = r.get("border_size");
        let border = border_custom.then_some(crate::routes::marker::BorderSpec {
            text: border_text,
            font: border_font,
            size_pt: border_size,
        });
        let (width, height) = image_dims(st, &image, width, height).await;
        let source = crate::routes::marker::PrintSource {
            id: item_id.clone(),
            title,
            image_name: image.clone(),
            width,
            height,
        };

        // 目标图需要先把单页版式渲染出来；拼版/证件照需要先把多格合成；失败直接置 failed，不阻塞队列
        let path = if variant == "marker" {
            let mpaper = crate::routes::marker::clean_paper(paper.as_deref());
            match crate::routes::marker::ensure_marker(st, &item_id, &image, &mpaper, 300).await {
                Ok(p) => p,
                Err(e) => {
                    let msg = format!("目标图生成失败：{e}");
                    set_status(st, &id, "queued", "failed", Some(msg.as_str())).await?;
                    continue;
                }
            }
        } else if variant == "idphoto" {
            // 证件照固定 4×6，忽略历史数据里可能存在的其他纸张
            paper = Some("4x6".to_string());
            let items = sheet_items(st, &id).await?;
            let ts = parse_transforms_json(stored.as_deref(), items.len());
            let c1 = r.get::<i64, _>("id_count_1").max(0) as usize;
            let c2 = r.get::<i64, _>("id_count_2").max(0) as usize;
            match crate::routes::marker::ensure_idphoto(st, &items, &ts, c1, c2, 300).await {
                Ok(p) => p,
                Err(e) => {
                    let msg = format!("证件照排版失败：{e}");
                    set_status(st, &id, "queued", "failed", Some(msg.as_str())).await?;
                    continue;
                }
            }
        } else if variant == "sheet" {
            let items = sheet_items(st, &id).await?;
            let ts = parse_transforms_json(stored.as_deref(), items.len());
            let spaper = crate::routes::marker::clean_paper(paper.as_deref());
            match crate::routes::marker::ensure_sheet(st, &items, &ts, &spaper, 300, margin_mm)
                .await
            {
                Ok(p) => p,
                Err(e) => {
                    let msg = format!("拼版生成失败：{e}");
                    set_status(st, &id, "queued", "failed", Some(msg.as_str())).await?;
                    continue;
                }
            }
        } else {
            // 单张打印也走排版，支持旋转/缩放/平移
            let ts = parse_transforms_json(stored.as_deref(), 1);
            let ppaper = crate::routes::marker::clean_paper(paper.as_deref());
            match crate::routes::marker::ensure_photo(
                st,
                &source,
                &ppaper,
                &ts[0],
                300,
                margin_mm,
                border.as_ref(),
            )
            .await
            {
                Ok(p) => p,
                Err(e) => {
                    let msg = format!("单张打印排版失败：{e}");
                    set_status(st, &id, "queued", "failed", Some(msg.as_str())).await?;
                    continue;
                }
            }
        };

        if !path.exists() {
            let msg = format!("源文件不存在：{}", path.display());
            set_status(st, &id, "queued", "failed", Some(msg.as_str())).await?;
            continue;
        }

        // 实际要用的打印机：任务指定的 → 默认 → 环境变量；并写回任务，列表能看到最终去向
        let resolved_id = crate::routes::printers::resolve(st, job_printer.as_deref())
            .await
            .and_then(|t| t.0);
        let ts = now();
        let n = sqlx::query(
            "UPDATE print_jobs SET status = 'submitted', printer_id = ?, updated_at = ?, error = NULL
             WHERE id = ? AND status = 'queued' AND approved = 1",
        )
        .bind(&resolved_id)
        .bind(&ts)
        .bind(&id)
        .execute(&st.pool)
        .await?
        .rows_affected();
        if n == 0 {
            // 渲染期间任务被取消/修改，放弃派发
            continue;
        }

        let target = crate::routes::printers::ensure_queue(st, resolved_id.as_deref()).await;
        let queue = match target {
            Ok(q) => q,
            Err(e) => {
                // 队列建不起来通常是 CUPS 没跑或地址不可达，直接标失败并把原因带给前端
                let msg = format!("打印队列准备失败：{e}");
                set_status(st, &id, "submitted", "failed", Some(msg.as_str())).await?;
                tracing::warn!(job = %id, error = %e, "建 CUPS 队列失败");
                continue;
            }
        };

        let paper_name = paper.unwrap_or_else(|| st.cfg.print_media_default.clone());
        let caps = crate::routes::printers::queue_capabilities(&queue)
            .await
            .ok();
        let mut media = ppd_paper_name(&paper_name).to_string();
        if margin_mm <= 0 {
            if let Some(caps) = &caps {
                if caps
                    .borderless
                    .iter()
                    .any(|p| p == &paper_name.to_ascii_lowercase())
                {
                    media = format!("{media}.Borderless");
                } else {
                    tracing::warn!(job = %id, paper = %paper_name, "打印机不支持该纸张无边距，回退为有边距");
                }
            }
        }
        // 后端只有 CUPS+socket（目标机型无 IPP/AirPrint）
        // 打印机不通时 lp 可能长时间挂住 CUPS，必须给超时，否则 worker 被占死
        let mut cmd = tokio::process::Command::new("lp");
        cmd.arg("-d")
            .arg(&queue)
            .arg("-o")
            .arg(format!("media={media}"))
            .arg("-o")
            .arg("fit-to-page");
        if let Some(caps) = &caps {
            if caps.quality.iter().any(|q| q == &quality) {
                cmd.arg("-o")
                    .arg(format!("cupsPrintQuality={}", ppd_quality(&quality)));
            }
            if color_mode == "monochrome" && caps.color_modes.iter().any(|c| c == "monochrome") {
                cmd.arg("-o").arg("ColorModel=Gray");
            }
            if let Some(mt) = ppd_media_type(&media_type) {
                if caps.media_types.iter().any(|m| m.value == media_type) {
                    cmd.arg("-o").arg(format!("MediaType={mt}"));
                }
            }
        }
        cmd.arg("-n")
            .arg(copies.to_string())
            .arg(&path)
            .kill_on_drop(true);
        let out = match tokio::time::timeout(Duration::from_secs(120), cmd.output()).await {
            Ok(r) => r,
            Err(_) => {
                set_status(
                    st,
                    &id,
                    "submitted",
                    "failed",
                    Some("lp 提交超时（120s），请检查打印机/CUPS 是否可达"),
                )
                .await?;
                tracing::warn!(job = %id, "lp 超时");
                continue;
            }
        };

        match out {
            Ok(o) if o.status.success() => {
                let stdout = String::from_utf8_lossy(&o.stdout);
                let cups_job = stdout
                    .split("request id is ")
                    .nth(1)
                    .and_then(|s| s.split_whitespace().next())
                    .map(|s| s.to_string());
                let ts2 = now();
                let n = sqlx::query(
                    "UPDATE print_jobs SET status = 'printing', cups_job = ?, cups_queue = ?, error = NULL, updated_at = ?
                     WHERE id = ? AND status = 'submitted'",
                )
                .bind(&cups_job)
                .bind(&queue)
                .bind(&ts2)
                .bind(&id)
                .execute(&st.pool)
                .await?
                .rows_affected();
                if n == 0 {
                    // 提交期间被取消：CUPS 作业已经产生，尽量撤回
                    if let Some(j) = cups_job.as_deref() {
                        cancel_cups(j).await;
                    }
                    tracing::info!(job = %id, "任务在提交期间被取消，已尝试撤回 CUPS 作业");
                } else {
                    tracing::info!(job = %id, cups_job = ?cups_job, %queue, "打印已提交 CUPS");
                }
            }
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr)
                    .chars()
                    .take(300)
                    .collect::<String>();
                set_status(st, &id, "submitted", "failed", Some(&err)).await?;
                tracing::warn!(job = %id, %err, "打印失败");
            }
            Err(e) => {
                let err = format!("无法执行 lp：{e}（容器内需安装 cups-client）");
                set_status(st, &id, "submitted", "failed", Some(&err)).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod margin_tests {
    use super::clean_margin;

    #[test]
    fn fill_sentinel_is_preserved() {
        assert_eq!(clean_margin(Some(-1)), -1);
        assert_eq!(clean_margin(Some(3)), 3);
        assert_eq!(clean_margin(None), 0);
    }
}
