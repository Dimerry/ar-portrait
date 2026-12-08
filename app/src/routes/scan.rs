//! 扫描目标列表：只返回带视频的作品，供 Web 本地 TraceAR 使用。
//!
//! 目标 marker（.tracear）在服务端按需预编译并缓存（derived/tracear/），
//! Web 端直接下载 marker 字节，不再在浏览器里下载原图 + 编译。

use std::path::{Path, PathBuf};

use axum::extract::{Path as AxPath, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::AppState;

/// Web 扫描编译目标图的长边（与 web/scan-tracear.js 的 compileImage(..., 512) 保持一致）。
pub(crate) const TRACEAR_MAX_SIDE: u32 = 512;
const TRACEAR_MARKER_MAX: u32 = 1024;
/// marker 编译参数版本：长边/编译器配置变化时递增，旧缓存自动失效。
const TRACEAR_MARKER_VERSION: &str = "v2";
/// 单次下发给 Web 扫描的目标上限。
const SCAN_TARGET_LIMIT: i64 = 200;

pub async fn targets(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        title: String,
        image_name: String,
        video_name: String,
    }
    // 管理员的扫描目标库只含自己的作品；成员照片由「成员照片管理」单独处理，
    // 不能作为管理员的目标同步给 Android 客户端。
    let total: i64 = if user.is_admin() {
        sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM items i
               WHERE i.deleted_at IS NULL AND i.status = 'ready' AND i.image_name <> ''
                 AND i.video_name IS NOT NULL AND i.video_name <> ''
                 AND i.owner_id = ?"#,
        )
        .bind(&user.id)
        .fetch_one(&st.pool)
        .await
        .map_err(ApiError::from)?
    } else {
        sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM items i
               WHERE i.deleted_at IS NULL AND i.status = 'ready' AND i.image_name <> ''
                 AND i.video_name IS NOT NULL AND i.video_name <> ''
                 AND (
                   i.owner_id = ?
                   OR (i.family_id IS NOT NULL AND i.family_id IN (
                         SELECT family_id FROM family_members WHERE user_id = ?
                   ))
                 )"#,
        )
        .bind(&user.id)
        .bind(&user.id)
        .fetch_one(&st.pool)
        .await
        .map_err(ApiError::from)?
    };

    let rows: Vec<Row> = if user.is_admin() {
        sqlx::query_as(
            r#"SELECT i.id, i.title, i.image_name, i.video_name
               FROM items i
               WHERE i.deleted_at IS NULL AND i.status = 'ready' AND i.image_name <> ''
                 AND i.video_name IS NOT NULL AND i.video_name <> ''
                 AND i.owner_id = ?
               ORDER BY i.created_at DESC
               LIMIT ?"#,
        )
        .bind(&user.id)
        .bind(SCAN_TARGET_LIMIT)
        .fetch_all(&st.pool)
        .await
        .map_err(ApiError::from)?
    } else {
        sqlx::query_as(
            r#"SELECT i.id, i.title, i.image_name, i.video_name
               FROM items i
               WHERE i.deleted_at IS NULL AND i.status = 'ready' AND i.image_name <> ''
                 AND i.video_name IS NOT NULL AND i.video_name <> ''
                 AND (
                   i.owner_id = ?
                   OR (i.family_id IS NOT NULL AND i.family_id IN (
                         SELECT family_id FROM family_members WHERE user_id = ?
                   ))
                 )
               ORDER BY i.created_at DESC
               LIMIT ?"#,
        )
        .bind(&user.id)
        .bind(&user.id)
        .bind(SCAN_TARGET_LIMIT)
        .fetch_all(&st.pool)
        .await
        .map_err(ApiError::from)?
    };

    let list: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "title": r.title,
                "imageUrl": format!("/f/{}", r.image_name),
                "videoUrl": format!("/f/{}", r.video_name),
                "markerUrl": format!("/api/v1/scan/marker/{}", r.id),
            })
        })
        .collect();
    let truncated = total > list.len() as i64;
    Ok(Json(json!({
        "ok": true,
        "targets": list,
        "total": total,
        "truncated": truncated,
    })))
}

