use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Mutex, OnceLock};

use axum::extract::{ConnectInfo, State};
use axum::http::header::{ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::AppState;

#[derive(Deserialize)]
pub struct LoginReq {
    pub username: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct UserDto {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub role: String,
}

impl From<&AuthUser> for UserDto {
    fn from(u: &AuthUser) -> Self {
        Self {
            id: u.id.clone(),
            username: u.username.clone(),
            display_name: u.display_name.clone(),
            role: u.role.clone(),
        }
    }
}

/// 简易登录限速：同一来源 5 分钟内最多 5 次失败
fn failures() -> &'static Mutex<HashMap<String, Vec<i64>>> {
    static F: OnceLock<Mutex<HashMap<String, Vec<i64>>>> = OnceLock::new();
    F.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 失败计数上限：key 里有 username 维度，暴力尝试会不断产生新 key，
/// 必须设上限并淘汰过期项，否则进程内存会被慢慢吃光。
const MAX_KEYS: usize = 20_000;

fn too_many(key: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut map = failures().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > MAX_KEYS {
        map.retain(|_, v| v.last().map(|t| now - *t < 300).unwrap_or(false));
        if map.len() > MAX_KEYS {
            map.clear();
        }
    }
    let list = map.entry(key.to_string()).or_default();
    list.retain(|t| now - *t < 300);
    list.len() >= 5
}

fn too_many_ip(key: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut map = failures().lock().unwrap_or_else(|e| e.into_inner());
    let list = map.entry(key.to_string()).or_default();
    list.retain(|t| now - *t < 300);
    list.len() >= 20
}

fn record_failure(key: &str) {
    let now = chrono::Utc::now().timestamp();
    let mut map = failures().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key.to_string()).or_default().push(now);
}

fn clear_failures(key: &str) {
    let mut map = failures().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(key);
}

fn client_ip(headers: &HeaderMap, peer: SocketAddr, trust_proxy: bool) -> String {
    if trust_proxy {
        // NPM 会写入 X-Real-IP；XFF 取「最后一跳」（反向代理追加，客户端伪造的首段不可信）
        if let Some(v) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
            let v = v.trim();
            if !v.is_empty() {
                return v.to_string();
            }
        }
        if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(last) = v.split(',').map(|s| s.trim()).rfind(|s| !s.is_empty()) {
                return last.to_string();
            }
        }
    }
    peer.ip().to_string()
}

