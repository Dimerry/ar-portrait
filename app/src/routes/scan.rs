//! 扫描目标列表：只返回带视频的作品，供 Web 本地 ORB 队列使用。

use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::AppState;

pub async fn targets(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        title: String,
        image_name: String,
        video_name: String,
    }
    let rows: Vec<Row> = sqlx::query_as(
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
           LIMIT 50"#,
    )
    .bind(&user.id)
    .bind(&user.id)
    .fetch_all(&st.pool)
    .await
    .map_err(ApiError::from)?;

    let list: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "title": r.title,
                "imageUrl": format!("/f/{}", r.image_name),
                "videoUrl": format!("/f/{}", r.video_name),
            })
        })
        .collect();
    Ok(Json(json!({ "ok": true, "targets": list })))
}
