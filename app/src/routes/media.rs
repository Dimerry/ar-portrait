use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::AppState;

const CHUNK: usize = 64 * 1024;

#[derive(Deserialize)]
pub struct UploadQuery {
    /// 原始文件名，仅用于缺省扩展名与提示
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub struct ThumbQuery {
    /// 请求缩略图宽度（像素），缺省返回原文件
    pub w: Option<u32>,
}

/// ISO-BMFF 的 HEIF 品牌（HEIC/HEIF 序列）
const HEIF_BRANDS: [&[u8]; 7] = [
    b"heic", b"heix", b"hevc", b"heis", b"hevm", b"hevs", b"msf1",
];
/// ISO-BMFF 的视频品牌（MP4 / Motion Photo 内嵌视频）
const MP4_BRANDS: [&[u8]; 8] = [
    b"isom", b"iso2", b"iso4", b"iso5", b"iso6", b"mp41", b"mp42", b"avc1",
];

/// 文件头嗅探。只信内容，不信扩展名与 Content-Type。
///
/// ISO-BMFF 家族（HEIC/AVIF/MP4）的 major_brand 常常是 `mif1`/`isom`，
/// 真正决定是不是 HEIC 的往往在 compatible_brands 里，因此这里把两者都看一遍。
fn sniff(data: &[u8]) -> Option<(&'static str, &'static str)> {
    if data.len() < 12 {
        return None;
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("jpg", "image/jpeg"));
    }
    if data.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        return Some(("png", "image/png"));
    }
    if &data[0..4] == b"RIFF" && data.len() >= 12 && &data[8..12] == b"WEBP" {
        return Some(("webp", "image/webp"));
    }
    if data.starts_with(b"GIF8") {
        return Some(("gif", "image/gif"));
    }
    if &data[4..8] != b"ftyp" {
        return None;
    }

    // ftyp 结构：size(4) 'ftyp'(4) major_brand(4) minor_version(4) compatible_brands(4*n)
    let major = &data[8..12];
    let mut compat: Vec<&[u8]> = Vec::new();
    let mut off = 16;
    while off + 4 <= data.len().min(64) {
        compat.push(&data[off..off + 4]);
        off += 4;
    }

    let is_heif = HEIF_BRANDS.contains(&major)
        || matches!(major, b"mif1" | b"mif2")
        || compat.iter().any(|b| HEIF_BRANDS.contains(b));
    if is_heif {
        return Some(("heic", "image/heic"));
    }

    if MP4_BRANDS.contains(&major) || compat.iter().any(|b| MP4_BRANDS.contains(b)) {
        return Some(("mp4", "video/mp4"));
    }
    // QuickTime（.mov）：major_brand 是 "qt  "，items 侧本来就允许 mov
    if major == b"qt  " {
        return Some(("mov", "video/quicktime"));
    }
    None
}

