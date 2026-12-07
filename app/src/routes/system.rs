//! 运维接口：存储用量、衍生缓存清理
//!
//! 容器磁盘上限 10 GB，`data/derived/` 里的拼版 / 边框 PNG 属于可再生缓存（历史 marker 缓存也会被清），
//! 长时间运行会累积（A4 300dpi 单张约 1~3 MB），因此提供：
//! - `GET  /api/v1/system/storage` 查看 media / derived / 数据库体积
//! - `POST /api/v1/system/cleanup` 清理过期衍生缓存（管理员）
//!
//! 后台 worker 另按固定周期自动清理一次，避免无人值守时堆满。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use axum::extract::State;
use axum::response::IntoResponse;
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::io::ReaderStream;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::AppState;

/// 递归统计目录体积（字节, 文件数）；目录不存在返回 (0,0)
fn dir_usage(root: &Path) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => stack.push(path),
                Ok(ft) if ft.is_file() => {
                    if let Ok(md) = entry.metadata() {
                        bytes += md.len();
                        files += 1;
                    }
                }
                _ => {}
            }
        }
    }
    (bytes, files)
}

/// 删除 `root` 下修改时间早于 `max_age` 的文件，返回 (删除数, 释放字节)
pub fn purge_older_than(root: &Path, max_age: Duration) -> (u64, u64) {
    let mut removed = 0u64;
    let mut freed = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let now = SystemTime::now();
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => stack.push(path),
                Ok(ft) if ft.is_file() => {
                    let Ok(md) = entry.metadata() else { continue };
                    let old = md
                        .modified()
                        .ok()
                        .and_then(|m| now.duration_since(m).ok())
                        .map(|age| age > max_age)
                        .unwrap_or(false);
                    if old && std::fs::remove_file(&path).is_ok() {
                        removed += 1;
                        freed += md.len();
                    }
                }
                _ => {}
            }
        }
    }
    (removed, freed)
}

pub fn derived_path(st: &AppState) -> PathBuf {
    st.cfg.data_dir.join("derived")
}

fn db_path(st: &AppState) -> PathBuf {
    st.cfg.data_dir.join("ar-portrait.db")
}