/// GET /api/v1/scan/marker/{item_id} —— 返回该目标的预编译 TraceAR marker。
/// 校验登录与可见性（与 targets 列表同规则），按需编译并缓存。
/// POST /api/v1/scan/precompile?size=512 —— 管理员一次性编译当前可见的扫描目标。
/// 只做服务端 marker 缓存，不改变作品；返回编译成功/失败数。
pub async fn precompile(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Query(q): Query<MarkerQuery>,
) -> ApiResult<Json<Value>> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    crate::auth::check_csrf(&user, &headers)?;
    let size = q.size.unwrap_or(TRACEAR_MAX_SIDE).clamp(256, TRACEAR_MARKER_MAX);
    let started = std::time::Instant::now();

    let rows: Vec<(String, String)> = sqlx::query_as(
        r#"SELECT i.id, i.image_name
           FROM items i
           WHERE i.deleted_at IS NULL AND i.status = 'ready' AND i.image_name <> ''
             AND i.video_name IS NOT NULL AND i.video_name <> ''
             AND i.owner_id = ?
           ORDER BY i.created_at DESC
           LIMIT ?"#,
    )
    .bind(&user.id)
    .bind(SCAN_TARGET_LIMIT)
    .fetch_all(&st.pool)
    .await
    .map_err(ApiError::from)?;

    let total = rows.len();
    let mut compiled = 0usize;
    let mut failed = 0usize;
    for (id, image) in rows {
        match ensure_tracear_marker(&st, &id, &image, size).await {
            Ok(_) => compiled += 1,
            Err(e) => {
                failed += 1;
                tracing::warn!(item = %id, error = %e, "precompile scan marker failed");
            }
        }
    }
    Ok(Json(json!({
        "ok": true,
        "total": total,
        "compiled": compiled,
        "failed": failed,
        "size": size,
        "elapsedMs": started.elapsed().as_millis() as u64,
    })))
}

#[derive(serde::Deserialize)]
pub struct MarkerQuery {
    /// 编译长边；Web 默认 512，Android 目标库用 640。
    pub size: Option<u32>,
}

pub async fn marker(
    State(st): State<AppState>,
    user: AuthUser,
    AxPath(item_id): AxPath<String>,
    Query(q): Query<MarkerQuery>,
) -> ApiResult<Response> {
    let size = q.size.unwrap_or(TRACEAR_MAX_SIDE).clamp(256, TRACEAR_MARKER_MAX);
    let (id, image_name) = load_visible_item(&st, &user, &item_id).await?;
    let path = ensure_tracear_marker(&st, &id, &image_name, size)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("TraceAR marker 生成失败：{e}")))?;
    crate::routes::media::file_response(&path, &Default::default(), "private, max-age=86400").await
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    id: String,
    image_name: String,
}

/// 按 scan 可见性规则读取目标（必须是 ready、有图有视频、且对当前用户可见）。
async fn load_visible_item(
    st: &AppState,
    user: &AuthUser,
    item_id: &str,
) -> ApiResult<(String, String)> {
    let row: Option<ItemRow> = if user.is_admin() {
        sqlx::query_as(
            r#"SELECT i.id, i.image_name
               FROM items i
               WHERE i.id = ? AND i.deleted_at IS NULL AND i.status = 'ready'
                 AND i.image_name <> '' AND i.video_name IS NOT NULL AND i.video_name <> ''
                 AND i.owner_id = ?"#,
        )
        .bind(item_id)
        .bind(&user.id)
        .fetch_optional(&st.pool)
        .await
        .map_err(ApiError::from)?
    } else {
        sqlx::query_as(
            r#"SELECT i.id, i.image_name
               FROM items i
               WHERE i.id = ? AND i.deleted_at IS NULL AND i.status = 'ready'
                 AND i.image_name <> '' AND i.video_name IS NOT NULL AND i.video_name <> ''
                 AND (
                   i.owner_id = ?
                   OR (i.family_id IS NOT NULL AND i.family_id IN (
                         SELECT family_id FROM family_members WHERE user_id = ?
                   ))
                 )"#,
        )
        .bind(item_id)
        .bind(&user.id)
        .bind(&user.id)
        .fetch_optional(&st.pool)
        .await
        .map_err(ApiError::from)?
    };
    let row = row.ok_or_else(|| ApiError::NotFound("目标不存在".into()))?;
    Ok((row.id, row.image_name))
}

