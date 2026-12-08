//! 分享链接：只读、可过期、可限次
//!
//! `token_hash` 是唯一查找键；另外保存一份明文 `token`，让链接创建者/管理员可以在
//! 「分享链接管理」里再次查看和复制（旧链接升级前创建，明文列为 NULL，只能删除）。

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::routes::media::serve_public;
use crate::AppState;

#[derive(Deserialize)]
pub struct CreateShare {
    /// 有效期（小时），默认 168（7 天），上限 30 天
    pub expires_in_hours: Option<i64>,
    /// 最多访问次数，0 表示不限
    pub max_uses: Option<i64>,
}

/// 现在 + n 小时的 RFC3339 UTC 时间（秒精度）
fn plus_hours(h: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::hours(h))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub async fn create(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(item_id): Path<String>,
    Json(body): Json<CreateShare>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;

    let item: Option<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT owner_id, video_name, title FROM items WHERE id=?1 AND deleted_at IS NULL",
    )
    .bind(&item_id)
    .fetch_optional(&st.pool)
    .await?;
    let Some((owner, video, title)) = item else {
        return Err(ApiError::NotFound("记录不存在".into()));
    };
    if owner != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }

    let hours = body.expires_in_hours.unwrap_or(168).clamp(1, 720);
    let max_uses = body.max_uses.unwrap_or(0).clamp(0, 100_000);

    let token = auth::random_token();
    let token_hash = auth::sha256_hex(token.as_bytes());
    let id = uuid::Uuid::new_v4().to_string();
    let expires_at = plus_hours(hours);

    sqlx::query(
        "INSERT INTO share_links (id,token,token_hash,item_id,created_by,expires_at,max_uses,uses,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,0,?8)",
    )
    .bind(&id)
    .bind(&token)
    .bind(&token_hash)
    .bind(&item_id)
    .bind(&user.id)
    .bind(&expires_at)
    .bind(max_uses)
    .bind(now())
    .execute(&st.pool)
    .await?;

    let url = format!("{}/s/{}", st.cfg.base_url(), token);
    Ok(Json(json!({
        "id": id,
        "token": token,
        "url": url,
        "title": title,
        "hasVideo": video.is_some(),
        "expiresAt": expires_at,
        "maxUses": max_uses,
        "uses": 0
    })))
}

pub async fn list(
    State(st): State<AppState>,
    user: AuthUser,
    Path(item_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let owner: Option<String> = sqlx::query_scalar("SELECT owner_id FROM items WHERE id=?1")
        .bind(&item_id)
        .fetch_optional(&st.pool)
        .await?;
    let Some(owner) = owner else {
        return Err(ApiError::NotFound("记录不存在".into()));
    };
    if owner != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let rows: Vec<(String, String, i64, i64, String)> = sqlx::query_as(
        "SELECT id, expires_at, max_uses, uses, created_at FROM share_links WHERE item_id=?1 ORDER BY created_at DESC",
    )
    .bind(&item_id)
    .fetch_all(&st.pool)
    .await?;
    let now_s = now();
    let out: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(id, expires_at, max_uses, uses, created_at)| {
            json!({
                "id": id,
                "expiresAt": expires_at,
                "maxUses": max_uses,
                "uses": uses,
                "createdAt": created_at,
                "expired": expires_at.as_str() < now_s.as_str() || (max_uses > 0 && uses >= max_uses),
            })
        })
        .collect();
    Ok(Json(json!({ "shares": out })))
}

/// 相册「分享链接管理」：列出当前用户创建的全部链接（管理员看全部）。
/// 旧链接没有明文 token，`url` 为空，前端提示不可再次显示、只能删除。
pub async fn list_all(
    State(st): State<AppState>,
    user: AuthUser,
) -> ApiResult<Json<serde_json::Value>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        item_id: String,
        title: String,
        image_name: String,
        video_name: Option<String>,
        token: Option<String>,
        expires_at: String,
        max_uses: i64,
        uses: i64,
        created_at: String,
        item_deleted: i64,
    }

    let sql = "SELECT s.id, s.item_id, COALESCE(i.title,'') AS title, \
                      COALESCE(i.image_name,'') AS image_name, i.video_name, s.token, \
                      s.expires_at, s.max_uses, s.uses, s.created_at, \
                      CASE WHEN i.id IS NULL OR i.deleted_at IS NOT NULL THEN 1 ELSE 0 END AS item_deleted \
               FROM share_links s LEFT JOIN items i ON i.id = s.item_id \
               WHERE (?1 = 1 OR s.created_by = ?2) \
               ORDER BY s.created_at DESC LIMIT 500";
    let rows: Vec<Row> = sqlx::query_as(sql)
        .bind(if user.is_admin() { 1 } else { 0 })
        .bind(&user.id)
        .fetch_all(&st.pool)
        .await?;
    let total: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM share_links s WHERE (?1 = 1 OR s.created_by = ?2)")
            .bind(if user.is_admin() { 1 } else { 0 })
            .bind(&user.id)
            .fetch_one(&st.pool)
            .await?;

    let now_s = now();
    let base = st.cfg.base_url();
    let out: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| {
            let token = r.token.filter(|t| !t.is_empty());
            let expired =
                r.expires_at.as_str() < now_s.as_str() || (r.max_uses > 0 && r.uses >= r.max_uses);
            json!({
                "id": r.id,
                "itemId": r.item_id,
                "title": r.title,
                "imageName": r.image_name,
                "hasVideo": r.video_name.is_some(),
                "url": token.as_ref().map(|t| format!("{base}/s/{t}")),
                "expiresAt": r.expires_at,
                "maxUses": r.max_uses,
                "uses": r.uses,
                "createdAt": r.created_at,
                "expired": expired,
                "itemDeleted": r.item_deleted != 0,
            })
        })
        .collect();
    Ok(Json(json!({ "shares": out, "total": total })))
}