/// 流式上传：边收边写临时文件 + 增量 sha256，完成后按文件头判定真实类型入库
pub async fn upload(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;

    let limit = st.cfg.max_upload_mb * 1024 * 1024;
    if let Some(len) = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
    {
        if len > limit {
            return Err(ApiError::TooLarge);
        }
    }

    let id = uuid::Uuid::new_v4().to_string();
    let part: PathBuf = st.cfg.tmp_dir().join(format!("{id}.part"));
    let mut file = tokio::fs::File::create(&part).await?;

    let mut hasher = Sha256::new();
    let mut size: u64 = 0;
    let mut stream = body.into_data_stream();

    while let Some(next) = stream.next().await {
        let chunk = match next {
            Ok(c) => c,
            Err(e) => {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(ApiError::BadRequest(format!("上传中断：{e}")));
            }
        };
        size += chunk.len() as u64;
        if size > limit {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(ApiError::TooLarge);
        }
        hasher.update(&chunk);
        if let Err(e) = file.write_all(&chunk).await {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e.into());
        }
    }
    if let Err(e) = file.flush().await {
        drop(file);
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e.into());
    }
    drop(file);

    if size < 64 {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(ApiError::BadRequest("文件内容不完整或为空".into()));
    }

    // 读 64 字节：ftyp 的 compatible_brands 在 major_brand 之后，16 字节不够判断 HEIC
    let mut head = vec![0u8; 64];
    let mut f = match tokio::fs::File::open(&part).await {
        Ok(f) => f,
        Err(e) => {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e.into());
        }
    };
    let n = match f.read(&mut head).await {
        Ok(n) => n,
        Err(e) => {
            drop(f);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e.into());
        }
    };
    drop(f);

    let Some((mut ext, mut mime)) = sniff(&head[..n]) else {
        let preview = &head[..n.min(16)];
        tracing::warn!(user = %user.username, size, head = %hex::encode(preview), "拒绝未知文件类型");
        let _ = tokio::fs::remove_file(&part).await;
        return Err(ApiError::BadRequest(
            "不支持的文件类型（仅支持 JPEG/PNG/WebP/GIF/MP4/HEIC）".into(),
        ));
    };

    // 动态照片：主图之外把内嵌视频抽出来，客户端就能直接得到「照片 + 叠加视频」
    let mut motion_video: Option<String> = None;
    let mut image_cut: Option<u64> = None;
    if ext == "heic" || ext == "jpg" {
        if let Some((vpath, vstart)) = extract_motion_video(&st.cfg.tmp_dir(), &part, size).await {
            let vname = format!("{id}.mp4");
            let vdest = st.cfg.media_dir().join(&vname);
            match tokio::fs::rename(&vpath, &vdest).await {
                Ok(()) => {
                    motion_video = Some(vname);
                    // JPEG 动态照片：视频字节是直接追加在 JPEG 后面的，落盘前切掉
                    if ext == "jpg" {
                        image_cut = Some(vstart);
                    }
                    tracing::info!(file = %vdest.display(), start = vstart, "动态照片抽轨成功");
                }
                Err(e) => {
                    let _ = tokio::fs::remove_file(&vpath).await;
                    tracing::warn!(error = %e, "动态照片视频落盘失败");
                }
            }
        }
    }

    // HEIC 入库即转 JPEG：浏览器（除 Safari）与缩略图链路都解不了 HEIC，
    // 原样存下来只会变成「传上去了但哪里都看不见」。
    let mut converted_from: Option<&str> = None;
    let mut stored = part.clone();
    if ext == "heic" {
        let jpg = st.cfg.tmp_dir().join(format!("{id}.converted.jpg"));
        if let Err(e) = heic_to_jpeg(&part, &jpg).await {
            let _ = tokio::fs::remove_file(&part).await;
            let _ = tokio::fs::remove_file(&jpg).await;
            tracing::warn!(user = %user.username, size, error = %e, "HEIC 转码失败");
            return Err(ApiError::BadRequest(format!("HEIC 解码失败：{e}")));
        }
        let _ = tokio::fs::remove_file(&part).await;
        stored = jpg;
        ext = "jpg";
        mime = "image/jpeg";
        converted_from = Some("heic");
    }

    if let Some(cut) = image_cut {
        if let Ok(f) = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&stored)
            .await
        {
            let _ = f.set_len(cut).await;
        }
    }

    let final_name = format!("{id}.{ext}");
    let dest = st.cfg.media_dir().join(&final_name);
    if let Err(e) = tokio::fs::rename(&stored, &dest).await {
        let _ = tokio::fs::remove_file(&stored).await;
        if let Some(v) = motion_video.as_deref() {
            let _ = tokio::fs::remove_file(st.cfg.media_dir().join(v)).await;
        }
        return Err(e.into());
    }

    // 上传归属：主图与动态照片抽出的视频都登记到当前用户名下。
    // 建条目/补挂视频时按这里校验，避免“知道文件名就能挂到自己条目下读原图”。
    if let Err(e) = record_upload(&st, &user.id, &final_name).await {
        let _ = tokio::fs::remove_file(&dest).await;
        if let Some(v) = motion_video.as_deref() {
            let _ = tokio::fs::remove_file(st.cfg.media_dir().join(v)).await;
        }
        return Err(e);
    }
    if let Some(v) = motion_video.as_deref() {
        if let Err(e) = record_upload(&st, &user.id, v).await {
            let _ = tokio::fs::remove_file(&dest).await;
            let _ = tokio::fs::remove_file(st.cfg.media_dir().join(v)).await;
            return Err(e);
        }
    }

    // 截断/转码之后实际落盘的字节数才是主图大小，不能用上传时的 size
    let stored_size = tokio::fs::metadata(&dest)
        .await
        .map(|m| m.len())
        .unwrap_or(size);

    let original = q.name.unwrap_or_default();
    tracing::info!(
        user = %user.username,
        file = %final_name,
        size,
        mime,
        converted_from = converted_from.unwrap_or("-"),
        original = %original,
        "media uploaded"
    );

    // 动态照片截断/HEIC 转码后，上传流的哈希已和落盘内容不一致；以最终文件为准。
    let sha256 = if converted_from.is_some() || image_cut.is_some() {
        sha256_file(&dest).await?
    } else {
        hex::encode(hasher.finalize())
    };

    Ok(Json(json!({
        "fileName": final_name,
        "url": format!("/f/{final_name}"),
        "sizeBytes": stored_size,
        "sha256": sha256,
        "mime": mime,
        "originalName": original,
        "convertedFrom": converted_from,
        "videoFileName": motion_video,
    })))
}