/// GET /api/v1/system/storage —— 仅管理员
pub async fn storage(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let media = st.cfg.media_dir();
    let derived = derived_path(&st);
    let db = db_path(&st);

    let (media_bytes, media_files) =
        tokio::task::spawn_blocking(move || dir_usage(&media)).await.unwrap_or((0, 0));
    let derived_r = derived.clone();
    let (derived_bytes, derived_files) =
        tokio::task::spawn_blocking(move || dir_usage(&derived_r)).await.unwrap_or((0, 0));
    let db_bytes = tokio::fs::metadata(&db).await.map(|m| m.len()).unwrap_or(0);

    let jobs: (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE status = 'queued'),
                COUNT(*) FILTER (WHERE status = 'failed'),
                COUNT(*) FILTER (WHERE status IN ('printing','submitted')) FROM print_jobs",
    )
    .fetch_one(&st.pool)
    .await?;

    Ok(Json(json!({
        "media": { "files": media_files, "bytes": media_bytes },
        "derived": { "files": derived_files, "bytes": derived_bytes },
        "database": { "bytes": db_bytes },
        "totalBytes": media_bytes + derived_bytes + db_bytes,
        "printJobs": { "queued": jobs.0, "failed": jobs.1, "active": jobs.2 },
        "containerLimitBytes": 10u64 * 1024 * 1024 * 1024,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReq {
    /// 保留天数，缺省 7；允许 0 表示只保留最近 1 小时
    pub keep_days: Option<u64>,
}

/// POST /api/v1/system/cleanup —— 清理衍生缓存（仅管理员）
pub async fn cleanup(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    body: Option<Json<CleanupReq>>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let keep_days = body.and_then(|b| b.0.keep_days).unwrap_or(7).min(90);
    let max_age = if keep_days == 0 {
        Duration::from_secs(3600)
    } else {
        Duration::from_secs(keep_days * 86_400)
    };

    let dir = derived_path(&st);
    let (removed, freed) = tokio::task::spawn_blocking(move || purge_older_than(&dir, max_age))
        .await
        .unwrap_or((0, 0));
    let (left_bytes, left_files) =
        tokio::task::spawn_blocking({
            let dir = derived_path(&st);
            move || dir_usage(&dir)
        })
        .await
        .unwrap_or((0, 0));

    tracing::info!(removed, freed, "衍生缓存清理完成");
    Ok(Json(json!({
        "removed": removed,
        "freedBytes": freed,
        "remaining": { "files": left_files, "bytes": left_bytes },
    })))
}

/// 后台定时清理：保留天数读 `settings.cleanup_keep_days`（0 = 关闭自动清理），缺省 7 天
///
/// 每轮 tick 重新读设置，改完设置最多 6 小时生效，不需要重启。
pub fn spawn_janitor(st: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(6 * 3600));
        loop {
            ticker.tick().await;
            let days = cleanup_keep_days(&st).await.min(90);
            if days == 0 {
                // 只关闭衍生缓存清理；会话/作业/审计/tmp 回收仍必须执行。
                tracing::debug!("cleanup_keep_days=0，跳过衍生缓存自动清理");
            } else {
                let dir = derived_path(&st);
                let max_age = Duration::from_secs(days * 86_400);
                let res = tokio::task::spawn_blocking(move || purge_older_than(&dir, max_age)).await;
                match res {
                    Ok((removed, freed)) if removed > 0 => {
                        tracing::info!(days, removed, freed, "衍生缓存自动清理");
                    }
                    Err(e) => tracing::warn!(error = %e, "衍生缓存清理任务失败"),
                    _ => {}
                }
            }

            // 过期会话：不必等本人下一次访问才删。
            let expired = sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
                .bind(now())
                .execute(&st.pool)
                .await
                .map(|r| r.rows_affected())
                .unwrap_or(0);
            // 完成态作业保留 30 天；审计保留 180 天。失败/取消的作业同样进入回收。
            let job_cutoff = utc_days_ago(30);
            let jobs = sqlx::query(
                "DELETE FROM jobs WHERE status IN ('done','failed','canceled') \
                 AND COALESCE(finished_at, created_at) < ?",
            )
            .bind(&job_cutoff)
            .execute(&st.pool)
            .await
            .map(|r| r.rows_affected())
            .unwrap_or(0);
            let audit_cutoff = utc_days_ago(180);
            let audits = sqlx::query("DELETE FROM audit_log WHERE at < ?")
                .bind(&audit_cutoff)
                .execute(&st.pool)
                .await
                .map(|r| r.rows_affected())
                .unwrap_or(0);
            if expired + jobs + audits > 0 {
                tracing::info!(expired, jobs, audits, "会话/作业/审计过期回收");
            }

            // 崩溃残留的上传分片、motion/tc/thumb 临时文件：超过 2 天即清。
            let tmp = st.cfg.tmp_dir();
            let _ = tokio::task::spawn_blocking(move || {
                purge_older_than(&tmp, Duration::from_secs(2 * 86_400))
            })
            .await;
        }
    });
}

/// 以 UTC RFC3339 返回 N 天前，供 SQL 文本时间列比较。
fn utc_days_ago(days: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// 衍生缓存保留天数：0 = 关闭自动清理，1..=90 生效，缺省 7
///
/// 自动清理与 Web 里的默认值共用这一处读取，避免两边各写一份缺省值。
pub async fn cleanup_keep_days(st: &AppState) -> u64 {
    get_setting(st, "cleanup_keep_days")
        .await
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(7)
}

/// GET /api/v1/system/overview —— 概览：版本、运行时长、计数、容量（仅管理员）
pub async fn overview(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let count = |sql: &'static str| {
        let pool = st.pool.clone();
        async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&pool).await.unwrap_or(0) }
    };
    let users = count("SELECT COUNT(*) FROM users").await;
    let disabled_users = count("SELECT COUNT(*) FROM users WHERE disabled=1").await;
    let items = count("SELECT COUNT(*) FROM items").await;
    let families = count("SELECT COUNT(*) FROM families").await;
    let shares = count("SELECT COUNT(*) FROM share_links").await;
    // 概览只统计仍未过期的会话，避免过期记录长期虚增。
    let sessions = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sessions WHERE expires_at > ?")
        .bind(now())
        .fetch_one(&st.pool)
        .await
        .unwrap_or(0);

    let db = tokio::fs::metadata(db_path(&st)).await.map(|m| m.len()).unwrap_or(0);
    let uptime = st.started.elapsed().as_secs();
    let version = env!("CARGO_PKG_VERSION").to_string();
    let (backup_bytes, backup_files) = backups_usage(&st);

    Ok(Json(json!({
        "version": version,
        "uptimeSeconds": uptime,
        "buildVersion": version,
        "backups": { "files": backup_files, "bytes": backup_bytes },
        "dataDir": st.cfg.data_dir,
        "mediaDir": st.cfg.media_dir(),
        "dbBytes": db,
        "counts": {
            "users": users,
            "disabledUsers": disabled_users,
            "items": items,
            "families": families,
            "shares": shares,
            "sessions": sessions,
        },
        "printBackend": st.cfg.print_backend,
        "printerEnvHost": st.cfg.printer_host,
    })))
}