pub async fn revoke(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(share_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT s.created_by, s.item_id FROM share_links s WHERE s.id=?1")
            .bind(&share_id)
            .fetch_optional(&st.pool)
            .await?;
    let Some((created_by, _item)) = row else {
        return Err(ApiError::NotFound("分享不存在".into()));
    };
    if created_by != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    sqlx::query("DELETE FROM share_links WHERE id=?1")
        .bind(&share_id)
        .execute(&st.pool)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

struct ShareRow {
    id: String,
    item_id: String,
    expires_at: String,
    max_uses: i64,
    uses: i64,
}

async fn resolve(st: &AppState, token: &str) -> ApiResult<ShareRow> {
    if token.len() < 32 || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::NotFound("分享链接无效".into()));
    }
    let hash = auth::sha256_hex(token.as_bytes());
    let row: Option<(String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT id, item_id, expires_at, max_uses, uses FROM share_links WHERE token_hash=?1",
    )
    .bind(&hash)
    .fetch_optional(&st.pool)
    .await?;
    let Some((id, item_id, expires_at, max_uses, uses)) = row else {
        return Err(ApiError::NotFound("分享链接无效或已被撤销".into()));
    };
    if expires_at.as_str() < now().as_str() {
        return Err(ApiError::NotFound("分享链接已过期".into()));
    }
    // 次数上限在 public_meta 里原子扣减；这里只做 token/过期校验，
    // 否则页面 meta 先 +1 会把同页的图片/视频请求一起拒掉。
    Ok(ShareRow {
        id,
        item_id,
        expires_at,
        max_uses,
        uses,
    })
}

/// 分享页打开成功后发一枚 HttpOnly cookie，文件请求必须带它才能取。
/// cookie 值用 share_links.id（随机 UUID，不在 URL/页面响应中出现），不是 token 的
/// 可推导哈希：只有真正打开过分享页的人才能拿到；只拿文件直链无法伪造。
pub(crate) fn grant_name(token: &str) -> String {
    let hash = auth::sha256_hex(token.as_bytes());
    format!("ar_share_{}", &hash[..16])
}

pub(crate) fn require_grant(headers: &HeaderMap, token: &str, share_id: &str) -> ApiResult<()> {
    let name = grant_name(token);
    let got = headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.split(';')
                .filter_map(|kv| kv.split_once('='))
                .find(|(k, _)| k.trim() == name)
                .map(|(_, v)| v.trim())
        });
    if got != Some(share_id) {
        return Err(ApiError::NotFound("请先打开分享页".into()));
    }
    Ok(())
}