/// 重新计算落盘文件哈希；只在上传内容被截断/转码时调用。
async fn sha256_file(path: &Path) -> ApiResult<String> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 删除刚上传但建作品失败的孤儿文件；已被任何作品引用的文件拒绝删除。
pub async fn delete_upload(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let name = safe_name(&name).ok_or_else(|| ApiError::BadRequest("非法文件名".into()))?;
    ensure_owned_upload(&st, &user, name).await?;

    let used: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM items WHERE image_name=?1 OR video_name=?1 OR original_image_name=?1 \
     OR original_video_name=?1 LIMIT 1",
    )
    .bind(name)
    .fetch_optional(&st.pool)
    .await?;
    if used.is_some() {
        return Err(ApiError::BadRequest("文件已被作品引用，不能删除".into()));
    }
    let path = st.cfg.media_dir().join(name);
    match tokio::fs::remove_file(&path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    sqlx::query("DELETE FROM uploads WHERE file_name=?1")
        .bind(name)
        .execute(&st.pool)
        .await?;
    tracing::info!(user = %user.username, file = %name, "orphan upload removed");
    Ok(Json(json!({ "ok": true })))
}

/// 记录上传文件归属。`/api/v1/items` 建条目时只接受当前用户上传的文件，
/// 防止把他人作品的文件名（分享页/家庭页可见）挂到自己条目下绕过 `/f/` 鉴权。
pub(crate) async fn record_upload(st: &AppState, owner: &str, file_name: &str) -> ApiResult<()> {
    sqlx::query(
        "INSERT INTO uploads(file_name, owner_id, created_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(file_name) DO NOTHING",
    )
    .bind(file_name)
    .bind(owner)
    .bind(now())
    .execute(&st.pool)
    .await?;
    Ok(())
}

/// 校验某个文件名是否是当前用户上传的；管理员放行。
pub(crate) async fn ensure_owned_upload(
    st: &AppState,
    user: &AuthUser,
    file_name: &str,
) -> ApiResult<()> {
    if user.is_admin() {
        return Ok(());
    }
    let res = ensure_owned_upload_pool(&st.pool, &user.id, file_name).await;
    if res.is_err() {
        // 403 的响应体是统一的 forbidden；具体原因只写日志，避免把文件名回显给攻击者。
        tracing::warn!(user = %user.username, file = %file_name, "拒绝引用非本人上传的文件");
    }
    res
}

