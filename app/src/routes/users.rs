//! 用户管理（仅 admin）：列表 / 新建 / 改名 / 改角色 / 禁用 / 重置密码
//!
//! 家庭相册要能加成员，前提是系统里已有账号，因此这里提供最小可用的账号管理。

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::AppState;

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub disabled: i64,
    pub last_login_at: Option<String>,
    pub created_at: String,
    /// 名下作品数（列表用于判断删除风险）
    pub items: i64,
    /// 作为所有者/成员参与的家庭数
    pub families: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUser {
    pub username: String,
    pub password: String,
    pub display_name: Option<String>,
    pub role: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchUser {
    /// 改登录名（唯一，且必须符合与新建相同的规则）
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub role: Option<String>,
    pub disabled: Option<bool>,
    pub password: Option<String>,
}

fn require_admin(user: &AuthUser) -> ApiResult<()> {
    if user.is_admin() {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

pub(crate) fn valid_username(name: &str) -> bool {
    let n = name.trim();
    (2..=32).contains(&n.chars().count())
        && n.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.')
}

pub async fn list(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Vec<User>>> {
    // 管理员看全部成员；普通成员只能看到自己。前端「用户 → 成员列表」
    // 因此对成员只展示一行，不泄露其它账号。
    let rows: Vec<User> = if user.is_admin() {
        sqlx::query_as(
            "SELECT u.id, u.username, u.display_name, u.role, u.disabled, u.last_login_at, u.created_at,
                    (SELECT COUNT(*) FROM items i WHERE i.owner_id = u.id) AS items,
                    (SELECT COUNT(*) FROM families f WHERE f.owner_id = u.id) AS families
             FROM users u ORDER BY u.created_at",
        )
        .fetch_all(&st.pool)
        .await?
    } else {
        sqlx::query_as(
            "SELECT u.id, u.username, u.display_name, u.role, u.disabled, u.last_login_at, u.created_at,
                    (SELECT COUNT(*) FROM items i WHERE i.owner_id = u.id) AS items,
                    (SELECT COUNT(*) FROM families f WHERE f.owner_id = u.id) AS families
             FROM users u WHERE u.id=?1",
        )
        .bind(&user.id)
        .fetch_all(&st.pool)
        .await?
    };
    Ok(Json(rows))
}

pub async fn create(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(body): Json<CreateUser>,
) -> ApiResult<Json<User>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;

    let username = body.username.trim().to_string();
    if !valid_username(&username) {
        return Err(ApiError::BadRequest(
            "用户名需 2-32 位，仅限字母、数字、下划线、点、短横线".into(),
        ));
    }
    if body.password.chars().count() < 8 {
        return Err(ApiError::BadRequest("密码至少 8 位".into()));
    }
    let role = match body.role.as_deref() {
        None | Some("user") => "user",
        Some("admin") => "admin",
        Some(_) => return Err(ApiError::BadRequest("角色只能是 user 或 admin".into())),
    };

    let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM users WHERE username=?1")
        .bind(&username)
        .fetch_optional(&st.pool)
        .await?;
    if exists.is_some() {
        return Err(ApiError::BadRequest("用户名已存在".into()));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let password = body.password.clone();
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&password))
        .await
        .map_err(|e| ApiError::Internal(e.into()))??;
    let display = body
        .display_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| username.clone());
    let ts = now();

    sqlx::query(
        "INSERT INTO users (id,username,display_name,role,password_hash,password_algo,salt,disabled,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,'argon2id',NULL,0,?6,?6)",
    )
    .bind(&id)
    .bind(&username)
    .bind(&display)
    .bind(role)
    .bind(&hash)
    .bind(&ts)
    .execute(&st.pool)
    .await?;

    tracing::info!(by = %user.username, username = %username, role = %role, "user created");
    Ok(Json(User {
        id,
        username,
        display_name: display,
        role: role.to_string(),
        disabled: 0,
        last_login_at: None,
        created_at: ts,
        items: 0,
        families: 0,
    }))
}

pub async fn patch(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<PatchUser>,
) -> ApiResult<Json<User>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        if id != user.id {
            return Err(ApiError::Forbidden);
        }
        if body.role.is_some() || body.disabled.is_some() {
            return Err(ApiError::BadRequest(
                "只能修改自己的用户名、显示名和密码".into(),
            ));
        }
    }

    let row: Option<(String, String)> =
        sqlx::query_as("SELECT username, role FROM users WHERE id=?1")
            .bind(&id)
            .fetch_optional(&st.pool)
            .await?;
    let Some((username, role)) = row else {
        return Err(ApiError::NotFound("用户不存在".into()));
    };

    // 先把所有字段校验/哈希完，再进一个事务改库：任何一项不合法都不能留下半更新账号。
    let new_username = if let Some(raw) = body.username.as_ref() {
        let n = raw.trim().to_string();
        if !valid_username(&n) {
            return Err(ApiError::BadRequest(
                "用户名需 2-32 位，仅限字母、数字、下划线、点、短横线".into(),
            ));
        }
        Some(n)
    } else {
        None
    };
    let new_role = if let Some(r) = body.role.as_deref() {
        if r != "user" && r != "admin" {
            return Err(ApiError::BadRequest("角色只能是 user 或 admin".into()));
        }
        if id == user.id && r != role {
            return Err(ApiError::BadRequest("不能修改自己的角色".into()));
        }
        Some(r.to_string())
    } else {
        None
    };
    let display_name = body
        .display_name
        .as_ref()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    if body.disabled == Some(true) && id == user.id {
        return Err(ApiError::BadRequest("不能禁用自己".into()));
    }
    let effective_role = new_role.as_deref().unwrap_or(role.as_str());
    if body.disabled == Some(true) && effective_role == "admin" {
        return Err(ApiError::BadRequest(
            "管理员账号不可禁用；如确需停用，请先降级为普通用户".into(),
        ));
    }
    let password_hash = if let Some(password) = body.password.as_ref() {
        if password.chars().count() < 8 {
            return Err(ApiError::BadRequest("密码至少 8 位".into()));
        }
        let password = password.clone();
        Some(
            tokio::task::spawn_blocking(move || auth::hash_password(&password))
                .await
                .map_err(|e| ApiError::Internal(e.into()))??,
        )
    } else {
        None
    };

    let ts = now();
    let mut tx = st.pool.begin().await?;

    if let Some(new_name) = new_username.as_deref() {
        if new_name != username {
            let dup: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM users WHERE username=?1 AND id<>?2")
                    .bind(new_name)
                    .bind(&id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if dup.is_some() {
                return Err(ApiError::BadRequest("用户名已存在".into()));
            }
            sqlx::query("UPDATE users SET username=?2, updated_at=?3 WHERE id=?1")
                .bind(&id)
                .bind(new_name)
                .bind(&ts)
                .execute(&mut *tx)
                .await?;
        }
    }

    if let Some(role_new) = new_role.as_deref() {
        if role_new != role {
            sqlx::query("UPDATE users SET role=?2, updated_at=?3 WHERE id=?1")
                .bind(&id)
                .bind(role_new)
                .bind(&ts)
                .execute(&mut *tx)
                .await?;
        }
    }

    if let Some(name) = display_name.as_deref() {
        sqlx::query("UPDATE users SET display_name=?2, updated_at=?3 WHERE id=?1")
            .bind(&id)
            .bind(name)
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
    }

    if let Some(disabled) = body.disabled {
        sqlx::query("UPDATE users SET disabled=?2, updated_at=?3 WHERE id=?1")
            .bind(&id)
            .bind(if disabled { 1 } else { 0 })
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
        if disabled {
            sqlx::query("DELETE FROM sessions WHERE user_id=?1")
                .bind(&id)
                .execute(&mut *tx)
                .await?;
        }
    }

    if let Some(hash) = password_hash.as_deref() {
        sqlx::query(
            "UPDATE users SET password_hash=?2, password_algo='argon2id', salt=NULL, updated_at=?3 WHERE id=?1",
        )
        .bind(&id)
        .bind(hash)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
        if id != user.id {
            sqlx::query("DELETE FROM sessions WHERE user_id=?1 AND id<>?2")
                .bind(&id)
                .bind(&user.session_id)
                .execute(&mut *tx)
                .await?;
        }
    }

    tx.commit().await?;

    if let Some(new_name) = new_username.as_deref() {
        if new_name != username {
            tracing::info!(by = %user.username, target = %id, from = %username, to = %new_name, "username renamed");
            crate::routes::auth::audit(
                &st,
                Some(&user.id),
                Some(&user.username),
                "user.rename",
                "",
            )
            .await;
        }
    }
    if password_hash.is_some() {
        tracing::info!(by = %user.username, target = %username, "password reset");
    }

    let updated: User = sqlx::query_as(
        "SELECT u.id, u.username, u.display_name, u.role, u.disabled, u.last_login_at, u.created_at,
                (SELECT COUNT(*) FROM items i WHERE i.owner_id = u.id) AS items,
                (SELECT COUNT(*) FROM families f WHERE f.owner_id = u.id) AS families
         FROM users u WHERE u.id=?1",
    )
    .bind(&id)
    .fetch_one(&st.pool)
    .await?;
    Ok(Json(updated))
}