/// POST /api/v1/system/vacuum —— SQLite 压缩整理（仅管理员）
pub async fn vacuum(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let before = tokio::fs::metadata(db_path(&st)).await.map(|m| m.len()).unwrap_or(0);
    sqlx::query("VACUUM").execute(&st.pool).await?;
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)").execute(&st.pool).await?;
    let after = tokio::fs::metadata(db_path(&st)).await.map(|m| m.len()).unwrap_or(0);
    tracing::info!(before, after, "数据库已整理");
    Ok(Json(json!({
        "ok": true,
        "beforeBytes": before,
        "afterBytes": after,
        "savedBytes": before.saturating_sub(after),
    })))
}

/// GET /api/v1/system/integrity —— 数据库完整性 + 外键检查（仅管理员）
pub async fn integrity(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let quick: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(&st.pool)
        .await
        .unwrap_or_else(|_| "unknown".into());
    let fk: Vec<String> = sqlx::query_scalar("PRAGMA foreign_key_check")
        .fetch_all(&st.pool)
        .await
        .unwrap_or_default();
    Ok(Json(json!({
        "quickCheck": quick,
        "ok": quick.eq_ignore_ascii_case("ok") && fk.is_empty(),
        "foreignKeyIssues": fk.len(),
    })))
}

/// 读取设置项（不存在返回 None）
pub async fn get_setting(st: &AppState, key: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key=?1")
        .bind(key)
        .fetch_optional(&st.pool)
        .await
        .ok()
        .flatten()
}

async fn set_setting(st: &AppState, key: &str, value: &str) -> ApiResult<()> {
    sqlx::query(
        "INSERT INTO settings (key,value,updated_at) VALUES (?1,?2,?3)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
    )
    .bind(key)
    .bind(value)
    .bind(crate::error::now())
    .execute(&st.pool)
    .await?;
    Ok(())
}

/// GET /api/v1/system/settings —— 打印/保留期等运行参数（仅管理员）
pub async fn settings(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let media = crate::routes::printers::default_media(&st).await;
    let keep = cleanup_keep_days(&st).await;
    Ok(Json(json!({
        "printMediaDefault": media,
        "printMarginMm": print_margin(&st).await,
        "printQuality": print_quality(&st).await,
        "printColorMode": print_color_mode(&st).await,
        "printMediaType": print_media_type(&st).await,
        "cleanupKeepDays": keep,
        "printBackend": st.cfg.print_backend,
        "uploadLimitMb": st.cfg.max_upload_mb,
        "containerLimitBytes": 10u64 * 1024 * 1024 * 1024,
    })))
}