/// 与 AppState 解耦的版本，便于单测；调用方负责管理员放行。
async fn ensure_owned_upload_pool(
    pool: &sqlx::SqlitePool,
    user_id: &str,
    file_name: &str,
) -> ApiResult<()> {
    let owner: Option<String> =
        sqlx::query_scalar("SELECT owner_id FROM uploads WHERE file_name = ?1")
            .bind(file_name)
            .fetch_optional(pool)
            .await?;
    if owner.as_deref() == Some(user_id) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

pub(crate) fn safe_name(name: &str) -> Option<&str> {
    // 旧库迁移会保留原始文件名（中文、空格、括号很常见），不能再只收 ASCII；
    // 但仍要挡住路径穿越/控制字符：只允许单个文件名，不允许分隔符或 "."/".."。
    if name.is_empty() || name.len() > 255 || name == "." || name == ".." {
        return None;
    }
    if name
        .chars()
        .any(|c| c == '/' || c == '\\' || c == '\0' || c.is_control())
    {
        return None;
    }
    Some(name)
}

/// 动态照片抽出的视频固定与主图共用同一个上传 id，落盘名是 `<uuid>.mp4`。
///
/// 0.2.9 之前 / 没升级的客户端读完上传响应也不会把 `videoFileName` 传给
/// `POST /api/v1/items`，于是视频虽然已经抽出来，却成了没人引用的孤儿文件，
/// 作品看起来就只是「一张不会动的照片」。这里按同 stem 把视频找回来。
///
/// 只接受 UUID stem：服务端上传产物与内嵌视频都按 uuid 命名，普通“照片 + 视频”
/// 两次上传会拿到两个不同的 uuid，不会误配。
pub(crate) async fn sibling_motion_video(media_dir: &Path, image_name: &str) -> Option<String> {
    let stem = Path::new(safe_name(image_name)?).file_stem()?.to_str()?;
    if uuid::Uuid::parse_str(stem).is_err() {
        return None;
    }
    let candidate = format!("{stem}.mp4");
    safe_name(&candidate)?;
    let meta = tokio::fs::metadata(media_dir.join(&candidate)).await.ok()?;
    if !meta.is_file() || meta.len() < 1024 {
        return None;
    }
    Some(candidate)
}

fn mime_of(path: &Path) -> &'static str {
    // 迁移/手机文件名常见大写扩展名（IMG_1234.JPG），不能因此回落到 octet-stream。
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "heic" | "heif" => "image/heic",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

/// 取文件：校验会话 + 归属，支持单区间 Range（视频拖动进度必需）
pub async fn serve(
    State(st): State<AppState>,
    user: AuthUser,
    AxumPath(name): AxumPath<String>,
    Query(q): Query<ThumbQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let name = safe_name(&name).ok_or_else(|| ApiError::BadRequest("非法文件名".into()))?;

    if !user.is_admin() {
        // 本人作品，或作品已加入当前用户所在的家庭相册（家庭共享的媒体必须对成员可读）
        let allowed: Option<i64> = sqlx::query_scalar(
            r#"SELECT 1 FROM items
               WHERE (image_name = ?1 OR video_name = ?1)
                 AND (deleted_at IS NULL OR owner_id = ?2)
                 AND (owner_id = ?2
                      OR (family_id IS NOT NULL AND family_id IN
                          (SELECT family_id FROM family_members WHERE user_id = ?2)))
               LIMIT 1"#,
        )
        .bind(name)
        .bind(&user.id)
        .fetch_optional(&st.pool)
        .await?;
        if allowed.is_none() {
            return Err(ApiError::Forbidden);
        }
        // 软删除的条目仍允许条目拥有者预览（回收站需要）
    }

    // 缩略图：?w=480 走缓存目录，避免列表页拉原图
    if let Some(w) = q.w {
        if mime_of(Path::new(name)).starts_with("image/") {
            let thumb = crate::transcode::thumbnail(&st, name, w)
                .await
                .map_err(ApiError::Internal)?;
            return file_response(&thumb, &headers, "private, max-age=604800").await;
        }
    }

    let path = st.cfg.media_dir().join(name);
    file_response(&path, &headers, "private, max-age=31536000, immutable").await
}

/// 分享场景的公开读取：不做登录与归属校验，由调用方先验证 token 与文件名的对应关系
pub async fn serve_public(st: &AppState, name: &str, headers: &HeaderMap) -> ApiResult<Response> {
    let name = safe_name(name).ok_or_else(|| ApiError::BadRequest("非法文件名".into()))?;
    let path = st.cfg.media_dir().join(name);
    file_response(&path, headers, "private, max-age=600").await
}

/// 统一的文件响应：单区间 Range + 长缓存
pub(crate) async fn file_response(
    path: &Path,
    headers: &HeaderMap,
    cache: &'static str,
) -> ApiResult<Response> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|_| ApiError::NotFound("文件不存在".into()))?;
    let total = meta.len();
    let mime = mime_of(path);
    let has_range = headers.get(RANGE).is_some();

    // 空文件没有可满足的字节区间：无 Range 返回 200 空体，带 Range 返回 416；
    // 不能落进下面的通用分支拼出 `206 bytes 0-0/0`。
    if total == 0 {
        let mut resp = Response::new(Body::empty());
        let h = resp.headers_mut();
        h.insert(CONTENT_TYPE, HeaderValue::from_static(mime));
        h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        h.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
        h.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
        if has_range {
            h.insert(CONTENT_RANGE, HeaderValue::from_static("bytes */0"));
            *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
        }
        return Ok(resp.into_response());
    }

    let (start, end) = match headers.get(RANGE).and_then(|v| v.to_str().ok()) {
        Some(raw) => {
            let (s, e) = parse_range(raw, total)
                .ok_or_else(|| ApiError::BadRequest("Range 不合法".into()))?;
            (s, e)
        }
        None => (0, total.saturating_sub(1)),
    };

    let partial = start != 0 || end + 1 != total;
    let len = if total == 0 { 0 } else { end - start + 1 };

    let mut reader = tokio::fs::File::open(path).await?;
    if start > 0 {
        reader.seek(std::io::SeekFrom::Start(start)).await?;
    }
    let limited = tokio::io::AsyncReadExt::take(reader, len);
    let stream = ReaderStream::with_capacity(limited, CHUNK);
    let body = Body::from_stream(stream);

    let mut resp = Response::new(body);
    let h = resp.headers_mut();
    h.insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(CONTENT_LENGTH, HeaderValue::from(len));
    if partial {
        // start/end/total 都是整数拼出的 ASCII，不会触发 HeaderValue 的非法字符校验。
        h.insert(
            CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
                .expect("Content-Range 由整数拼出，必须是合法 header"),
        );
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    Ok(resp.into_response())
}