/// 删除用户：仅 admin，且不能删自己；其作品与媒体保留（owner 悬空，admin 仍可见）
pub async fn remove(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;
    if id == user.id {
        return Err(ApiError::BadRequest("不能删除自己".into()));
    }
    // 先探测外键占用：items.owner_id / families.owner_id 未设级联，直接 DELETE 会触发
    // SQLITE_CONSTRAINT 并以 500 返回，前端只能看到「服务器内部错误」。改为 409 + 明确原因。
    let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM users WHERE id=?1")
        .bind(&id)
        .fetch_optional(&st.pool)
        .await?;
    if exists.is_none() {
        return Err(ApiError::NotFound("用户不存在".into()));
    }
    let own_items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM items WHERE owner_id=?1")
        .bind(&id)
        .fetch_one(&st.pool)
        .await?;
    let own_families: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM families WHERE owner_id=?1")
        .bind(&id)
        .fetch_one(&st.pool)
        .await?;
    // print_jobs.user_id / family_album.added_by 也是无级联外键；不预检会直接
    // SQLITE_CONSTRAINT → 500，前端只能看到“服务器内部错误”。
    let own_prints: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM print_jobs WHERE user_id=?1")
        .bind(&id)
        .fetch_one(&st.pool)
        .await?;
    let album_adds: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM family_album WHERE added_by=?1")
        .bind(&id)
        .fetch_one(&st.pool)
        .await?;
    if own_items > 0 || own_families > 0 || own_prints > 0 || album_adds > 0 {
        return Err(ApiError::Conflict(format!(
            "该用户仍拥有 {own_items} 条记录、{own_families} 个家庭、{own_prints} 个打印任务，\
             并在家庭相册中添加过 {album_adds} 个作品，请先转移或删除后再移除账号"
        )));
    }
    let affected = sqlx::query("DELETE FROM users WHERE id=?1")
        .bind(&id)
        .execute(&st.pool)
        .await?
        .rows_affected();
    if affected == 0 {
        return Err(ApiError::NotFound("用户不存在".into()));
    }
    sqlx::query("DELETE FROM sessions WHERE user_id=?1")
        .bind(&id)
        .execute(&st.pool)
        .await?;
    Ok(Json(json!({ "ok": true })))
}