async fn print_margin(st: &AppState) -> i64 {
    crate::routes::print::clean_margin(
        get_setting(st, "print_margin_mm")
            .await
            .and_then(|v| v.parse::<i64>().ok()),
    )
}
async fn print_quality(st: &AppState) -> String {
    crate::routes::print::clean_quality(get_setting(st, "print_quality").await.as_deref())
}
async fn print_color_mode(st: &AppState) -> String {
    crate::routes::print::clean_color_mode(get_setting(st, "print_color_mode").await.as_deref())
}
async fn print_media_type(st: &AppState) -> String {
    crate::routes::print::clean_media_type(get_setting(st, "print_media_type").await.as_deref())
}

/// GET /api/v1/print-defaults —— 所有登录用户可读的打印默认值（相册预览用）
pub async fn print_defaults(
    State(st): State<AppState>,
    _user: AuthUser,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!({
        "printMediaDefault": crate::routes::printers::default_media(&st).await,
        "printMarginMm": print_margin(&st).await,
        "printQuality": print_quality(&st).await,
        "printColorMode": print_color_mode(&st).await,
        "printMediaType": print_media_type(&st).await,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsReq {
    pub print_media_default: Option<String>,
    pub print_margin_mm: Option<i64>,
    pub print_quality: Option<String>,
    pub print_color_mode: Option<String>,
    pub print_media_type: Option<String>,
    pub cleanup_keep_days: Option<u64>,
}

/// PUT /api/v1/system/settings —— 改运行参数（仅管理员）
pub async fn put_settings(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(body): Json<SettingsReq>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    if let Some(m) = body.print_media_default.as_deref() {
        let m = crate::routes::marker::clean_paper(Some(m));
        set_setting(&st, "print_media_default", &m).await?;
    }
    if let Some(m) = body.print_margin_mm {
        let v = crate::routes::print::clean_margin(Some(m));
        set_setting(&st, "print_margin_mm", &v.to_string()).await?;
    }
    if let Some(q) = body.print_quality.as_deref() {
        let v = crate::routes::print::clean_quality(Some(q));
        set_setting(&st, "print_quality", &v).await?;
    }
    if let Some(c) = body.print_color_mode.as_deref() {
        let v = crate::routes::print::clean_color_mode(Some(c));
        set_setting(&st, "print_color_mode", &v).await?;
    }
    if let Some(m) = body.print_media_type.as_deref() {
        let v = crate::routes::print::clean_media_type(Some(m));
        set_setting(&st, "print_media_type", &v).await?;
    }
    if let Some(d) = body.cleanup_keep_days {
        let d = d.min(90);
        set_setting(&st, "cleanup_keep_days", &d.to_string()).await?;
    }
    settings(State(st), user).await
}

/// GET /api/v1/system/network —— 当前 HTTP/HTTPS 监听与证书状态（仅管理员）
pub async fn network(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let cert = st.cfg.tls_cert.as_ref();
    let key = st.cfg.tls_key.as_ref();
    Ok(Json(json!({
        "httpPort": st.cfg.port,
        "httpsPort": st.cfg.tls_port,
        "httpsActive": st.tls_active,
        "httpsConfigured": st.cfg.tls_enabled(),
        "certPath": cert.map(|p| p.display().to_string()),
        "keyPath": key.map(|p| p.display().to_string()),
        "certPresent": cert.map(|p| p.is_file()).unwrap_or(false),
        "keyPresent": key.map(|p| p.is_file()).unwrap_or(false),
        "publicUrl": st.cfg.public_url,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TlsReq {
    pub cert: String,
    pub key: String,
}

/// POST /api/v1/system/tls —— 上传 PEM 证书链与私钥（仅管理员）
///
/// 先写临时文件并做一次完整校验（证书/私钥可解析且配对），通过后再原子替换。
/// 只写固定路径，不接受客户端指定文件名；写完后需要重启进程才会监听 HTTPS。
pub async fn upload_tls(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(body): Json<TlsReq>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    if body.cert.len() > 512 * 1024 || body.key.len() > 512 * 1024 {
        return Err(ApiError::BadRequest("证书或私钥文件过大（上限 512 KiB）".into()));
    }
    if !body.cert.contains("BEGIN CERTIFICATE") || !body.key.contains("PRIVATE KEY") {
        return Err(ApiError::BadRequest(
            "内容不像 PEM：证书需包含 BEGIN CERTIFICATE，私钥需包含 PRIVATE KEY".into(),
        ));
    }

    let cert_path = st
        .cfg
        .tls_cert
        .clone()
        .ok_or_else(|| ApiError::BadRequest("未配置证书路径".into()))?;
    let key_path = st
        .cfg
        .tls_key
        .clone()
        .ok_or_else(|| ApiError::BadRequest("未配置私钥路径".into()))?;
    let cert = body.cert;
    let key = body.key;
    // 文件读写与 PEM 解析都是阻塞操作，不能占着 Tokio worker。
    tokio::task::spawn_blocking(move || -> ApiResult<()> {
        let cert_dir = cert_path
            .parent()
            .ok_or_else(|| ApiError::BadRequest("证书路径非法".into()))?
            .to_path_buf();
        let key_dir = key_path
            .parent()
            .ok_or_else(|| ApiError::BadRequest("私钥路径非法".into()))?
            .to_path_buf();
        std::fs::create_dir_all(&cert_dir)
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("创建证书目录失败：{e}")))?;
        std::fs::create_dir_all(&key_dir)
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("创建私钥目录失败：{e}")))?;

        let stem = uuid::Uuid::new_v4().to_string();
        // 临时文件必须和目标在同一个目录：跨文件系统 rename 会 EXDEV。
        let tmp_cert = cert_dir.join(format!(".cert-{stem}.pem"));
        let tmp_key = key_dir.join(format!(".key-{stem}.pem"));
        let cleanup = |a: &Path, b: &Path| {
            let _ = std::fs::remove_file(a);
            let _ = std::fs::remove_file(b);
        };
        if let Err(e) = std::fs::write(&tmp_cert, cert.as_bytes()) {
            cleanup(&tmp_cert, &tmp_key);
            return Err(ApiError::Internal(anyhow::anyhow!("写证书失败：{e}")));
        }
        if let Err(e) = std::fs::write(&tmp_key, key.as_bytes()) {
            cleanup(&tmp_cert, &tmp_key);
            return Err(ApiError::Internal(anyhow::anyhow!("写私钥失败：{e}")));
        }
        if let Err(e) = crate::tls::load_tls(&tmp_cert, &tmp_key) {
            cleanup(&tmp_cert, &tmp_key);
            return Err(ApiError::BadRequest(format!("证书校验失败：{e}")));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp_key, std::fs::Permissions::from_mode(0o600));
            let _ = std::fs::set_permissions(&tmp_cert, std::fs::Permissions::from_mode(0o644));
        }
        // 两次 rename 不是原子的；先记住旧证书，私钥替换失败时把证书回滚，
        // 避免留下“新证书 + 旧私钥”导致下次启动 TLS 直接加载失败。
        let old_cert = std::fs::read(&cert_path).ok();
        if let Err(e) = std::fs::rename(&tmp_cert, &cert_path) {
            cleanup(&tmp_cert, &tmp_key);
            return Err(ApiError::Internal(anyhow::anyhow!("保存证书失败：{e}")));
        }
        if let Err(e) = std::fs::rename(&tmp_key, &key_path) {
            match old_cert {
                Some(bytes) => {
                    let _ = std::fs::write(&cert_path, bytes);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(
                            &cert_path,
                            std::fs::Permissions::from_mode(0o644),
                        );
                    }
                }
                None => {
                    let _ = std::fs::remove_file(&cert_path);
                }
            }
            cleanup(&tmp_cert, &tmp_key);
            return Err(ApiError::Internal(anyhow::anyhow!("保存私钥失败：{e}")));
        }
        Ok(())
    })
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("证书保存任务失败：{e}")))??;
    tracing::info!(by = %user.username, "TLS 证书已更新，等待重启生效");
    Ok(Json(json!({
        "ok": true,
        "restartRequired": true,
        "httpsPort": st.cfg.tls_port,
        "message": "证书已保存。重启服务后 HTTPS 端口生效。",
    })))
}

