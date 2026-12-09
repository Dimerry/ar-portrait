use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::routes::media::safe_name;
use crate::AppState;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    pub owner_id: String,
    pub title: String,
    pub note: String,
    pub image_name: String,
    pub video_name: Option<String>,
    pub status: String,
    pub family_id: Option<String>,
    pub taken_at: Option<String>,
    pub duration_ms: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub size_bytes: i64,
    pub sha256: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
    /// 以下权限只由单条详情接口填充；列表不填，避免每行都查一次家庭角色。
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_edit: Option<bool>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_print: Option<bool>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_share: Option<bool>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_delete: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    pub page: Option<i64>,
    pub page_size: Option<i64>,
    pub status: Option<String>,
    pub q: Option<String>,
    /// 1 = 只看回收站
    pub trash: Option<i64>,
    pub family_id: Option<String>,
    /// 管理员专用：`members` 查看其他成员的作品；默认只列自己的作品。
    pub scope: Option<String>,
    /// `taken`（默认）按拍摄时间，`added` 按入库时间
    pub sort: Option<String>,
    /// `desc`（默认新→旧）或 `asc`
    pub order: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListResp {
    pub items: Vec<Item>,
    pub page: i64,
    pub page_size: i64,
    pub total: i64,
}

pub(crate) const COLS: &str = "id, owner_id, title, note, image_name, video_name, status, family_id, \
                    taken_at, duration_ms, width, height, size_bytes, sha256, created_at, updated_at, deleted_at";