/// 分享文件路由用：解析 token 后按 share.id 校验页面 cookie，返回 item_id。
/// 分享页数据：公开只读，不暴露 owner、备注等隐私字段
pub async fn public_meta(
    State(st): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let share = resolve(&st, &token).await?;
    type SharePublicRow = (
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    );
    let row: Option<SharePublicRow> = sqlx::query_as(
        "SELECT title, image_name, video_name, width, height, duration_ms FROM items WHERE id=?1 AND deleted_at IS NULL",
    )
        .bind(&share.item_id)
        .fetch_optional(&st.pool)
        .await?;
    let Some((title, image, video, width, height, duration)) = row else {
        return Err(ApiError::NotFound("内容已被删除".into()));
    };

    // 原子扣减：并发打开同一链接也不会超过 max_uses；0 表示不限。
    // 已有本分享的 grant cookie（刷新/回退）或浏览器预取时不重复计数；
    // 预取也不下发 cookie，避免真正的打开反而被当成已访问。
    let already_granted = require_grant(&headers, &token, &share.id).is_ok();
    let prefetch = headers
        .get("sec-purpose")
        .or_else(|| headers.get("purpose"))
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            let v = v.to_ascii_lowercase();
            v.contains("prefetch") || v.contains("preview")
        })
        .unwrap_or(false);
    let consume = !already_granted && !prefetch;
    if consume {
        let affected = sqlx::query(
            "UPDATE share_links SET uses=uses+1 WHERE token_hash=?1 \
             AND (max_uses=0 OR uses<max_uses)",
        )
        .bind(auth::sha256_hex(token.as_bytes()))
        .execute(&st.pool)
        .await?
        .rows_affected();
        if affected == 0 {
            return Err(ApiError::NotFound("分享链接已达访问次数上限".into()));
        }
    }

    let name = grant_name(&token);
    let value = share.id.as_str();
    let secure = if auth::request_is_https(&st.cfg, &headers) {
        "; Secure"
    } else {
        ""
    };
    // 只给分享页本身发这枚 cookie；文件路由用 require_grant 校验。
    let cookie = format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age=604800{secure}");
    let mut resp = Json(json!({
        "title": title,
        "imageUrl": format!("/p/{token}/{image}"),
        "videoUrl": video.as_ref().map(|v| format!("/p/{token}/{v}")),
        "markerUrl": format!("/api/public/shares/{token}/marker"),
        "width": width,
        "height": height,
        "durationMs": duration,
        "expiresAt": share.expires_at,
        "maxUses": share.max_uses,
        "uses": share.uses + i64::from(consume),
    }))
    .into_response();
    if consume || already_granted {
        resp.headers_mut().insert(
            axum::http::header::SET_COOKIE,
            HeaderValue::from_str(&cookie)
                .map_err(|e| ApiError::Internal(anyhow::anyhow!("share cookie: {e}")))?,
        );
    }
    Ok(resp)
}

pub async fn public_file(
    State(st): State<AppState>,
    Path((token, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    // 次数按“打开分享页”计；这里校验页面发的 grant cookie，避免只拿文件直链绕过 max_uses。
    let share = resolve(&st, &token).await?;
    require_grant(&headers, &token, &share.id)?;
    let allowed: Option<i64> = sqlx::query_scalar(
        // 回收站里的作品不能再通过历史分享链接下载（否则「删除」等于没删）
        "SELECT 1 FROM items WHERE id=?1 AND deleted_at IS NULL \
         AND (image_name=?2 OR video_name=?2) LIMIT 1",
    )
    .bind(&share.item_id)
    .bind(&name)
    .fetch_optional(&st.pool)
    .await?;
    if allowed.is_none() {
        return Err(ApiError::NotFound("文件不存在".into()));
    }
    serve_public(&st, &name, &headers).await
}

/// 分享页「扫一扫」用的预编译 marker。校验与分享文件相同：
/// token 有效 + 页面 grant cookie，且作品未删除。
pub async fn public_marker(
    State(st): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let share = resolve(&st, &token).await?;
    require_grant(&headers, &token, &share.id)?;
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT id, image_name FROM items \
         WHERE id=?1 AND deleted_at IS NULL AND image_name <> '' LIMIT 1",
    )
    .bind(&share.item_id)
    .fetch_optional(&st.pool)
    .await?;
    let Some((id, image_name)) = row else {
        return Err(ApiError::NotFound("内容已被删除".into()));
    };
    let path = crate::routes::scan::ensure_tracear_marker(
        &st,
        &id,
        &image_name,
        crate::routes::scan::TRACEAR_MAX_SIDE,
    )
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("TraceAR marker 生成失败：{e}")))?;
    crate::routes::media::file_response(&path, &headers, "private, max-age=86400").await
}

/// 分享页 HTML（纯静态壳，数据走 /api/public/shares/{token}）
pub async fn page() -> Response {
    let mut resp = Html(include_str!("../../static/share.html")).into_response();
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    resp
}

#[cfg(test)]
mod tests {
    use super::{grant_name, require_grant};
    use axum::http::{HeaderMap, HeaderValue};

    fn with_cookie(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::COOKIE,
            HeaderValue::from_str(value).unwrap(),
        );
        h
    }

    #[test]
    fn file_access_requires_page_grant_cookie() {
        let token = "a".repeat(64);
        let share_id = "11111111-1111-4111-8111-111111111111";
        let name = grant_name(&token);
        assert!(require_grant(&HeaderMap::new(), &token, share_id).is_err());
        assert!(require_grant(
            &with_cookie(&format!("{name}={share_id}")),
            &token,
            share_id
        )
        .is_ok());
        assert!(require_grant(&with_cookie(&format!("{name}=wrong")), &token, share_id).is_err());
        assert!(require_grant(&with_cookie("ar_sid=other"), &token, share_id).is_err());
    }
}