/// 自动备份保留份数；超过后按修改时间删除最旧的。
const BACKUP_KEEP: usize = 10;

/// POST /api/v1/system/backup —— 复制数据库到 backups/，返回备份文件名（仅管理员）
pub async fn backup(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let dir = st.cfg.data_dir.join("backups");
    tokio::fs::create_dir_all(&dir).await.ok();
    let stamp = crate::error::now().replace(['-', ':', ' '], "").replace('T', "-");
    let name = format!("ar-portrait-{stamp}.db");
    let dst = dir.join(&name);
    // SQLite 在线备份：VACUUM INTO 生成一致快照，不影响读写
    sqlx::query("VACUUM INTO ?1")
        .bind(dst.to_string_lossy().to_string())
        .execute(&st.pool)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("备份失败：{e}")))?;
    let bytes = tokio::fs::metadata(&dst).await.map(|m| m.len()).unwrap_or(0);
    // 备份保留最近 10 份，避免容器磁盘被旧快照填满。
    let mut old = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let n = e.file_name().to_string_lossy().to_string();
            if !n.ends_with(".db") {
                continue;
            }
            if let Ok(md) = e.metadata().await {
                old.push((md.modified().unwrap_or(SystemTime::UNIX_EPOCH), e.path()));
            }
        }
    }
    old.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    for (_, path) in old.into_iter().skip(BACKUP_KEEP) {
        let _ = tokio::fs::remove_file(&path).await;
    }
    tracing::info!(%name, bytes, by = %user.username, "数据库备份");
    Ok(Json(json!({ "ok": true, "name": name, "bytes": bytes })))
}