/// 登录：校验账号密码 → 建会话 → 下发 HttpOnly Cookie
pub async fn login(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> ApiResult<impl IntoResponse> {
    // 若请求带 Origin，则必须与"实际访问这个服务的 Host"或配置的对外地址同源，
    // 降低 CSRF 风险。只比较 AR_PUBLIC_URL 会导致从局域网 IP/127.0.0.1 打开页面
    // 时登录 POST 403；同源判断应以浏览器实际使用的 Host 为准。
    if let Some(origin) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) {
        let host_of = |u: &str| {
            let mut h = u
                .split("://")
                .nth(1)
                .unwrap_or(u)
                .split('/')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            // Origin 省略默认端口、Host 可能带默认端口；归一化后再比较。
            for suffix in [":80", ":443"] {
                if h.ends_with(suffix) {
                    h.truncate(h.len() - suffix.len());
                    break;
                }
            }
            h
        };
        let origin_host = host_of(origin);
        let request_host = headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(host_of)
            .unwrap_or_default();
        let public_host = st
            .cfg
            .public_url
            .as_deref()
            .map(host_of)
            .unwrap_or_default();
        if origin_host != request_host && origin_host != public_host {
            return Err(ApiError::Forbidden);
        }
    }

    let username = req.username.trim().to_string();
    if username.is_empty() || req.password.is_empty() {
        return Err(ApiError::BadRequest("请输入账号和密码".into()));
    }
    // 长度上限：避免超长字符串进 argon2（1MB body 上限内的极端输入会白烧 CPU）
    if username.chars().count() > 64 || req.password.chars().count() > 200 {
        return Err(ApiError::BadRequest("账号或密码过长".into()));
    }

    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let key = format!("{ip}:{username}");
    // 双维度限速：单账号 5 次/5 分钟，同一来源 IP 20 次/5 分钟（防止换账号撞库）
    let ip_key = format!("ip:{ip}");
    if too_many(&key) || too_many_ip(&ip_key) {
        return Err(ApiError::TooMany);
    }

    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        username: String,
        display_name: String,
        role: String,
        password_hash: String,
        password_algo: String,
        salt: Option<String>,
        disabled: i64,
    }

    let row: Option<Row> = sqlx::query_as(
        r#"SELECT id, username, display_name, role, password_hash, password_algo, salt, disabled
           FROM users WHERE username = ?"#,
    )
    .bind(&username)
    .fetch_optional(&st.pool)
    .await?;

    let Some(row) = row else {
        // 用户不存在也跑一次等价代价的 Argon2，削弱“查无此人立即返回”的时间侧信道。
        let _ = tokio::task::spawn_blocking(|| {
            let _ = crate::auth::hash_password("ar-portrait-timing-dummy");
        })
        .await;
        record_failure(&key);
        record_failure(&ip_key);
        return Err(ApiError::InvalidCredentials);
    };
    if row.disabled != 0 {
        let _ = tokio::task::spawn_blocking(|| {
            let _ = crate::auth::hash_password("ar-portrait-timing-dummy");
        })
        .await;
        record_failure(&key);
        record_failure(&ip_key);
        return Err(ApiError::InvalidCredentials);
    }

    let algo = row.password_algo.clone();
    let hash = row.password_hash.clone();
    let salt = row.salt.clone();
    let password = req.password.clone();
    let ok = tokio::task::spawn_blocking(move || {
        auth::verify_password(&algo, &hash, salt.as_deref(), &password)
    })
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;

    if !ok {
        record_failure(&key);
        record_failure(&ip_key);
        return Err(ApiError::InvalidCredentials);
    }
    clear_failures(&key);

    // 旧 scrypt 账号首次登录成功后透明升级为 argon2id
    if row.password_algo == "scrypt" {
        let new_hash = auth::hash_password(&req.password)?;
        let _ = sqlx::query(
            "UPDATE users SET password_hash = ?, password_algo = 'argon2id', salt = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(&new_hash)
        .bind(now())
        .bind(&row.id)
        .execute(&st.pool)
        .await;
    }

    let token = auth::random_token();
    let session_id = uuid::Uuid::new_v4().to_string();
    let csrf = auth::random_token();
    let created = now();
    let expires = (chrono::Utc::now() + chrono::Duration::days(st.cfg.session_days))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    sqlx::query(
        r#"INSERT INTO sessions (id, user_id, token_hash, csrf_token, ip, user_agent, expires_at, last_seen_at, created_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(&session_id)
    .bind(&row.id)
    .bind(auth::sha256_hex(token.as_bytes()))
    .bind(&csrf)
    .bind(&ip)
    .bind(headers.get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()))
    .bind(&expires)
    .bind(&created)
    .bind(&created)
    .execute(&st.pool)
    .await?;

    sqlx::query("UPDATE users SET last_login_at = ?, updated_at = ? WHERE id = ?")
        .bind(&created)
        .bind(&created)
        .bind(&row.id)
        .execute(&st.pool)
        .await?;

    audit(&st, Some(&row.id), Some(&row.username), "auth.login", &ip).await;

    let body = json!({
        "user": { "id": row.id, "username": row.username, "display_name": row.display_name, "role": row.role },
        "csrfToken": csrf,
        "expiresAt": expires,
    });
    Ok((
        StatusCode::OK,
        [(
            SET_COOKIE,
            auth::session_cookie(
                &token,
                st.cfg.session_days,
                auth::request_is_https(&st.cfg, &headers),
            ),
        )],
        Json(body),
    ))
}

pub async fn logout(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    auth::check_csrf(&user, &headers)?;
    sqlx::query("DELETE FROM sessions WHERE id = ?")
        .bind(&user.session_id)
        .execute(&st.pool)
        .await?;
    audit(&st, Some(&user.id), Some(&user.username), "auth.logout", "").await;
    Ok((
        StatusCode::OK,
        [(
            SET_COOKIE,
            auth::clear_cookie(auth::request_is_https(&st.cfg, &headers)),
        )],
        Json(json!({ "ok": true })),
    ))
}

pub async fn me(user: AuthUser) -> Json<serde_json::Value> {
    Json(json!({
        "user": UserDto::from(&user),
        "csrfToken": user.csrf_token,
    }))
}

