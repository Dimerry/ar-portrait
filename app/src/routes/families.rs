//! 家庭（共享相册）：成员管理与相册归集
//!
//! 角色：owner（建家庭者）> editor（可归集作品）> viewer（只读）。
//! 家庭的可见性只影响列表与详情，媒体文件本身仍走各自的归属校验。

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqlitePool;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::routes::items::Item;
use crate::AppState;

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Family {
    pub id: String,
    pub name: String,
    pub owner_id: String,
    pub role: String,
    pub member_count: i64,
    pub item_count: i64,
    pub created_at: String,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub joined_at: String,
}

#[derive(Deserialize)]
pub struct CreateFamily {
    pub name: String,
}

#[derive(Deserialize)]
pub struct AddMember {
    pub username: String,
    pub role: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddItem {
    pub item_id: String,
}

/// 取当前用户在家庭中的角色；非成员返回 None。
/// 全局管理员对任何存在的家庭都拥有管理权（即使成员表里只是 editor），
/// 否则前端会显示管理按钮、后端却返回 403。
pub async fn role_of(pool: &SqlitePool, family_id: &str, user: &AuthUser) -> ApiResult<Option<String>> {
    if user.is_admin() {
        let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM families WHERE id=?1")
            .bind(family_id)
            .fetch_optional(pool)
            .await?;
        if exists.is_none() {
            return Ok(None);
        }
        return Ok(Some("admin".into()));
    }
    Ok(sqlx::query_scalar(
        "SELECT role FROM family_members WHERE family_id=?1 AND user_id=?2",
    )
    .bind(family_id)
    .bind(&user.id)
    .fetch_optional(pool)
    .await?)
}

fn can_manage(role: &str) -> bool {
    role == "owner" || role == "admin"
}

fn can_write(role: &str) -> bool {
    matches!(role, "owner" | "editor" | "admin")
}

pub async fn list(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Vec<Family>>> {
    let rows: Vec<Family> = if user.is_admin() {
        sqlx::query_as(
            r#"SELECT f.id, f.name, f.owner_id,
                      CASE WHEN f.owner_id=?1 THEN 'owner' ELSE 'admin' END AS role,
                      (SELECT COUNT(*) FROM family_members m2 WHERE m2.family_id=f.id) AS member_count,
                      (SELECT COUNT(*) FROM family_album a JOIN items i ON i.id=a.item_id
                        WHERE a.family_id=f.id AND i.deleted_at IS NULL) AS item_count,
                      f.created_at
               FROM families f ORDER BY f.created_at DESC"#,
        )
        .bind(&user.id)
        .fetch_all(&st.pool)
        .await?
    } else {
        sqlx::query_as(
            r#"SELECT f.id, f.name, f.owner_id, m.role,
                      (SELECT COUNT(*) FROM family_members m2 WHERE m2.family_id=f.id) AS member_count,
                      (SELECT COUNT(*) FROM family_album a JOIN items i ON i.id=a.item_id
                        WHERE a.family_id=f.id AND i.deleted_at IS NULL) AS item_count,
                      f.created_at
               FROM families f JOIN family_members m ON m.family_id=f.id AND m.user_id=?1
               ORDER BY f.created_at DESC"#,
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
    Json(body): Json<CreateFamily>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(ApiError::BadRequest("家庭名称需为 1~40 字".into()));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let ts = now();
    let mut tx = st.pool.begin().await?;
    sqlx::query("INSERT INTO families (id,name,owner_id,created_at,updated_at) VALUES (?1,?2,?3,?4,?4)")
        .bind(&id)
        .bind(name)
        .bind(&user.id)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO family_members (family_id,user_id,role,joined_at) VALUES (?1,?2,'owner',?3)")
        .bind(&id)
        .bind(&user.id)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": id, "name": name, "role": "owner", "createdAt": ts })))
}

pub async fn members(
    State(st): State<AppState>,
    user: AuthUser,
    Path(family_id): Path<String>,
) -> ApiResult<Json<Vec<Member>>> {
    let role = role_of(&st.pool, &family_id, &user).await?;
    if role.is_none() {
        return Err(ApiError::NotFound("家庭不存在或无权限".into()));
    }
    let rows: Vec<Member> = sqlx::query_as(
        r#"SELECT m.user_id, u.username, u.display_name, m.role, m.joined_at
           FROM family_members m JOIN users u ON u.id=m.user_id
           WHERE m.family_id=?1 ORDER BY m.joined_at"#,
    )
    .bind(&family_id)
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(rows))
}

pub async fn add_member(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(family_id): Path<String>,
    Json(body): Json<AddMember>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let role = role_of(&st.pool, &family_id, &user)
        .await?
        .ok_or_else(|| ApiError::NotFound("家庭不存在或无权限".into()))?;
    if !can_manage(&role) {
        return Err(ApiError::Forbidden);
    }
    let want = body.role.as_deref().unwrap_or("viewer");
    if !matches!(want, "viewer" | "editor") {
        return Err(ApiError::BadRequest("角色只能是 viewer 或 editor".into()));
    }
    let target: Option<(String, String)> =
        sqlx::query_as("SELECT id, display_name FROM users WHERE username=?1 AND disabled=0")
            .bind(body.username.trim())
            .fetch_optional(&st.pool)
            .await?;
    let Some((uid, display_name)) = target else {
        return Err(ApiError::NotFound("用户不存在".into()));
    };
    // 管理员可以管理任何家庭，只读对他们没有意义：管理员加入时只有可读写。
    let target_role: Option<String> =
        sqlx::query_scalar("SELECT role FROM users WHERE id=?1")
            .bind(&uid)
            .fetch_optional(&st.pool)
            .await?;
    let want = if target_role.as_deref() == Some("admin") {
        "editor"
    } else {
        want
    };
    let owner: Option<String> = sqlx::query_scalar("SELECT owner_id FROM families WHERE id=?1")
        .bind(&family_id)
        .fetch_optional(&st.pool)
        .await?;
    if owner.as_deref() == Some(uid.as_str()) {
        return Err(ApiError::BadRequest("不能修改家庭创建者的角色".into()));
    }
    sqlx::query("INSERT INTO family_members (family_id,user_id,role,joined_at) VALUES (?1,?2,?3,?4) ON CONFLICT(family_id,user_id) DO UPDATE SET role=excluded.role")
        .bind(&family_id)
        .bind(&uid)
        .bind(want)
        .bind(now())
        .execute(&st.pool)
        .await?;
    Ok(Json(json!({ "ok": true, "userId": uid, "displayName": display_name, "role": want })))
}

pub async fn remove_member(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path((family_id, target_id)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let role = role_of(&st.pool, &family_id, &user)
        .await?
        .ok_or_else(|| ApiError::NotFound("家庭不存在或无权限".into()))?;
    if !can_manage(&role) {
        return Err(ApiError::Forbidden);
    }
    let owner: Option<String> = sqlx::query_scalar("SELECT owner_id FROM families WHERE id=?1")
        .bind(&family_id)
        .fetch_optional(&st.pool)
        .await?;
    if owner.as_deref() == Some(target_id.as_str()) {
        return Err(ApiError::BadRequest("不能移除家庭创建者".into()));
    }
    if target_id == user.id {
        return Err(ApiError::BadRequest("不能在这里移除自己".into()));
    }
    sqlx::query("DELETE FROM family_members WHERE family_id=?1 AND user_id=?2")
        .bind(&family_id)
        .bind(&target_id)
        .execute(&st.pool)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

/// 成员主动退出家庭。创建者不能退出（只能解散）。
/// 退出时把本人添加到家庭相册的作品移出家庭（不删除作品本身）。
pub async fn leave(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(family_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let role = role_of(&st.pool, &family_id, &user)
        .await?
        .ok_or_else(|| ApiError::NotFound("家庭不存在或不是成员".into()))?;
    if role == "owner" {
        return Err(ApiError::BadRequest(
            "创建者不能退出家庭，只能解散家庭".into(),
        ));
    }
    let ts = now();
    let mut tx = st.pool.begin().await?;
    let item_ids: Vec<String> = sqlx::query_scalar(
        "SELECT item_id FROM family_album WHERE family_id=?1 AND added_by=?2",
    )
    .bind(&family_id)
    .bind(&user.id)
    .fetch_all(&mut *tx)
    .await?;
    for item_id in &item_ids {
        sqlx::query("DELETE FROM family_album WHERE family_id=?1 AND item_id=?2")
            .bind(&family_id)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE items SET family_id=NULL, updated_at=?3 WHERE id=?1 AND family_id=?2")
            .bind(item_id)
            .bind(&family_id)
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM family_members WHERE family_id=?1 AND user_id=?2")
        .bind(&family_id)
        .bind(&user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::routes::auth::audit(
        &st,
        Some(&user.id),
        Some(&user.username),
        "family.leave",
        "",
    )
    .await;
    Ok(Json(
        json!({ "ok": true, "removedItems": item_ids.len() }),
    ))
}

/// 把作品挂到指定家庭：先清掉其它家庭的 family_album 行，再写当前家庭，
/// 并同步 `items.family_id`。家庭相册 / 列表 / 媒体鉴权都依赖这一个入口。
pub(crate) async fn attach_item(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    family_id: &str,
    item_id: &str,
    user_id: &str,
    ts: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM family_album WHERE item_id=?1 AND family_id<>?2")
        .bind(item_id)
        .bind(family_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO family_album (family_id,item_id,added_by,added_at) \
         VALUES (?1,?2,?3,?4) ON CONFLICT(family_id,item_id) DO NOTHING",
    )
    .bind(family_id)
    .bind(item_id)
    .bind(user_id)
    .bind(ts)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE items SET family_id=?2, updated_at=?3 WHERE id=?1")
        .bind(item_id)
        .bind(family_id)
        .bind(ts)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn add_item(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(family_id): Path<String>,
    Json(body): Json<AddItem>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    // 任何家庭成员都能添加自己的作品；只读成员也只限自己的作品
    // （下面的 owner_id 校验仍然生效）。管理员可以向任意家庭添加，
    // 添加自己的照片时会自动成为成员。
    let role = role_of(&st.pool, &family_id, &user).await?;
    if role.is_none() && !user.is_admin() {
        return Err(ApiError::NotFound("家庭不存在或无权限".into()));
    }

    let owned: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM items WHERE id=?1 AND owner_id=?2 AND deleted_at IS NULL")
            .bind(&body.item_id)
            .bind(&user.id)
            .fetch_optional(&st.pool)
            .await?;
    if owned.is_none() && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }

    let ts = now();
    let mut tx = st.pool.begin().await?;
    attach_item(&mut tx, &family_id, &body.item_id, &user.id, &ts).await?;
    // 管理员把自己的照片加入家庭时，自己也成为该家庭成员（可读写）。
    // 已有 owner/editor 角色保持不变，viewer 升级为 editor。
    if user.is_admin() && owned.is_some() {
        sqlx::query(
            "INSERT INTO family_members (family_id,user_id,role,joined_at) VALUES (?1,?2,'editor',?3)
             ON CONFLICT(family_id,user_id) DO UPDATE SET role='editor'
             WHERE family_members.role='viewer'",
        )
        .bind(&family_id)
        .bind(&user.id)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "familyId": family_id })))
}

pub async fn remove_item(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path((family_id, item_id)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let role = role_of(&st.pool, &family_id, &user)
        .await?
        .ok_or_else(|| ApiError::NotFound("家庭不存在或无权限".into()))?;
    let item_owner: Option<String> =
        sqlx::query_scalar("SELECT owner_id FROM items WHERE id=?1")
            .bind(&item_id)
            .fetch_optional(&st.pool)
            .await?;
    // 创建者/可读写成员管理全部作品；只读成员只能移出自己的作品。
    if !can_write(&role) && item_owner.as_deref() != Some(user.id.as_str()) {
        return Err(ApiError::Forbidden);
    }
    let mut tx = st.pool.begin().await?;
    sqlx::query("DELETE FROM family_album WHERE family_id=?1 AND item_id=?2")
        .bind(&family_id)
        .bind(&item_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE items SET family_id=NULL, updated_at=?2 WHERE id=?1 AND family_id=?3")
        .bind(&item_id)
        .bind(now())
        .bind(&family_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn items(
    State(st): State<AppState>,
    user: AuthUser,
    Path(family_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let role = role_of(&st.pool, &family_id, &user)
        .await?
        .ok_or_else(|| ApiError::NotFound("家庭不存在或无权限".into()))?;
    let _ = role;
    let total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM family_album a JOIN items i ON i.id=a.item_id \
         WHERE a.family_id=?1 AND i.deleted_at IS NULL",
    )
    .bind(&family_id)
    .fetch_one(&st.pool)
    .await?;
    let rows: Vec<Item> = sqlx::query_as(
        r#"SELECT i.id, i.owner_id, i.title, i.note, i.image_name, i.video_name,
                  i.status, i.family_id, i.taken_at, i.duration_ms, i.width, i.height,
                  i.size_bytes, i.sha256, i.created_at, i.updated_at, i.deleted_at
           FROM family_album a JOIN items i ON i.id=a.item_id
           WHERE a.family_id=?1 AND i.deleted_at IS NULL
           ORDER BY i.created_at DESC LIMIT 500"#,
    )
    .bind(&family_id)
    .fetch_all(&st.pool)
    .await?;
    Ok(Json(json!({ "items": rows, "total": total })))
}

#[derive(Deserialize)]
pub struct RenameFamily {
    pub name: String,
}

/// PATCH /api/v1/families/{id} —— 重命名家庭（owner 或管理员）
pub async fn rename(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(family_id): Path<String>,
    Json(body): Json<RenameFamily>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let role = role_of(&st.pool, &family_id, &user)
        .await?
        .ok_or_else(|| ApiError::NotFound("家庭不存在或无权限".into()))?;
    if !can_manage(&role) {
        return Err(ApiError::Forbidden);
    }
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(ApiError::BadRequest("家庭名称需为 1~40 字".into()));
    }
    sqlx::query("UPDATE families SET name=?2, updated_at=?3 WHERE id=?1")
        .bind(&family_id)
        .bind(name)
        .bind(now())
        .execute(&st.pool)
        .await?;
    Ok(Json(json!({ "ok": true, "name": name })))
}

/// DELETE /api/v1/families/{id} —— 解散家庭（owner 或管理员）
/// 作品本身不删除，只解除家庭归属。
pub async fn remove(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(family_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let role = role_of(&st.pool, &family_id, &user)
        .await?
        .ok_or_else(|| ApiError::NotFound("家庭不存在或无权限".into()))?;
    if !can_manage(&role) {
        return Err(ApiError::Forbidden);
    }
    let mut tx = st.pool.begin().await?;
    sqlx::query("UPDATE items SET family_id=NULL WHERE family_id=?1")
        .bind(&family_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM family_album WHERE family_id=?1")
        .bind(&family_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM family_members WHERE family_id=?1")
        .bind(&family_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM families WHERE id=?1")
        .bind(&family_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(%family_id, by = %user.username, "家庭已解散");
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod attach_tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn attach_item_moves_between_families() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let ts = "2026-01-01T00:00:00Z";
        sqlx::query(
            "INSERT INTO users(id, username, display_name, role, password_hash, created_at, updated_at) \
             VALUES ('u1','alice','Alice','user','x',?1,?1)",
        )
        .bind(ts)
        .execute(&pool)
        .await
        .unwrap();
        for f in ["f1", "f2"] {
            sqlx::query(
                "INSERT INTO families(id, name, owner_id, created_at, updated_at) VALUES (?1,?1,'u1',?2,?2)",
            )
            .bind(f)
            .bind(ts)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO items(id, owner_id, title, image_name, status, created_at, updated_at) \
             VALUES ('i1','u1','t','a.jpg','ready',?1,?1)",
        )
        .bind(ts)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO family_album(family_id,item_id,added_by,added_at) VALUES ('f1','i1','u1',?1)",
        )
        .bind(ts)
        .execute(&pool)
        .await
        .unwrap();

        let mut tx = pool.begin().await.unwrap();
        attach_item(&mut tx, "f2", "i1", "u1", ts).await.unwrap();
        tx.commit().await.unwrap();

        let item_family: String = sqlx::query_scalar("SELECT family_id FROM items WHERE id='i1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let album: Vec<String> =
            sqlx::query_scalar("SELECT family_id FROM family_album WHERE item_id='i1'")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(item_family, "f2");
        assert_eq!(album, vec!["f2".to_string()]);
    }
}