fn parse_range(raw: &str, total: u64) -> Option<(u64, u64)> {
    let rest = raw.trim().strip_prefix("bytes=")?;
    let (a, b) = rest.split_once('-')?;
    if a.is_empty() {
        // bytes=-N 末尾 N 字节
        let n: u64 = b.trim().parse().ok()?;
        if n == 0 || total == 0 {
            return None;
        }
        let start = total.saturating_sub(n);
        return Some((start, total - 1));
    }
    let start: u64 = a.trim().parse().ok()?;
    let end = if b.trim().is_empty() {
        total.saturating_sub(1)
    } else {
        b.trim().parse::<u64>().ok()?.min(total.saturating_sub(1))
    };
    if start > end || start >= total {
        return None;
    }
    Some((start, end))
}

/// 在字节里找「内嵌 MP4」的候选起点（box 起始位置，即 ftyp 前 4 字节）。
///
/// 动态照片（Android Motion Photo / Pixel HEIF）都是把一个完整 MP4 追加在文件尾部，
/// 从后往前找能最先命中，也最不容易被图片数据里的偶然字节干扰。
fn find_motion_candidates(buf: &[u8]) -> Vec<usize> {
    const MAX_HITS: usize = 4;
    let mut hits = Vec::new();
    if buf.len() < 12 {
        return hits;
    }
    let mut i = buf.len() - 8;
    loop {
        if &buf[i..i + 4] == b"ftyp" && i >= 4 {
            let brand = &buf[i + 4..i + 8];
            // 内嵌视频既可能是 MP4 品牌，也可能是 QuickTime（`qt  `）；
            // 例如部分相机/iPhone 生成的动态素材。只认 MP4 会漏掉后者。
            if MP4_BRANDS.contains(&brand) || brand == b"qt  " {
                hits.push(i - 4);
                if hits.len() >= MAX_HITS {
                    break;
                }
            }
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    hits
}

/// 用 ffprobe 确认切出来的字节确实是一个带视频流的容器
async fn has_video_stream(p: &Path) -> bool {
    let mut cmd = tokio::process::Command::new("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=codec_name",
        "-of",
        "csv=p=0",
    ])
    .arg(p)
    .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
        Ok(Ok(o)) => o.status.success() && !o.stdout.is_empty(),
        _ => false,
    }
}

