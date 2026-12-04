//! APK 发布与升级检查
//!
//! 旧版 `/api/app/latest` 在方案里是强制升级入口，之前只有 fallback 的 410 指向它（死链），
//! 客户端更新流程实际拿不到版本信息。这里补齐最小闭环：
//! - `GET  /api/app/latest`            公开，返回最新激活版本 + 下载地址 + 最低支持版本
//! - `GET  /api/app/download/{name}`   公开，只放行 releases 表登记过的文件名
//! - `POST /api/v1/app/releases`       管理员登记新版本（文件需先放入 releases 目录）

use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::routes::media::{file_response, safe_name};
use crate::AppState;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishReq {
    pub version_code: i64,
    pub version_name: String,
    pub file_name: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub channel: Option<String>,
    /// 低于该 versionCode 的客户端强制升级
    #[serde(default)]
    pub min_supported_version_code: Option<i64>,
}

/// 旧 Node 端把版本信息写在 `releases/latest.json`，老客户端只认这个结构。
/// 表中没有激活版本时用它兜底，避免升级提示直接 404（老客户端就再也升不上来）。
async fn legacy_latest(st: &AppState) -> Option<Value> {
    let p = st.cfg.releases_dir().join("latest.json");
    let raw = tokio::fs::read_to_string(p).await.ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let file = v.get("file").and_then(|x| x.as_str())?.to_string();
    let code = v.get("versionCode").and_then(|x| x.as_i64())?;
    Some(json!({
        "versionCode": code,
        "versionName": v.get("versionName").and_then(|x| x.as_str()).unwrap_or(""),
        "sizeBytes": v.get("size").and_then(|x| x.as_i64()).unwrap_or(0),
        "sha256": v.get("sha256").and_then(|x| x.as_str()).unwrap_or(""),
        "notes": v.get("notes").and_then(|x| x.as_str()).unwrap_or(""),
        "publishedAt": v.get("publishedAt").and_then(|x| x.as_str()).unwrap_or(""),
        // 老客户端字段
        "file": file,
        "size": v.get("size").and_then(|x| x.as_i64()).unwrap_or(0),
        // 没有最低版本声明时按「不低于当前版本」处理，即不强制升级
        "minSupportedVersionCode": v.get("minSupportedVersionCode").and_then(|x| x.as_i64()).unwrap_or(0),
        // 相对路径：老客户端（≤1.0.26）会把 downloadUrl 直接拼在服务地址后面，
        // 给绝对地址会被拼成 http://host/https://... 这样的非法 URL
        "downloadUrl": format!("/api/app/download/{}", file),
        "downloadUrlAbsolute": format!("{}/api/app/download/{}", st.cfg.base_url(), file),
    }))
}

type LatestReleaseRow = (i64, String, String, i64, String, String, String, i64);

/// GET /api/app/latest —— 公开
pub async fn latest(State(st): State<AppState>) -> ApiResult<Json<Value>> {
    let row: Option<LatestReleaseRow> = sqlx::query_as(
        "SELECT version_code, version_name, file_name, size_bytes, sha256, notes, published_at,
                min_supported_version_code
         FROM releases WHERE active = 1 ORDER BY version_code DESC LIMIT 1",
    )
    .fetch_optional(&st.pool)
    .await?;

    let Some((code, name, file, size, sha, notes, published, min_code)) = row else {
        return match legacy_latest(&st).await {
            Some(v) => Ok(Json(v)),
            None => Err(ApiError::NotFound("暂无可用的客户端版本".into())),
        };
    };

    Ok(Json(json!({
        "versionCode": code,
        "versionName": name,
        "sizeBytes": size,
        "sha256": sha,
        "notes": notes,
        "publishedAt": published,
        "minSupportedVersionCode": min_code,
        // 相对路径，理由同上；同时给出绝对地址供需要直接分享链接的场景使用
        "downloadUrl": format!("/api/app/download/{}", file),
        "downloadUrlAbsolute": format!("{}/api/app/download/{}", st.cfg.base_url(), file),
        "file": file,
    })))
}

/// GET /api/app/download/{name} —— 公开，仅限 releases 表登记的文件
pub async fn download(
    State(st): State<AppState>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
) -> ApiResult<axum::response::Response> {
    let name = safe_name(&name).ok_or_else(|| ApiError::BadRequest("非法文件名".into()))?;
    let known: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM releases WHERE file_name = ?1 AND active = 1 LIMIT 1")
            .bind(name)
            .fetch_optional(&st.pool)
            .await?;
    if known.is_none() {
        // 兼容：表里还没登记，但 latest.json 指向的安装包可以直接下发
        let legacy = legacy_latest(&st).await.and_then(|v| {
            v.get("file")
                .and_then(|x| x.as_str())
                .map(|f| f.to_string())
        });
        if legacy.as_deref() != Some(name) {
            return Err(ApiError::NotFound("安装包不存在".into()));
        }
    }
    let path = st.cfg.releases_dir().join(name);
    file_response(&path, &headers, "public, max-age=86400").await
}

/// POST /api/v1/app/releases —— 管理员登记版本
pub async fn publish(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<PublishReq>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    if req.version_code <= 0 {
        return Err(ApiError::BadRequest("versionCode 必须为正整数".into()));
    }
    let file =
        safe_name(&req.file_name).ok_or_else(|| ApiError::BadRequest("fileName 不合法".into()))?;
    let path = st.cfg.releases_dir().join(file);
    let meta = tokio::fs::metadata(&path).await.map_err(|_| {
        ApiError::BadRequest(format!("安装包未找到：{file}（请先放入 releases 目录）"))
    })?;
    let read_path = path.clone();
    let sha = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let bytes = std::fs::read(&read_path)?;
        Ok(auth::sha256_hex(&bytes))
    })
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("读取安装包失败：{e}")))??;

    let channel = req
        .channel
        .as_deref()
        .unwrap_or("stable")
        .trim()
        .to_ascii_lowercase();
    let id = uuid::Uuid::new_v4().to_string();
    let ts = now();
    let min_code = req
        .min_supported_version_code
        .unwrap_or(req.version_code)
        .max(0);

    sqlx::query(
        "INSERT INTO releases (id,version_code,version_name,file_name,size_bytes,sha256,notes,channel,active,published_at,min_supported_version_code)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,1,?9,?10)
         ON CONFLICT(version_code) DO UPDATE SET version_name=?3, file_name=?4, size_bytes=?5,
             sha256=?6, notes=?7, channel=?8, active=1, published_at=?9, min_supported_version_code=?10",
    )
    .bind(&id)
    .bind(req.version_code)
    .bind(req.version_name.trim())
    .bind(file)
    .bind(meta.len() as i64)
    .bind(&sha)
    .bind(&req.notes)
    .bind(&channel)
    .bind(&ts)
    .bind(min_code)
    .execute(&st.pool)
    .await?;

    Ok(Json(json!({
        "ok": true,
        "versionCode": req.version_code,
        "versionName": req.version_name,
        "file": file,
        "sizeBytes": meta.len(),
        "sha256": sha,
        "minSupportedVersionCode": min_code,
    })))
}