/// 备份目录用量（供 storage 展示）
pub fn backups_usage(st: &AppState) -> (u64, u64) {
    dir_usage(&st.cfg.data_dir.join("backups"))
}

/// GET /api/v1/system/backups —— 列出已有备份（仅管理员）
pub async fn backups_list(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let dir = st.cfg.data_dir.join("backups");
    let mut out: Vec<Value> = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.ends_with(".db") {
                continue;
            }
            let meta = e.metadata().await.ok();
            out.push(json!({
                "name": name,
                "bytes": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                "modifiedAt": meta
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            }));
        }
    }
    out.sort_by(|a, b| b["modifiedAt"].as_u64().cmp(&a["modifiedAt"].as_u64()));
    Ok(Json(json!({ "backups": out })))
}

/// DELETE /api/v1/system/backups/{name} —— 删除备份文件（仅管理员）
pub async fn backup_delete(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> ApiResult<Json<Value>> {
    auth::check_csrf(&user, &headers)?;
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    if name.contains('/') || name.contains("..") || !name.ends_with(".db") {
        return Err(ApiError::BadRequest("非法的备份文件名".into()));
    }
    let path = st.cfg.data_dir.join("backups").join(&name);
    match tokio::fs::remove_file(&path).await {
        Ok(()) => {
            tracing::warn!(by = %user.username, file = %name, "备份文件已删除");
            Ok(Json(json!({ "ok": true })))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(ApiError::NotFound("备份文件不存在".into()))
        }
        Err(e) => Err(ApiError::Internal(anyhow::anyhow!("删除备份失败：{e}"))),
    }
}

/// GET /api/v1/system/backups/{name} —— 下载备份文件（仅管理员）
pub async fn backup_download(
    State(st): State<AppState>,
    user: AuthUser,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> ApiResult<axum::response::Response> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden);
    }
    if name.contains('/') || name.contains("..") || !name.ends_with(".db") {
        return Err(ApiError::BadRequest("非法的备份文件名".into()));
    }
    let path = st.cfg.data_dir.join("backups").join(&name);
    // 流式输出：备份可能远大于内存，不能先 read 成 Vec 再回包。
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::NotFound("备份文件不存在".into()))?;
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let stream = ReaderStream::new(file);
    Ok(axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
        .header(axum::http::header::CONTENT_LENGTH, len.to_string())
        .header(
            axum::http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .body(axum::body::Body::from_stream(stream))
        .unwrap_or_else(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response()))
}