pub async fn list(
    State(st): State<AppState>,
    user: AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<ListResp>> {
    let page = q.page.unwrap_or(1).max(1);
    let page_size = q.page_size.unwrap_or(24).clamp(1, 200);
    let trash = q.trash.unwrap_or(0) == 1;
    let status = q.status.clone().filter(|s| !s.trim().is_empty());
    let family = q.family_id.clone().filter(|s| !s.trim().is_empty());
    let kw =
        q.q.as_deref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{s}%"));

    let members_scope = q.scope.as_deref() == Some("members");
    if members_scope && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let mut where_sql = String::from(" WHERE 1 = 1");
    if user.is_admin() {
        // 管理员默认只看自己的作品；其他成员的照片走 scope=members 单独管理，
        // 不能再混进管理员相册/目标库/安卓同步。
        where_sql.push_str(if members_scope {
            " AND owner_id <> ?"
        } else {
            " AND owner_id = ?"
        });
    } else {
        // 普通用户：本人条目 + 所属家庭共享条目
        // 回收站（deleted_at IS NOT NULL）只给 owner 自己看；家庭共享只在未删除时放行。
        // 这样 trash=1 时家庭成员的条目不会混进别人的回收站。
        where_sql.push_str(
            " AND (owner_id = ? OR (deleted_at IS NULL AND family_id IS NOT NULL AND family_id IN \
             (SELECT family_id FROM family_members WHERE user_id = ?)))",
        );
    }
    where_sql.push_str(if trash {
        " AND deleted_at IS NOT NULL"
    } else {
        " AND deleted_at IS NULL"
    });
    if status.is_some() {
        where_sql.push_str(" AND status = ?");
    }
    if family.is_some() {
        where_sql.push_str(" AND family_id = ?");
    }
    if kw.is_some() {
        where_sql.push_str(" AND (title LIKE ? OR note LIKE ?)");
    }

    macro_rules! bind_filters {
        ($q:expr, $user:expr, $status:expr, $family:expr, $kw:expr) => {{
            let mut q = $q;
            if $user.is_admin() {
                q = q.bind(&$user.id);
            } else {
                q = q.bind(&$user.id).bind(&$user.id);
            }
            if let Some(s) = $status {
                q = q.bind(s);
            }
            if let Some(f) = $family {
                q = q.bind(f);
            }
            if let Some(k) = $kw {
                q = q.bind(k).bind(k);
            }
            q
        }};
    }

    let count_sql = format!("SELECT COUNT(*) FROM items{where_sql}");
    let total = bind_filters!(sqlx::query_scalar(&count_sql), &user, &status, &family, &kw)
        .fetch_one(&st.pool)
        .await?;

    let sort_col = match q.sort.as_deref() {
        Some("added") => "created_at",
        Some("deleted") => "deleted_at",
        _ => "COALESCE(datetime(taken_at), datetime(created_at), created_at)",
    };
    let order = match q.order.as_deref() {
        Some("asc") => "ASC",
        _ => "DESC",
    };
    let list_sql = format!(
        "SELECT {COLS} FROM items{where_sql} ORDER BY {sort_col} {order}, created_at DESC LIMIT ? OFFSET ?"
    );
    let items = bind_filters!(
        sqlx::query_as::<_, Item>(&list_sql),
        &user,
        &status,
        &family,
        &kw
    )
    .bind(page_size)
    .bind((page - 1) * page_size)
    .fetch_all(&st.pool)
    .await?;

    Ok(Json(ListResp {
        items,
        page,
        page_size,
        total,
    }))
}

async fn fetch_owned(st: &AppState, user: &AuthUser, id: &str) -> ApiResult<Item> {
    let mut item: Item = sqlx::query_as(&format!("SELECT {COLS} FROM items WHERE id = ?"))
        .bind(id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or_else(|| ApiError::NotFound("记录不存在".into()))?;

    let is_owner = item.owner_id == user.id;
    let is_admin = user.is_admin();
    // 回收站内容是 owner 的私有预览；家庭成员即使还在家庭里也不能读已删除作品。
    if item.deleted_at.is_some() && !is_owner && !is_admin {
        return Err(ApiError::NotFound("记录不存在".into()));
    }
    let mut family_editor = false;
    if !is_owner && !is_admin {
        // 家庭成员可读；角色决定能编辑/打印，还是只读。
        let role: Option<String> = if let Some(fid) = item.family_id.as_deref() {
            sqlx::query_scalar("SELECT role FROM family_members WHERE family_id = ? AND user_id = ?")
                .bind(fid)
                .bind(&user.id)
                .fetch_optional(&st.pool)
                .await?
        } else {
            None
        };
        let Some(role) = role else {
            return Err(ApiError::Forbidden);
        };
        family_editor = matches!(role.as_str(), "owner" | "editor");
    }

    let active = item.deleted_at.is_none();
    let can_write = is_owner || is_admin || family_editor;
    item.can_edit = Some(active && can_write);
    item.can_print = Some(active && can_write);
    item.can_share = Some(active && (is_owner || is_admin));
    // 删除即“移入回收站”；已删除时同一个标志在详情里表示“可恢复”。
    item.can_delete = Some(is_owner || is_admin);
    Ok(item)
}

/// 家庭 editor / owner 可编辑家庭内作品（viewer 只读）
async fn can_edit_family(st: &AppState, user: &AuthUser, item: &Item) -> ApiResult<bool> {
    let Some(fid) = item.family_id.as_deref() else {
        return Ok(false);
    };
    let role: Option<String> =
        sqlx::query_scalar("SELECT role FROM family_members WHERE family_id = ? AND user_id = ?")
            .bind(fid)
            .bind(&user.id)
            .fetch_optional(&st.pool)
            .await?;
    Ok(matches!(role.as_deref(), Some("owner") | Some("editor")))
}

pub async fn get(
    State(st): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Item>> {
    Ok(Json(fetch_owned(&st, &user, &id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateReq {
    pub title: Option<String>,
    pub note: Option<String>,
    pub image_name: String,
    pub video_name: Option<String>,
    pub taken_at: Option<String>,
    pub family_id: Option<String>,
    pub duration_ms: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub sha256: Option<String>,
}

async fn media_meta(st: &AppState, name: &str) -> ApiResult<(u64, String)> {
    if safe_name(name).is_none() {
        return Err(ApiError::BadRequest(format!("非法文件名：{name}")));
    }
    let path = st.cfg.media_dir().join(name);
    let meta = tokio::fs::metadata(&path)
        .await
        .map_err(|_| ApiError::BadRequest(format!("文件不存在：{name}")))?;
    if !meta.is_file() {
        return Err(ApiError::BadRequest(format!("不是文件：{name}")));
    }
    Ok((
        meta.len(),
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_string(),
    ))
}

/// 读取图片头部的 EXIF 拍摄时间（`yyyy-MM-dd HH:mm:ss`）。
/// 只读前 1 MiB：JPEG 的 APP1 段都在文件开头，不需要整张大图。
async fn exif_created_title(path: &std::path::Path) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let f = tokio::fs::File::open(path).await.ok()?;
    let mut buf = Vec::with_capacity(256 * 1024);
    f.take(1024 * 1024).read_to_end(&mut buf).await.ok()?;
    crate::exif::datetime(&buf)
}

/// 客户端上报的图片创建时间（RFC3339，带本地时区偏移）→ 作品默认名。
fn title_from_taken_at(s: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
}

/// 所有入库的 `taken_at` 统一折算成 UTC RFC3339，避免 EXIF 的 +08:00、
/// 客户端本地偏移和 UTC Z 混在 TEXT 列里无法跨时区比较。
fn taken_at_utc(s: &str) -> Option<String> {
    let t = chrono::DateTime::parse_from_rfc3339(s.trim()).ok()?;
    Some(
        t.with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )
}

/// EXIF 的墙上时间没有时区；本部署按东八区解释，入库前再由 taken_at_utc 转 UTC。
fn taken_at_from_exif_title(s: &str) -> Option<String> {
    if s.len() != 19 { return None; }
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok()?;
    Some(format!("{}T{}+08:00", &s[..10], &s[11..]))
}

pub async fn create(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<CreateReq>,
) -> ApiResult<Json<Item>> {
    auth::check_csrf(&user, &headers)?;

    let (img_size, img_ext) = media_meta(&st, &req.image_name).await?;
    if !matches!(img_ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "heic") {
        return Err(ApiError::BadRequest("主图必须是图片文件".into()));
    }
    crate::routes::media::ensure_owned_upload(&st, &user, &req.image_name).await?;

    let mut total = img_size;
    let mut video_name = None;
    if let Some(v) = req.video_name.as_deref().filter(|v| !v.trim().is_empty()) {
        let (s, ext) = media_meta(&st, v).await?;
        if !matches!(ext.as_str(), "mp4" | "mov") {
            return Err(ApiError::BadRequest("视频必须是 MP4/MOV".into()));
        }
        total += s;
        video_name = Some(v.to_string());
    }

    // 兼容未升级的客户端：动态照片的内嵌视频已在 /media 抽出来，但老客户端不认识
    // 响应里的 videoFileName，创建作品时不会带 videoName。按同 uuid stem 自动挂上，
    // 避免出现「照片入库了、视频却成了孤儿」。
    if video_name.is_none() {
        if let Some(v) =
            crate::routes::media::sibling_motion_video(&st.cfg.media_dir(), &req.image_name).await
        {
            let (s, ext) = media_meta(&st, &v).await?;
            if matches!(ext.as_str(), "mp4" | "mov") {
                total += s;
                video_name = Some(v);
            }
        }
    }

    if let Some(v) = video_name.as_deref() {
        crate::routes::media::ensure_owned_upload(&st, &user, v).await?;
    }

    if let Some(fid) = req.family_id.as_deref() {
        let member: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM family_members WHERE family_id = ? AND user_id = ? AND role IN ('owner','editor')",
        )
        .bind(fid)
        .bind(&user.id)
        .fetch_optional(&st.pool)
        .await?;
        if member.is_none() && !user.is_admin() {
            return Err(ApiError::Forbidden);
        }
    }

    let id = uuid::Uuid::new_v4().to_string();
    let ts = now();

    // 创建接口也要有长度/格式上限（更新接口已有），否则 1MB 请求体可写入超长标题/备注。
    let note = req.note.clone().unwrap_or_default();
    if note.chars().count() > 2000 {
        return Err(ApiError::BadRequest("备注最多 2000 字".into()));
    }
    let req_taken_at = req.taken_at.clone();
    if let Some(v) = req_taken_at.as_deref() {
        if chrono::DateTime::parse_from_rfc3339(v).is_err() {
            return Err(ApiError::BadRequest("拍摄时间格式不合法".into()));
        }
    }
    if let Some(sha) = req.sha256.as_deref() {
        if !sha.is_empty() && (sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit())) {
            return Err(ApiError::BadRequest("sha256 必须是 64 位十六进制".into()));
        }
    }
    if let Some(d) = req.duration_ms {
        if !(0..=86_400_000).contains(&d) {
            return Err(ApiError::BadRequest("视频时长不合法".into()));
        }
    }

    // 宽高以磁盘原图为准：动态照片的视频转码曾把 items.width/height 覆盖成视频尺寸，
    // 导致横版照片被当成竖版，打印时大量裁切。
    let image_path = st.cfg.media_dir().join(&req.image_name);
    let probe = crate::transcode::probe_media(&image_path)
        .await
        .unwrap_or_default();
    let image_width = probe.width.or(req.width);
    let image_height = probe.height.or(req.height);

    // 默认名 = 图片创建时间。优先服务端从原图 EXIF 读到的拍摄时间；其次用
    // 客户端上报的 takenAt（Android 的 HEIC 会先在本地转成 JPEG，EXIF 会丢，
    // 所以客户端要先把拍摄时间读出来）；最后才退回上传时间。
    // APK 与 Web 都只负责上报时间，命名完全由服务端生成，规则只有一份。
    let exif_title = exif_created_title(&image_path).await;
    // 排序用的 taken_at 必须优先用 EXIF 拍摄时间；Web 上传的 file.lastModified
    // 是文件修改/上传时间，拿它排序会把同一天拍的照片全排到上传顺序上。
    let taken_at = exif_title
        .as_deref()
        .and_then(taken_at_from_exif_title)
        .or(req_taken_at.clone())
        .unwrap_or_else(|| ts.clone());
    // EXIF 生成值是 +08:00，客户端可能给任意偏移；统一转 UTC 入库。
    let taken_at = taken_at_utc(&taken_at).unwrap_or(taken_at);
    let fallback_title = exif_title
        .or_else(|| req_taken_at.as_deref().and_then(title_from_taken_at))
        .unwrap_or_else(|| ts[..19].replace('T', " "));
    let title = req
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or(fallback_title);
    if title.chars().count() > 120 {
        return Err(ApiError::BadRequest("标题最多 120 字".into()));
    }

    // 有视频则先标记处理中，等转码流水线产出 H.264 版本
    let status = if video_name.is_some() {
        "processing"
    } else {
        "ready"
    };

    let mut tx = st.pool.begin().await?;
    sqlx::query(
        r#"INSERT INTO items (id, owner_id, title, note, image_name, video_name, status,
                              family_id, taken_at, duration_ms, width, height, size_bytes, sha256,
                              original_video_name, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)"#,
    )
    .bind(&id)
    .bind(&user.id)
    .bind(&title)
    .bind(&note)
    .bind(&req.image_name)
    .bind(&video_name)
    .bind(status)
    .bind(&req.family_id)
    .bind(&taken_at)
    .bind(req.duration_ms)
    .bind(image_width)
    .bind(image_height)
    .bind(total as i64)
    .bind(&req.sha256)
    .bind(&video_name)
    .bind(&ts)
    .execute(&mut *tx)
    .await?;
    if let Some(fid) = req.family_id.as_deref() {
        // 建条目时带家庭也要同时写 family_album，否则家庭相册页/计数看不到它。
        crate::routes::families::attach_item(&mut tx, fid, &id, &user.id, &ts).await?;
    }
    tx.commit().await?;

    // 入队：视频转码 / 图片探测元信息（失败不影响创建结果）
    let payload = match video_name.as_deref() {
        // source 让转码任务能在完成时确认自己转的仍是当前视频；被替换则丢弃旧结果。
        Some(v) => json!({ "itemId": id, "source": v }),
        None => json!({ "itemId": id }),
    };
    if let Err(e) = crate::transcode::enqueue(
        &st.pool,
        if video_name.is_some() {
            "transcode"
        } else {
            "probe"
        },
        payload,
        Some(&user.id),
    )
    .await
    {
        tracing::warn!(error = %e, "enqueue job failed");
    }

    crate::routes::auth::audit(&st, Some(&user.id), Some(&user.username), "item.create", "").await;
    let item = fetch_owned(&st, &user, &id).await?;
    Ok(Json(item))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateReq {
    pub title: Option<String>,
    pub note: Option<String>,
    pub taken_at: Option<String>,
    pub family_id: Option<Option<String>>,
}

pub async fn update(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateReq>,
) -> ApiResult<Json<Item>> {
    auth::check_csrf(&user, &headers)?;
    let item = fetch_owned(&st, &user, &id).await?;
    // 本人 / 管理员 / 家庭 editor 可编辑；删除与分享仍只给本人
    if item.owner_id != user.id && !user.is_admin() && !can_edit_family(&st, &user, &item).await? {
        return Err(ApiError::Forbidden);
    }

    let mut sets: Vec<&str> = Vec::new();
    let mut vals: Vec<Option<String>> = Vec::new();
    if let Some(t) = req.title.as_ref() {
        let t = t.trim();
        if t.is_empty() || t.chars().count() > 120 {
            return Err(ApiError::BadRequest("标题需在 1-120 字之间".into()));
        }
        sets.push("title = ?");
        vals.push(Some(t.to_string()));
    }
    if let Some(n) = req.note.as_ref() {
        if n.chars().count() > 2000 {
            return Err(ApiError::BadRequest("备注过长".into()));
        }
        sets.push("note = ?");
        vals.push(Some(n.clone()));
    }
    if let Some(t) = req.taken_at.as_ref() {
        let norm = taken_at_utc(t)
            .ok_or_else(|| ApiError::BadRequest("拍摄时间格式不合法".into()))?;
        sets.push("taken_at = ?");
        vals.push(Some(norm));
    }
    // 归属变更需单独校验：只能由作品拥有者/管理员操作，且目标家庭必须有 owner/editor 身份；
    // 同时同步 family_album，避免 items.family_id 与家庭相册表不一致导致「作品凭空出现/消失」。
    let mut new_family: Option<Option<String>> = None;
    if let Some(f) = req.family_id.as_ref() {
        let next = f
            .as_deref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let is_owner = item.owner_id == user.id || user.is_admin();
        if !is_owner {
            return Err(ApiError::Forbidden);
        }
        if let Some(fid) = next.as_deref() {
            if Some(fid) != item.family_id.as_deref() {
                let role: Option<String> = sqlx::query_scalar(
                    "SELECT role FROM family_members WHERE family_id = ? AND user_id = ?",
                )
                .bind(fid)
                .bind(&user.id)
                .fetch_optional(&st.pool)
                .await?;
                let ok =
                    matches!(role.as_deref(), Some("owner") | Some("editor")) || user.is_admin();
                if !ok {
                    return Err(ApiError::Forbidden);
                }
            }
        }
        if Some(next.clone()) != Some(item.family_id.clone()) {
            new_family = Some(next.clone());
            sets.push("family_id = ?");
            vals.push(next);
        }
    }
    if sets.is_empty() {
        return Ok(Json(item));
    }
    sets.push("updated_at = ?");
    vals.push(Some(now()));

    let sql = format!("UPDATE items SET {} WHERE id = ?", sets.join(", "));
    let mut tx = st.pool.begin().await?;
    let mut q = sqlx::query(&sql);
    for v in vals {
        q = q.bind(v);
    }
    q.bind(&id).execute(&mut *tx).await?;

    if let Some(next) = new_family {
        match next {
            Some(fid) => {
                // 换家庭：旧家庭的相册项移除，新家庭补一条
                sqlx::query("DELETE FROM family_album WHERE item_id = ? AND family_id <> ?")
                    .bind(&id)
                    .bind(&fid)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "INSERT INTO family_album (family_id,item_id,added_by,added_at) VALUES (?1,?2,?3,?4) \
                     ON CONFLICT(family_id,item_id) DO NOTHING",
                )
                .bind(&fid)
                .bind(&id)
                .bind(&user.id)
                .bind(now())
                .execute(&mut *tx)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM family_album WHERE item_id = ?")
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    tx.commit().await?;

    Ok(Json(fetch_owned(&st, &user, &id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachVideoReq {
    pub video_name: String,
}

/// 给已有作品补挂（或替换）一段视频。
///
/// 视频先经 `POST /api/v1/media` 上传拿到文件名，这里只负责落库并把状态打回
/// `processing`，由转码队列产出统一的 H.264 版本；替换时 `original_video_name`
/// 指向新原片，转码成功后旧文件会被清理（见 transcode.rs）。
pub async fn attach_video(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<AttachVideoReq>,
) -> ApiResult<Json<Item>> {
    auth::check_csrf(&user, &headers)?;
    let item = fetch_owned(&st, &user, &id).await?;
    if item.owner_id != user.id && !user.is_admin() && !can_edit_family(&st, &user, &item).await? {
        return Err(ApiError::Forbidden);
    }

    let name = req.video_name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest("缺少 videoName".into()));
    }
    let (video_size, ext) = media_meta(&st, name).await?;
    if !matches!(ext.as_str(), "mp4" | "mov") {
        return Err(ApiError::BadRequest("视频必须是 MP4/MOV".into()));
    }
    crate::routes::media::ensure_owned_upload(&st, &user, name).await?;
    // 体积按「主图 + 新视频」重算；旧转码产物不参与统计
    let (image_size, _) = media_meta(&st, &item.image_name).await?;
    // 响应体 Item 不带 original_video_name，单独取一次用于替换后的旧文件清理
    let old_original: Option<String> =
        sqlx::query_scalar("SELECT original_video_name FROM items WHERE id = ?1")
            .bind(&id)
            .fetch_optional(&st.pool)
            .await?
            .flatten();
    let ts = now();

    sqlx::query(
        "UPDATE items SET video_name = ?2, original_video_name = ?2, status = 'processing', \
         size_bytes = ?3, duration_ms = NULL, updated_at = ?4 WHERE id = ?1",
    )
    .bind(&id)
    .bind(name)
    .bind((image_size + video_size) as i64)
    .bind(&ts)
    .execute(&st.pool)
    .await?;

    if let Err(e) = crate::transcode::enqueue(
        &st.pool,
        "transcode",
        json!({ "itemId": id, "source": name }),
        Some(&user.id),
    )
    .await
    {
        tracing::warn!(error = %e, "enqueue attach-video transcode failed");
    }

    // 替换视频：旧文件已不被这条记录引用（转码产物或旧原片），直接删掉，
    // 否则每改一次就留一份孤儿。新原片同名时跳过。
    for old in [item.video_name.as_deref(), old_original.as_deref()]
        .into_iter()
        .flatten()
    {
        if old != name {
            match tokio::fs::remove_file(st.cfg.media_dir().join(old)).await {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!(file = %old, error = %e, "删除旧视频失败"),
            }
        }
    }

    crate::routes::auth::audit(
        &st,
        Some(&user.id),
        Some(&user.username),
        "item.video.attach",
        "",
    )
    .await;
    Ok(Json(fetch_owned(&st, &user, &id).await?))
}

/// 软删除（进回收站），列表默认不返回
pub async fn remove(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let item = fetch_owned(&st, &user, &id).await?;
    if item.owner_id != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let ts = now();
    let mut tx = st.pool.begin().await?;
    sqlx::query("UPDATE items SET deleted_at = ?, updated_at = ? WHERE id = ?")
        .bind(&ts)
        .bind(&ts)
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::routes::auth::audit(&st, Some(&user.id), Some(&user.username), "item.trash", "").await;
    Ok(Json(json!({ "ok": true, "deletedAt": ts })))
}

pub async fn restore(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let item = fetch_owned(&st, &user, &id).await?;
    if item.owner_id != user.id && !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    sqlx::query("UPDATE items SET deleted_at = NULL, updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(&id)
        .execute(&st.pool)
        .await?;

    Ok(Json(json!({ "ok": true })))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub total: i64,
    pub ready: i64,
    pub processing: i64,
    pub trashed: i64,
    pub size_bytes: i64,
    /// 回收站占用（软删除条目的 size_bytes 之和）
    pub trashed_bytes: i64,
}

pub async fn stats(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Stats>> {
    // 列表对家庭成员可见，统计也必须按同一可见范围；回收站计数只算 owner，
    // 与 trash 列表的“只给 owner 看”保持一致。
    let vis = if user.is_admin() {
        "owner_id = ?"
    } else {
        "(owner_id = ? OR (deleted_at IS NULL AND family_id IS NOT NULL AND family_id IN \
          (SELECT family_id FROM family_members WHERE user_id = ?)))"
    };
    let own = if user.is_admin() {
        "owner_id = ?"
    } else {
        "owner_id = ?"
    };
    let sql = format!(
        r#"WITH v AS (SELECT * FROM items WHERE {vis}),
                 o AS (SELECT * FROM items WHERE {own})
           SELECT
             (SELECT COUNT(*) FROM v WHERE deleted_at IS NULL),
             (SELECT COUNT(*) FROM v WHERE deleted_at IS NULL AND status = 'ready'),
             (SELECT COUNT(*) FROM v WHERE deleted_at IS NULL AND status = 'processing'),
             (SELECT COUNT(*) FROM o WHERE deleted_at IS NOT NULL),
             (SELECT COALESCE(SUM(size_bytes), 0) FROM v WHERE deleted_at IS NULL),
             (SELECT COALESCE(SUM(size_bytes), 0) FROM o WHERE deleted_at IS NOT NULL)"#
    );
    let mut q = sqlx::query_as::<_, (i64, i64, i64, i64, i64, i64)>(&sql);
    if user.is_admin() {
        q = q.bind(&user.id).bind(&user.id);
    } else {
        q = q.bind(&user.id).bind(&user.id).bind(&user.id);
    }
    let (total, ready, processing, trashed, size_bytes, trashed_bytes) =
        q.fetch_one(&st.pool).await?;
    Ok(Json(Stats {
        total,
        ready,
        processing,
        trashed,
        size_bytes,
        trashed_bytes,
    }))
}

/// 清空回收站：永久删除当前用户自己的软删除作品（管理员也只清自己的）。
///
/// 清空全部；多选彻底删除走 `purge_selected`，两者都由前端二次确认。
/// 关联数据的处理：
/// - 以该作品为主体的打印任务整体取消/删除；拼版任务里只移除该作品并重算 transforms；
/// - 转码/探测作业置为 canceled，避免删除后 worker 继续生成残留文件；
/// - 分享、家庭相册由 `items` 的 ON DELETE CASCADE 清理；
/// - 最后尽力删除媒体原文件、缩略图、历史目标图与 tracear 缓存；仍被其他作品引用的文件会跳过。
pub async fn empty_trash(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    purge_trashed(&st, &user, None, "item.empty_trash").await
}

/// Permanently deletes trashed items owned by `user`. `only` restricts the
/// set to specific ids (multi-select purge); `None` is the whole trash.
async fn purge_trashed(
    st: &AppState,
    user: &AuthUser,
    only: Option<Vec<String>>,
    audit_action: &str,
) -> ApiResult<Json<serde_json::Value>> {
    #[derive(sqlx::FromRow)]
    struct TrashedItem {
        id: String,
        image_name: String,
        video_name: Option<String>,
        original_image_name: Option<String>,
        original_video_name: Option<String>,
    }

    let rows = match only.filter(|ids| !ids.is_empty()) {
        Some(ids) => {
            let marks = vec!["?"; ids.len()].join(",");
            let sql = format!(
                "SELECT id, image_name, video_name, original_image_name, original_video_name \
                 FROM items WHERE deleted_at IS NOT NULL AND owner_id = ? AND id IN ({marks})"
            );
            let mut q = sqlx::query_as::<_, TrashedItem>(&sql).bind(&user.id);
            for id in &ids {
                q = q.bind(id);
            }
            q.fetch_all(&st.pool).await?
        }
        None => {
            let sql = "SELECT id, image_name, video_name, original_image_name, original_video_name \
                       FROM items WHERE deleted_at IS NOT NULL AND owner_id = ?";
            sqlx::query_as::<_, TrashedItem>(sql)
                .bind(&user.id)
                .fetch_all(&st.pool)
                .await?
        }
    };
    if rows.is_empty() {
        return Ok(Json(json!({ "removed": 0, "freedBytes": 0 })));
    }

    let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    let marks = vec!["?"; ids.len()].join(",");
    let deleted: std::collections::HashSet<String> = ids.iter().cloned().collect();

    // 以被删作品为主体的打印任务：先撤掉已送出的 CUPS 作业，避免删行后失去跟踪。
    #[derive(sqlx::FromRow)]
    struct AffectedJob {
        status: String,
        cups_job: Option<String>,
    }
    let job_sql = format!("SELECT status, cups_job FROM print_jobs WHERE item_id IN ({marks})");
    let mut jq = sqlx::query_as::<_, AffectedJob>(&job_sql);
    for id in &ids {
        jq = jq.bind(id);
    }
    for job in jq.fetch_all(&st.pool).await? {
        if matches!(job.status.as_str(), "submitted" | "printing") {
            if let Some(cups) = job.cups_job.as_deref().filter(|s| !s.trim().is_empty()) {
                crate::routes::print::cancel_cups(cups).await;
            }
        }
    }

    // 拼版/证件照任务可能同时引用多张作品。删掉其中一张后，transforms 按
    // 旧下标截断会让后面的照片套到前一张的微调，必须按剩余 ord 重算。
    #[derive(sqlx::FromRow)]
    struct SharedJob {
        id: String,
        item_id: Option<String>,
        transforms: Option<String>,
    }
    let shared_sql = format!(
        "SELECT DISTINCT j.id, j.item_id, j.transforms \
         FROM print_jobs j JOIN print_sheet_items si ON si.job_id = j.id \
         WHERE si.item_id IN ({marks})"
    );
    let mut sq = sqlx::query_as::<_, SharedJob>(&shared_sql);
    for id in &ids {
        sq = sq.bind(id);
    }
    let mut sheet_fixes: Vec<(String, String)> = Vec::new();
    for job in sq.fetch_all(&st.pool).await? {
        if job
            .item_id
            .as_deref()
            .map(|id| deleted.contains(id))
            .unwrap_or(false)
        {
            // 整个任务会随主体作品一起删除。
            continue;
        }
        let order: Vec<String> =
            sqlx::query_scalar("SELECT item_id FROM print_sheet_items WHERE job_id = ? ORDER BY ord")
                .bind(&job.id)
                .fetch_all(&st.pool)
                .await?;
        let mut ts: Vec<crate::routes::marker::PhotoTransform> = job
            .transforms
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        ts.resize_with(order.len(), || crate::routes::marker::PhotoTransform {
            rotate: None,
            scale: 1.0,
            x: 0.0,
            y: 0.0,
        });
        let kept: Vec<crate::routes::marker::PhotoTransform> = order
            .into_iter()
            .zip(ts)
            .filter(|(id, _)| !deleted.contains(id))
            .map(|(_, t)| t)
            .collect();
        if let Ok(s) = serde_json::to_string(&kept) {
            sheet_fixes.push((job.id, s));
        }
    }

    let mut tx = st.pool.begin().await?;

    // 未完成的转码/探测作业不再需要，标为 canceled（worker 只领取 queued）
    let jobs_sql = format!(
        "UPDATE jobs SET status = 'canceled', finished_at = ? \
         WHERE status IN ('queued','running') AND json_extract(payload, '$.itemId') IN ({marks})"
    );
    let mut jq = sqlx::query(&jobs_sql).bind(now());
    for id in &ids {
        jq = jq.bind(id);
    }
    jq.execute(&mut *tx).await?;

    // print_sheet_items / print_jobs 的外键没有 ON DELETE 级联，必须先清
    let sheet_sql = format!("DELETE FROM print_sheet_items WHERE item_id IN ({marks})");
    let mut sq = sqlx::query(&sheet_sql);
    for id in &ids {
        sq = sq.bind(id);
    }
    sq.execute(&mut *tx).await?;

    let print_sql = format!("DELETE FROM print_jobs WHERE item_id IN ({marks})");
    let mut pq = sqlx::query(&print_sql);
    for id in &ids {
        pq = pq.bind(id);
    }
    pq.execute(&mut *tx).await?;

    for (job_id, transforms) in &sheet_fixes {
        sqlx::query("UPDATE print_jobs SET transforms = ?, updated_at = ? WHERE id = ?")
            .bind(transforms)
            .bind(now())
            .bind(job_id)
            .execute(&mut *tx)
            .await?;
    }

    let items_sql = format!("DELETE FROM items WHERE id IN ({marks})");
    let mut iq = sqlx::query(&items_sql);
    for id in &ids {
        iq = iq.bind(id);
    }
    let removed = iq.execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;

    // 采集待删文件名（去重；只接受 safe_name，杜绝库里异常值造成路径穿越）
    let mut names: Vec<String> = Vec::new();
    for r in &rows {
        for n in [
            Some(r.image_name.as_str()),
            r.video_name.as_deref(),
            r.original_image_name.as_deref(),
            r.original_video_name.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(safe) = safe_name(n) {
                if !names.iter().any(|x| x == safe) {
                    names.push(safe.to_string());
                }
            }
        }
    }
    // 仍被其他作品引用的文件不能删（上传文件名本身是 UUID，正常不会共用）
    let mut removable: Vec<String> = Vec::new();
    for name in names {
        let used: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM items WHERE image_name=?1 OR video_name=?1 \
             OR original_image_name=?1 OR original_video_name=?1 LIMIT 1",
        )
        .bind(&name)
        .fetch_optional(&st.pool)
        .await?;
        if used.is_none() {
            removable.push(name);
        }
    }

    let item_ids = ids.clone();
    let media_dir = st.cfg.media_dir();
    let derived_dir = crate::routes::marker::derived_dir(&st);
    let tracear_dir = st.cfg.data_dir.join("derived").join("tracear");
    let (freed, failed) = tokio::task::spawn_blocking(move || {
        let mut freed = 0u64;
        let mut failed = 0u64;
        for name in &removable {
            let file = media_dir.join(name);
            if let Ok(md) = std::fs::metadata(&file) {
                if std::fs::remove_file(&file).is_ok() {
                    freed += md.len();
                } else {
                    failed += 1;
                }
            }
            // 缩略图缓存：media/.thumbs/<name>.w<width>.jpg
            if let Ok(rd) = std::fs::read_dir(media_dir.join(".thumbs")) {
                let prefix = format!("{name}.w");
                for entry in rd.flatten() {
                    let fname = entry.file_name().to_string_lossy().to_string();
                    if fname.starts_with(&prefix) && fname.ends_with(".jpg") {
                        if let Ok(md) = entry.metadata() {
                            if std::fs::remove_file(entry.path()).is_ok() {
                                freed += md.len();
                            } else {
                                failed += 1;
                            }
                        }
                    }
                }
            }
        }
        // 历史目标图缓存（已下线，仅清理旧文件）：derived/marker-<itemId>-*.png
        if let Ok(rd) = std::fs::read_dir(&derived_dir) {
            let prefixes: Vec<String> = item_ids.iter().map(|id| format!("marker-{id}-")).collect();
            for entry in rd.flatten() {
                let fname = entry.file_name().to_string_lossy().to_string();
                if prefixes.iter().any(|p| fname.starts_with(p)) {
                    if let Ok(md) = entry.metadata() {
                        if std::fs::remove_file(entry.path()).is_ok() {
                            freed += md.len();
                        } else {
                            failed += 1;
                        }
                    }
                }
            }
        }
        // TraceAR 目标图缓存：derived/tracear/tracear-<itemId>-*.tracear
        if let Ok(rd) = std::fs::read_dir(&tracear_dir) {
            let prefixes: Vec<String> =
                item_ids.iter().map(|id| format!("tracear-{id}-")).collect();
            for entry in rd.flatten() {
                let fname = entry.file_name().to_string_lossy().to_string();
                if prefixes.iter().any(|p| fname.starts_with(p)) {
                    if let Ok(md) = entry.metadata() {
                        if std::fs::remove_file(entry.path()).is_ok() {
                            freed += md.len();
                        } else {
                            failed += 1;
                        }
                    }
                }
            }
        }
        (freed, failed)
    })
    .await
    .unwrap_or((0, 0));
    if failed > 0 {
        tracing::warn!(failed, "清空回收站时部分文件删除失败，请检查数据目录权限");
    }

    crate::routes::auth::audit(
        &st,
        Some(&user.id),
        Some(&user.username),
        audit_action,
        "",
    )
    .await;

    Ok(Json(json!({ "removed": removed, "freedBytes": freed })))
}

#[derive(Deserialize)]
pub struct IdsReq {
    pub ids: Vec<String>,
}

/// Dedupe / trim / cap a multi-select id list.
fn clean_ids(ids: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for id in ids {
        let id = id.trim().to_string();
        if id.is_empty() || out.contains(&id) {
            continue;
        }
        out.push(id);
        if out.len() >= 500 {
            break;
        }
    }
    out
}

/// POST /api/v1/items/batch/trash —— 批量软删除（进回收站）。
pub async fn trash_selected(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<IdsReq>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let ids = clean_ids(req.ids);
    if ids.is_empty() {
        return Err(ApiError::BadRequest("没有选择作品".into()));
    }
    let marks = vec!["?"; ids.len()].join(",");
    let ts = now();
    let sql = format!(
        "UPDATE items SET deleted_at=?, updated_at=? \
         WHERE id IN ({marks}) AND deleted_at IS NULL AND owner_id=?"
    );
    let mut q = sqlx::query(&sql).bind(&ts).bind(&ts);
    for id in &ids {
        q = q.bind(id);
    }
    let n = q.bind(&user.id).execute(&st.pool).await?.rows_affected();
    crate::routes::auth::audit(&st, Some(&user.id), Some(&user.username), "item.trash.batch", "").await;
    Ok(Json(json!({ "ok": true, "count": n })))
}

/// POST /api/v1/items/batch/restore —— 批量从回收站恢复。
pub async fn restore_selected(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<IdsReq>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let ids = clean_ids(req.ids);
    if ids.is_empty() {
        return Err(ApiError::BadRequest("没有选择作品".into()));
    }
    let marks = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "UPDATE items SET deleted_at=NULL, updated_at=? \
         WHERE id IN ({marks}) AND deleted_at IS NOT NULL AND owner_id=?"
    );
    let mut q = sqlx::query(&sql).bind(now());
    for id in &ids {
        q = q.bind(id);
    }
    let n = q.bind(&user.id).execute(&st.pool).await?.rows_affected();
    crate::routes::auth::audit(&st, Some(&user.id), Some(&user.username), "item.restore.batch", "").await;
    Ok(Json(json!({ "ok": true, "count": n })))
}

/// POST /api/v1/items/trash/restore —— 恢复回收站里的全部作品。
pub async fn restore_all(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let n = sqlx::query(
        "UPDATE items SET deleted_at=NULL, updated_at=? WHERE owner_id=? AND deleted_at IS NOT NULL",
    )
    .bind(now())
    .bind(&user.id)
    .execute(&st.pool)
    .await?
    .rows_affected();
    crate::routes::auth::audit(&st, Some(&user.id), Some(&user.username), "item.restore_all", "").await;
    Ok(Json(json!({ "ok": true, "count": n })))
}

/// POST /api/v1/items/batch/purge —— 彻底删除选中的回收站作品。
pub async fn purge_selected(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<IdsReq>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    let ids = clean_ids(req.ids);
    if ids.is_empty() {
        return Err(ApiError::BadRequest("没有选择作品".into()));
    }
    purge_trashed(&st, &user, Some(ids), "item.purge").await
}