/// 改密：校验旧密码后更新，并清理其他会话
#[derive(Deserialize)]
pub struct ChangePasswordReq {
    pub old_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordReq>,
) -> ApiResult<Json<serde_json::Value>> {
    auth::check_csrf(&user, &headers)?;
    if req.new_password.chars().count() < 8 {
        return Err(ApiError::BadRequest("新密码至少 8 位".into()));
    }
    if req.new_password.chars().count() > 200 {
        return Err(ApiError::BadRequest("新密码过长".into()));
    }

    #[derive(sqlx::FromRow)]
    struct Row {
        password_hash: String,
        password_algo: String,
        salt: Option<String>,
    }
    let row: Row =
        sqlx::query_as("SELECT password_hash, password_algo, salt FROM users WHERE id = ?")
            .bind(&user.id)
            .fetch_one(&st.pool)
            .await?;

    let (algo, hash, salt) = (row.password_algo, row.password_hash, row.salt);
    let old = req.old_password.clone();
    let ok = tokio::task::spawn_blocking(move || {
        auth::verify_password(&algo, &hash, salt.as_deref(), &old)
    })
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;
    if !ok {
        return Err(ApiError::BadRequest("原密码不正确".into()));
    }

    let new_password = req.new_password;
    let new_hash = tokio::task::spawn_blocking(move || auth::hash_password(&new_password))
        .await
        .map_err(|e| ApiError::Internal(e.into()))??;
    sqlx::query(
        "UPDATE users SET password_hash = ?, password_algo = 'argon2id', salt = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(&new_hash)
    .bind(now())
    .bind(&user.id)
    .execute(&st.pool)
    .await?;

    sqlx::query("DELETE FROM sessions WHERE user_id = ? AND id <> ?")
        .bind(&user.id)
        .bind(&user.session_id)
        .execute(&st.pool)
        .await?;

    audit(
        &st,
        Some(&user.id),
        Some(&user.username),
        "auth.change_password",
        "",
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub async fn audit(
    st: &AppState,
    actor_id: Option<&str>,
    actor_name: Option<&str>,
    action: &str,
    ip: &str,
) {
    let _ = sqlx::query(
        "INSERT INTO audit_log (at, actor_id, actor_name, action, ip) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(now())
    .bind(actor_id)
    .bind(actor_name)
    .bind(action)
    .bind(if ip.is_empty() { None } else { Some(ip) })
    .execute(&st.pool)
    .await;
}

/// 首次启动引导：库内无用户时创建 admin，密码取 AR_ADMIN_PASSWORD，否则随机生成并打印到日志
pub async fn bootstrap_admin(st: &AppState) -> anyhow::Result<()> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&st.pool)
        .await?;
    if count > 0 {
        return Ok(());
    }

    let (password, generated) = match std::env::var("AR_ADMIN_PASSWORD") {
        Ok(p) => {
            // 长度判断与最终入库必须用同一个串：先 trim 掉环境变量常见的首尾空白，
            // 再按字符数（不是字节数）要求至少 8 位。
            let p = p.trim().to_string();
            if p.chars().count() >= 8 {
                (p, false)
            } else {
                let mut raw = [0u8; 9];
                rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
                (hex::encode(raw)[..12].to_string(), true)
            }
        }
        _ => {
            let mut raw = [0u8; 9];
            rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
            (hex::encode(raw)[..12].to_string(), true)
        }
    };

    let hash = auth::hash_password(&password)?;
    let ts = now();
    sqlx::query(
        r#"INSERT INTO users (id, username, display_name, role, password_hash, password_algo, created_at, updated_at)
           VALUES (?, 'admin', '管理员', 'admin', ?, 'argon2id', ?, ?)"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&hash)
    .bind(&ts)
    .bind(&ts)
    .execute(&st.pool)
    .await?;

    if generated {
        // 不把明文密码打进日志（日志会被采集/转发）。写到 0600 一次性文件，登录后删除。
        let path = st.cfg.data_dir.join("initial-admin-password");
        let write = || -> std::io::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&path)?;
            use std::io::Write;
            writeln!(f, "{password}")?;
            f.sync_all()
        };
        if write().is_ok() {
            tracing::warn!(
                username = "admin",
                path = %path.display(),
                "已创建初始管理员账号，密码写入上述 0600 文件；登录后请删除该文件并修改密码"
            );
        } else {
            tracing::warn!(username = "admin", password = %password, "已创建初始管理员账号，请登录后立即修改密码（密码文件写入失败，只能打印一次）");
        }
    } else {
        tracing::info!(
            username = "admin",
            "已创建初始管理员账号（密码取自 AR_ADMIN_PASSWORD）"
        );
    }
    Ok(())
}