fn tracear_dir(st: &AppState) -> PathBuf {
    st.cfg.data_dir.join("derived").join("tracear")
}

fn cache_key(item_id: &str, image_name: &str, max_side: u32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(image_name.as_bytes());
    hasher.update(b"\0");
    hasher.update(max_side.to_le_bytes());
    hasher.update(b"\0");
    hasher.update(TRACEAR_MARKER_VERSION.as_bytes());
    let hex = hex::encode(hasher.finalize());
    let short = &hex[..12];
    format!("tracear-{item_id}-{short}-s{max_side}-{TRACEAR_MARKER_VERSION}.tracear")
}

pub(crate) async fn ensure_tracear_marker(
    st: &AppState,
    item_id: &str,
    image_name: &str,
    max_side: u32,
) -> anyhow::Result<PathBuf> {
    let dir = tracear_dir(st);
    std::fs::create_dir_all(&dir)?;
    let out = dir.join(cache_key(item_id, image_name, max_side));
    if out.exists() && std::fs::metadata(&out)?.len() > 16 {
        return Ok(out);
    }

    let src = st.cfg.media_dir().join(image_name);
    if !src.exists() {
        anyhow::bail!("原图不存在：{}", image_name);
    }

    // 并发 miss 时允许重复编译（代价小），但临时文件必须唯一，避免互踩。
    let tmp = out.with_file_name(format!(
        ".{}.{}.part",
        out.file_name().and_then(|s| s.to_str()).unwrap_or("tracear"),
        uuid::Uuid::new_v4()
    ));
    // 用显示方向尺寸编译：手机竖拍 JPEG 常是 5712x4284 + EXIF Orientation 6，
    // 直接按编码宽高编译会把 marker 做成横版，Web/安卓贴视频时被严重裁切。
    let probe = crate::transcode::probe_media(&src).await.unwrap_or_default();
    let (dw, dh) = match (probe.width, probe.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w as u32, h as u32),
        _ => (0, 0),
    };
    if dw == 0 || dh == 0 {
        anyhow::bail!("无法读取目标图尺寸：{}", image_name);
    }
    let bytes = match tokio::task::spawn_blocking(move || compile_tracear_marker(&src, max_side, dw, dh))
        .await?
    {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if let Err(e) = std::fs::write(&tmp, &bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp, &out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(out)
}

fn compile_tracear_marker(src: &Path, max_side: u32, w: u32, h: u32) -> anyhow::Result<Vec<u8>> {
    if w == 0 || h == 0 {
        anyhow::bail!("目标图尺寸无效");
    }
    let scale = (max_side as f32 / (w.max(h) as f32)).min(1.0);
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);

    // ffmpeg 解码并缩放到目标尺寸，输出 raw gray（1 byte/pixel）。
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.args(["-v", "error", "-i"])
        .arg(src)
        .args([
            "-vf",
            &format!("scale={nw}:{nh},format=gray"),
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-",
        ]);
    let out = cmd.output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("ffmpeg 解码失败：{err}");
    }
    let expected = (nw as usize) * (nh as usize);
    if out.stdout.len() != expected {
        anyhow::bail!(
            "ffmpeg 输出尺寸异常：got {} bytes, expected {} ({}x{})",
            out.stdout.len(),
            expected,
            nw,
            nh
        );
    }

    let img = tracear_core::image::GrayImage::from_vec(nw as usize, nh as usize, out.stdout);
    let marker = tracear_core::marker::compile_marker(
        &img,
        &tracear_core::marker::CompileConfig::default(),
    );
    Ok(marker.to_bytes())
}