/// 从文件尾部按 1 MiB 窗口倒序扫描内嵌 MP4 起点，避免把 64 MiB 整段读进内存。
/// 相邻窗口保留 8 字节重叠，`ftyp` 跨窗口也能命中。
fn scan_motion_candidates(src: &Path, size: u64) -> std::io::Result<Vec<u64>> {
    use std::io::{Read, Seek, SeekFrom};
    const SCAN_BYTES: u64 = 64 * 1024 * 1024;
    const WINDOW: usize = 1024 * 1024;
    const MAX_HITS: usize = 4;

    let scan_start = size.saturating_sub(SCAN_BYTES);
    let mut f = std::fs::File::open(src)?;
    let mut buf = vec![0u8; WINDOW];
    let mut hits: Vec<u64> = Vec::new();
    let mut pos = size;
    while pos > scan_start && hits.len() < MAX_HITS {
        let chunk_start = pos.saturating_sub(WINDOW as u64).max(scan_start);
        let len = (pos - chunk_start) as usize;
        f.seek(SeekFrom::Start(chunk_start))?;
        f.read_exact(&mut buf[..len])?;
        for cand in find_motion_candidates(&buf[..len]) {
            let abs = chunk_start + cand as u64;
            if !hits.contains(&abs) {
                hits.push(abs);
                if hits.len() >= MAX_HITS {
                    break;
                }
            }
        }
        if chunk_start <= scan_start {
            break;
        }
        pos = chunk_start + 8;
    }
    Ok(hits)
}

/// 从动态照片里抽出内嵌视频。返回 (临时 mp4 路径, 视频在源文件里的起始偏移)。
async fn extract_motion_video(tmp_dir: &Path, src: &Path, size: u64) -> Option<(PathBuf, u64)> {
    // 小于 512KB 的不可能是动态照片，直接跳过，省一次全文件扫描
    if size < 512 * 1024 {
        return None;
    }
    // 倒序扫描是 CPU 密集的同步循环，放到 blocking 线程，别占 tokio worker。
    let scan_src = src.to_path_buf();
    let candidates = match tokio::task::spawn_blocking(move || scan_motion_candidates(&scan_src, size))
        .await
    {
        Ok(Ok(v)) => v,
        _ => return None,
    };

    for start in candidates {
        let out = tmp_dir.join(format!("motion-{}.mp4", uuid::Uuid::new_v4()));
        let mut rf = tokio::fs::File::open(src).await.ok()?;
        if rf.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            continue;
        }
        let mut wf = match tokio::fs::File::create(&out).await {
            Ok(w) => w,
            Err(_) => continue,
        };
        if tokio::io::copy(&mut rf, &mut wf).await.is_err() {
            let _ = tokio::fs::remove_file(&out).await;
            continue;
        }
        drop(wf);
        if has_video_stream(&out).await {
            return Some((out, start));
        }
        let _ = tokio::fs::remove_file(&out).await;
    }
    None
}

/// HEIC/HEIF → JPEG。优先 libheif 的 `heif-convert`（保留全分辨率与 EXIF），
/// 容器里没有该工具时退回 ffmpeg。
async fn heic_to_jpeg(src: &Path, dst: &Path) -> anyhow::Result<()> {
    let tried_heif = tokio::process::Command::new("heif-convert")
        .arg("-q")
        .arg("92")
        .arg(src)
        .arg(dst)
        .kill_on_drop(true)
        .output()
        .await;
    match tried_heif {
        Ok(o) if o.status.success() && dst.exists() => return Ok(()),
        Ok(o) => tracing::warn!(
            stderr = %String::from_utf8_lossy(&o.stderr).trim(),
            "heif-convert 失败，改用 ffmpeg"
        ),
        Err(e) => tracing::warn!(error = %e, "heif-convert 不可用，改用 ffmpeg"),
    }
    let out = tokio::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(src)
        .args(["-frames:v", "1", "-q:v", "2"])
        .arg(dst)
        .kill_on_drop(true)
        .output()
        .await?;
    if out.status.success() && dst.exists() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!(if msg.is_empty() {
            "ffmpeg 未能输出 JPEG".to_string()
        } else {
            msg
        })
    }
}

