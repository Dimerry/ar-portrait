//! 邀请注册：管理员生成限时链接，被邀请人打开后注册普通账号
//!
//! - 链接 3 天有效、只能使用一次；明文 token 只在创建响应里出现一次
//! - 数据库只存 token 的 sha256 + 末 6 位提示，泄露库也拿不到可注册的链接
//! - 公开接口 `GET /api/v1/invite/{token}` 与 `POST /api/v1/invite/{token}/register`
//! - 注册成功直接建立会话（自动登录），前端无需再跳登录页

use axum::extract::{Path, State};
use axum::http::header::{SET_COOKIE, USER_AGENT};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::routes::users::valid_username;
use crate::AppState;

/// 邀请链接有效期：3 天
const INVITE_HOURS: i64 = 72;

fn plus_hours(h: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::hours(h))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn is_hex_token(token: &str) -> bool {
    token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit())
}

fn require_admin(user: &AuthUser) -> ApiResult<()> {
    if user.is_admin() {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteCreated {
    pub id: String,
    pub token: String,
    pub url: String,
    pub expires_at: String,
}

/// 系统页列表：管理员区分「待使用 / 已使用 / 已过期」
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteRow {
    pub id: String,
    pub hint: String,
    pub created_at: String,
    pub expires_at: String,
    /// active | used | expired
    pub status: String,
    pub used_by_username: String,
    pub used_at: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteInfo {
    /// active | used | expired
    pub status: String,
    pub expires_at: String,
    pub message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterReq {
    pub username: String,
    pub password: String,
    pub display_name: Option<String>,
}

/// 生成邀请链接（仅管理员）
pub async fn create(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<InviteCreated>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;

    let token = auth::random_token();
    let token_hash = auth::sha256_hex(token.as_bytes());
    let hint = token[token.len() - 6..].to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let expires_at = plus_hours(INVITE_HOURS);
    let created_at = now();

    sqlx::query(
        "INSERT INTO invite_links (id,token_hash,token_hint,created_by,expires_at,created_at)
         VALUES (?1,?2,?3,?4,?5,?6)",
    )
    .bind(&id)
    .bind(&token_hash)
    .bind(&hint)
    .bind(&user.id)
    .bind(&expires_at)
    .bind(&created_at)
    .execute(&st.pool)
    .await?;

    tracing::info!(by = %user.username, invite = %id, "invite link created");
    crate::routes::auth::audit(
        &st,
        Some(&user.id),
        Some(&user.username),
        "invite.create",
        "",
    )
    .await;

    let url = format!("{}/?invite={}", st.cfg.base_url(), token);
    Ok(Json(InviteCreated {
        id,
        token,
        url,
        expires_at,
    }))
}

/// 邀请链接列表（仅管理员）
pub async fn list(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Vec<InviteRow>>> {
    require_admin(&user)?;
    type InviteListRow = (
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<InviteListRow> = sqlx::query_as(
        "SELECT id, token_hint, created_at, expires_at, used_username, used_at
             FROM invite_links ORDER BY created_at DESC",
    )
    .fetch_all(&st.pool)
    .await?;

    let now_s = now();
    let out = rows
        .into_iter()
        .map(
            |(id, hint, created_at, expires_at, used_by_username, used_at)| {
                let status = if used_at.is_some() {
                    "used"
                } else if expires_at.as_str() < now_s.as_str() {
                    "expired"
                } else {
                    "active"
                };
                InviteRow {
                    id,
                    hint,
                    created_at,
                    expires_at,
                    status: status.into(),
                    used_by_username: used_by_username.unwrap_or_default(),
                    used_at,
                }
            },
        )
        .collect();
    Ok(Json(out))
}

/// 删除邀请链接：立即失效，已注册的账号不受影响
pub async fn remove(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;

    let affected = sqlx::query("DELETE FROM invite_links WHERE id=?1")
        .bind(&id)
        .execute(&st.pool)
        .await?
        .rows_affected();
    if affected == 0 {
        return Err(ApiError::NotFound("邀请链接不存在".into()));
    }
    tracing::info!(by = %user.username, invite = %id, "invite link deleted");
    crate::routes::auth::audit(
        &st,
        Some(&user.id),
        Some(&user.username),
        "invite.delete",
        "",
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

/// 公开查询邀请状态（注册页打开时校验）
pub async fn info(
    State(st): State<AppState>,
    Path(token): Path<String>,
) -> ApiResult<Json<InviteInfo>> {
    if !is_hex_token(&token) {
        return Err(ApiError::NotFound("邀请链接无效".into()));
    }
    let hash = auth::sha256_hex(token.as_bytes());
    let row: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT expires_at, used_at FROM invite_links WHERE token_hash=?1")
            .bind(&hash)
            .fetch_optional(&st.pool)
            .await?;
    let Some((expires_at, used_at)) = row else {
        return Err(ApiError::NotFound("邀请链接无效或已被删除".into()));
    };

    let used = used_at.is_some();
    let expired = expires_at.as_str() < now().as_str();
    // 公开响应不回传注册用户名：只有管理员在系统页的列表里能看到是谁注册的。
    let (status, message) = if used {
        ("used", "该邀请链接已被使用".to_string())
    } else if expired {
        (
            "expired",
            "邀请链接已过期，请联系管理员重新生成".to_string(),
        )
    } else {
        ("active", "邀请链接有效，注册后自动登录".to_string())
    };

    Ok(Json(InviteInfo {
        status: status.into(),
        expires_at,
        message,
    }))
}

/// 公开注册：校验链接 → 建普通账号 → 核销链接 → 自动登录
pub async fn register(
    State(st): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    Json(body): Json<RegisterReq>,
) -> ApiResult<Response> {
    if !is_hex_token(&token) {
        return Err(ApiError::NotFound("邀请链接无效".into()));
    }
    let username = body.username.trim().to_string();
    if !valid_username(&username) {
        return Err(ApiError::BadRequest(
            "用户名需 2-32 位，仅限字母、数字、下划线、点、短横线".into(),
        ));
    }
    let password = body.password;
    if password.chars().count() < 8 {
        return Err(ApiError::BadRequest("密码至少 8 位".into()));
    }
    if password.chars().count() > 200 {
        return Err(ApiError::BadRequest("密码过长".into()));
    }
    let display = body
        .display_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| username.clone());
    if display.chars().count() > 64 {
        return Err(ApiError::BadRequest("显示名最多 64 个字符".into()));
    }

    let hash = auth::sha256_hex(token.as_bytes());
    let row: Option<(String, String, Option<String>)> =
        sqlx::query_as("SELECT id, expires_at, used_by FROM invite_links WHERE token_hash=?1")
            .bind(&hash)
            .fetch_optional(&st.pool)
            .await?;
    let Some((invite_id, expires_at, used_by)) = row else {
        return Err(ApiError::NotFound("邀请链接无效或已被删除".into()));
    };
    if used_by.is_some() {
        return Err(ApiError::Conflict("该邀请链接已被使用".into()));
    }
    if expires_at.as_str() < now().as_str() {
        return Err(ApiError::BadRequest(
            "邀请链接已过期，请联系管理员重新生成".into(),
        ));
    }

    let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM users WHERE username=?1")
        .bind(&username)
        .fetch_optional(&st.pool)
        .await?;
    if exists.is_some() {
        return Err(ApiError::Conflict("用户名已存在".into()));
    }

    let user_id = uuid::Uuid::new_v4().to_string();
    let password_hash = tokio::task::spawn_blocking(move || auth::hash_password(&password))
        .await
        .map_err(|e| ApiError::Internal(e.into()))??;
    let ts = now();
    let mut tx = st.pool.begin().await?;

    if let Err(e) = sqlx::query(
        "INSERT INTO users (id,username,display_name,role,password_hash,password_algo,salt,disabled,created_at,updated_at)
         VALUES (?1,?2,?3,'user',?4,'argon2id',NULL,0,?5,?5)",
    )
    .bind(&user_id)
    .bind(&username)
    .bind(&display)
    .bind(&password_hash)
    .bind(&ts)
    .execute(&mut *tx)
    .await
    {
        if matches!(&e, sqlx::Error::Database(db) if db.is_unique_violation()) {
            tx.rollback().await.ok();
            return Err(ApiError::Conflict("用户名已存在".into()));
        }
        return Err(e.into());
    }

    // 条件更新保证并发下同一链接只能核销一次；抢输的一方回滚，账号不会留下。
    let claimed = sqlx::query(
        "UPDATE invite_links SET used_by=?2, used_username=?3, used_at=?4
         WHERE id=?1 AND used_by IS NULL",
    )
    .bind(&invite_id)
    .bind(&user_id)
    .bind(&username)
    .bind(&ts)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if claimed == 0 {
        tx.rollback().await.ok();
        return Err(ApiError::Conflict("该邀请链接已被使用".into()));
    }

    // 注册即登录：与 /auth/login 相同的会话结构，前端拿到 csrfToken 后直接进工作台。
    let session_id = uuid::Uuid::new_v4().to_string();
    let session_token = auth::random_token();
    let csrf = auth::random_token();
    let expires = (chrono::Utc::now() + chrono::Duration::days(st.cfg.session_days))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    sqlx::query(
        "INSERT INTO sessions (id, user_id, token_hash, csrf_token, ip, user_agent, expires_at, last_seen_at, created_at)
         VALUES (?1,?2,?3,?4,NULL,?5,?6,?7,?7)",
    )
    .bind(&session_id)
    .bind(&user_id)
    .bind(auth::sha256_hex(session_token.as_bytes()))
    .bind(&csrf)
    .bind(headers.get(USER_AGENT).and_then(|v| v.to_str().ok()))
    .bind(&expires)
    .bind(&ts)
    .execute(&mut *tx)
    .await?;

    sqlx::query("UPDATE users SET last_login_at=?2, updated_at=?2 WHERE id=?1")
        .bind(&user_id)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    tracing::info!(username = %username, invite = %invite_id, "user registered via invite");
    crate::routes::auth::audit(&st, Some(&user_id), Some(&username), "auth.register", "").await;

    let cookie = auth::session_cookie(
        &session_token,
        st.cfg.session_days,
        auth::request_is_https(&st.cfg, &headers),
    );
    let body = json!({
        "user": { "id": user_id, "username": username, "displayName": display, "role": "user" },
        "csrfToken": csrf,
        "expiresAt": expires,
    });
    Ok((StatusCode::OK, [(SET_COOKIE, cookie)], Json(body)).into_response())
}