#[cfg(test)]
mod tests {
    use super::sniff;

    fn ftyp(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&[0, 0, 0, 24]); // box size（内容不校验）
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(major);
        v.extend_from_slice(&[0, 0, 0, 0]); // minor_version
        for c in compat {
            v.extend_from_slice(*c);
        }
        v.extend_from_slice(&[0u8; 32]); // 凑够 64 字节，贴近真实读取
        v
    }

    #[test]
    fn detects_common_image_headers() {
        assert_eq!(
            sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0])
                .unwrap()
                .0,
            "jpg"
        );
        assert_eq!(
            sniff(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0])
                .unwrap()
                .0,
            "png"
        );
        assert_eq!(sniff(b"GIF89a..........................").unwrap().0, "gif");
    }

    #[test]
    fn detects_webp() {
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&[0, 0, 0, 0]);
        v.extend_from_slice(b"WEBP");
        v.extend_from_slice(&[0u8; 8]);
        assert_eq!(sniff(&v).unwrap().0, "webp");
    }

    #[test]
    fn heif_by_major_brand() {
        for brand in [b"heic", b"heix", b"mif1", b"msf1"] {
            let d = ftyp(brand, &[]);
            assert_eq!(
                sniff(&d).unwrap(),
                ("heic", "image/heic"),
                "major={:?}",
                brand
            );
        }
    }

    #[test]
    fn heif_by_compatible_brand() {
        // iPhone 常见：major=mif1，compat 里才出现 heic
        let d = ftyp(b"mif1", &[b"mif1", b"heic"]);
        assert_eq!(sniff(&d).unwrap(), ("heic", "image/heic"));
    }

    #[test]
    fn mp4_is_not_heic() {
        let d = ftyp(b"isom", &[b"isom", b"mp41"]);
        assert_eq!(sniff(&d).unwrap(), ("mp4", "video/mp4"));
        let d = ftyp(b"mp42", &[b"mp42", b"avc1"]);
        assert_eq!(sniff(&d).unwrap(), ("mp4", "video/mp4"));
    }

    #[test]
    fn finds_embedded_mp4_candidate() {
        let mut v = b"\xff\xd8\xff\xe0-jpeg-body-".to_vec();
        let start = v.len();
        v.extend_from_slice(&[0, 0, 0, 24]); // box size
        v.extend_from_slice(b"ftypisom");
        v.extend_from_slice(&[0u8; 64]);
        let hits = super::find_motion_candidates(&v);
        assert_eq!(hits.first().copied(), Some(start), "应从尾部优先命中");
    }

    #[test]
    fn no_candidate_for_plain_jpeg() {
        let v = b"\xff\xd8\xff\xe0"
            .iter()
            .copied()
            .chain(std::iter::repeat(0u8).take(4096))
            .collect::<Vec<u8>>();
        assert!(super::find_motion_candidates(&v).is_empty());
    }

    #[test]
    fn scan_motion_candidates_across_window_boundary() {
        let dir = std::env::temp_dir().join(format!(
            "arp-motion-scan-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tail.jpg");
        let size = 2 * 1024 * 1024 + 8192;
        let mut data = vec![0u8; size];
        // 让 ftyp 落在 1 MiB 窗口边界附近，验证相邻窗口的 8 字节重叠。
        let pos = 1024 * 1024 - 2;
        data[pos..pos + 4].copy_from_slice(b"ftyp");
        data[pos + 4..pos + 8].copy_from_slice(b"isom");
        std::fs::write(&path, &data).unwrap();
        let hits = super::scan_motion_candidates(&path, size as u64).unwrap();
        assert_eq!(hits.first().copied(), Some((pos - 4) as u64));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_quicktime_mov() {
        let d = ftyp(b"qt  ", &[b"qt  "]);
        assert_eq!(sniff(&d).unwrap(), ("mov", "video/quicktime"));
    }

    #[test]
    fn finds_embedded_quicktime_candidate() {
        let mut v = b"\xff\xd8\xff\xe0-jpeg-body-".to_vec();
        let start = v.len();
        v.extend_from_slice(&[0, 0, 0, 16]);
        v.extend_from_slice(b"ftypqt  ");
        v.extend_from_slice(&[0u8; 64]);
        let hits = super::find_motion_candidates(&v);
        assert_eq!(hits.first().copied(), Some(start));
    }

    #[tokio::test]
    async fn finds_sibling_motion_video_by_uuid_stem() {
        let dir = std::env::temp_dir().join(format!("arp-media-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let stem = uuid::Uuid::new_v4().to_string();
        tokio::fs::write(dir.join(format!("{stem}.jpg")), b"jpeg")
            .await
            .unwrap();
        tokio::fs::write(dir.join(format!("{stem}.mp4")), vec![0u8; 2048])
            .await
            .unwrap();

        assert_eq!(
            super::sibling_motion_video(&dir, &format!("{stem}.jpg")).await,
            Some(format!("{stem}.mp4"))
        );
        // 非 uuid stem 不参与「同 stem 视频」推断，避免把用户的两个独立上传误配。
        tokio::fs::write(dir.join("and_1a21d59dd1e_c0f7.jpg"), b"jpeg")
            .await
            .unwrap();
        tokio::fs::write(dir.join("and_1a21d59dd1e_c0f7.mp4"), vec![0u8; 2048])
            .await
            .unwrap();
        assert_eq!(
            super::sibling_motion_video(&dir, "and_1a21d59dd1e_c0f7.jpg").await,
            None
        );

        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    #[tokio::test]
    async fn ignores_tiny_sibling_video() {
        let dir = std::env::temp_dir().join(format!("arp-media-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let stem = uuid::Uuid::new_v4().to_string();
        tokio::fs::write(dir.join(format!("{stem}.jpg")), b"jpeg")
            .await
            .unwrap();
        tokio::fs::write(dir.join(format!("{stem}.mp4")), b"x")
            .await
            .unwrap();
        assert_eq!(
            super::sibling_motion_video(&dir, &format!("{stem}.jpg")).await,
            None
        );
        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    #[test]
    fn rejects_unknown() {
        assert!(sniff(b"not a media file at all, definitely not").is_none());
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[test]
    fn legacy_names_allow_unicode_but_not_paths() {
        assert_eq!(safe_name("全家福 (1).JPG"), Some("全家福 (1).JPG"));
        assert_eq!(safe_name("IMG_1234.JPG"), Some("IMG_1234.JPG"));
        assert!(safe_name("../etc/passwd").is_none());
        assert!(safe_name("a/b.jpg").is_none());
        assert!(safe_name("a\\b.jpg").is_none());
        assert!(safe_name("a\nb.jpg").is_none());
        assert!(safe_name(".").is_none());
        assert!(safe_name("..").is_none());
        assert!(safe_name(&"x".repeat(256)).is_none());
    }

    #[test]
    fn mime_is_case_insensitive() {
        use std::path::Path;
        assert_eq!(mime_of(Path::new("IMG_1234.JPG")), "image/jpeg");
        assert_eq!(mime_of(Path::new("clip.MOV")), "video/quicktime");
        assert_eq!(mime_of(Path::new("x.HEIC")), "image/heic");
    }

    #[tokio::test]
    async fn uploads_are_owner_scoped() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();

        for (id, name) in [("u1", "alice"), ("u2", "bob")] {
            sqlx::query(
                "INSERT INTO users(id, username, display_name, role, password_hash, created_at, updated_at) \
                 VALUES (?1, ?2, ?2, 'user', 'x', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            )
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO uploads(file_name, owner_id, created_at) \
             VALUES ('a.jpg', 'u1', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert!(ensure_owned_upload_pool(&pool, "u1", "a.jpg").await.is_ok());
        assert!(ensure_owned_upload_pool(&pool, "u2", "a.jpg")
            .await
            .is_err());
        assert!(ensure_owned_upload_pool(&pool, "u2", "b.jpg")
            .await
            .is_err());
    }
}
