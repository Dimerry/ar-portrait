use argon2::password_hash::{rand_core::OsRng as ArgonOsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::http::HeaderMap;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::error::{now, ApiError, ApiResult};
use crate::AppState;

/// 本次请求是否真的走 HTTPS —— 决定 Cookie 要不要加 Secure。
///
/// 历史实现按 `AR_PUBLIC_URL` 的 scheme 一刀切：配了 https 之后，从内网 http 访问时
/// 浏览器会直接丢弃带 Secure 的 Cookie，表现是「登录接口 200，但页面仍是未登录」。
///
/// `AR_TRUST_PROXY=true` 时该头完全由客户端可控，必须确保反向代理会覆盖而不是透传
/// `X-Forwarded-Proto`；否则攻击者可伪造 `https` 影响 Cookie 的 Secure 属性。
pub fn request_is_https(cfg: &crate::config::Config, headers: &HeaderMap) -> bool {
    // 反代终结 TLS：只看反代传的 X-Forwarded-Proto，且必须显式信任反代
    if cfg.trust_proxy {
        if let Some(v) = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
        {
            if let Some(first) = v.split(',').next() {
                // 反代明确说是 http 时不能落回“公网 URL 是 https”的判断，
                // 否则内网 http 访问会拿到 Secure cookie。
                return first.trim().eq_ignore_ascii_case("https");
            }
        }
    }
    // 内置双监听：HTTP 8090 / HTTPS 8091 同时存在，
    // 不能再按「启用了 TLS」一刀切，否则 8090 的登录 Cookie 会被加上 Secure 而失效。
    if cfg.tls_enabled() {
        if let Some(host) = headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok())
        {
            if host.ends_with(&format!(":{}", cfg.tls_port)) || host.ends_with(":443") {
                return true;
            }
            if host.ends_with(&format!(":{}", cfg.port)) {
                return false;
            }
        }
    }
    // 反代通常把 Host 改成不带端口的域名（443 由 NPM/nginx 终结）。
    // 这时按公网 URL 的 scheme 判断；直连 8090/8091 已在上面带端口分支返回。
    if let Some(host) = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
    {
        // 反代可能保留公网端口（如 :19832）；先和 AR_PUBLIC_URL 的
        // authority 做精确匹配，避免 443 以外端口的 HTTPS 登录拿不到 Secure。
        if let Some(auth) = cfg.public_url.as_deref().and_then(|u| {
            u.strip_prefix("https://")
                .map(|rest| rest.split('/').next().unwrap_or(""))
        }) {
            if !auth.is_empty() && host.eq_ignore_ascii_case(auth) {
                return true;
            }
        }
        let has_port = host
            .rsplit_once(':')
            .map(|(_, p)| p.parse::<u16>().is_ok())
            .unwrap_or(false);
        if !has_port
            && cfg
                .public_url
                .as_deref()
                .map(|u| u.starts_with("https://"))
                .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

pub const COOKIE_NAME: &str = "ar_sid";
pub const CSRF_HEADER: &str = "x-csrf-token";

/// 已认证用户 + 当前会话
#[derive(Debug, Clone)]
pub struct AuthUser {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub session_id: String,
    pub csrf_token: String,
}

impl AuthUser {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    raw.split(';')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| k.trim() == name)
        .map(|(_, v)| v.trim())
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

/// 32 字节随机 token（hex 编码）
pub fn random_token() -> String {
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

/// 从 Cookie 或 Authorization: Bearer 中取出明文会话 token
pub fn extract_token(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = cookie_value(headers, COOKIE_NAME) {
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    let auth = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let token = auth.trim().strip_prefix("Bearer ").or_else(|| auth.trim().strip_prefix("bearer "))?;
    let token = token.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

pub fn hash_password(password: &str) -> ApiResult<String> {
    let salt = SaltString::generate(&mut ArgonOsRng);
    argon2::Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("argon2 hash failed: {e}")))
}

/// 兼容旧库：argon2id（PHC 字符串）与 scrypt（salt hex + hash hex）
pub fn verify_password(algo: &str, stored: &str, salt: Option<&str>, password: &str) -> bool {
    match algo {
        "scrypt" => verify_scrypt(stored, salt.unwrap_or(""), password),
        _ => match PasswordHash::new(stored) {
            Ok(parsed) => argon2::Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok(),
            Err(_) => false,
        },
    }
}

fn verify_scrypt(hash_hex: &str, salt_hex: &str, password: &str) -> bool {
    let (Ok(hash), Ok(salt)) = (hex::decode(hash_hex), hex::decode(salt_hex)) else {
        return false;
    };
    if hash.is_empty() || salt.is_empty() {
        return false;
    }
    // 旧 Node 端默认参数：N=16384, r=8, p=1
    let Ok(params) = scrypt::Params::new(14, 8, 1, hash.len()) else {
        return false;
    };
    let mut out = vec![0u8; hash.len()];
    if scrypt::scrypt(password.as_bytes(), &salt, &params, &mut out).is_err() {
        return false;
    }
    // 常量时间比较
    let mut diff = 0u8;
    for (a, b) in out.iter().zip(hash.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub fn session_cookie(token: &str, days: i64, secure: bool) -> String {
    let mut c = format!(
        "{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        days * 86400
    );
    if secure {
        c.push_str("; Secure");
    }
    c
}

pub fn clear_cookie(secure: bool) -> String {
    let mut c = format!("{COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    if secure {
        c.push_str("; Secure");
    }
    c
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let token = extract_token(&parts.headers).ok_or(ApiError::Unauthorized)?;
        let token_hash = sha256_hex(token.as_bytes());

        #[derive(sqlx::FromRow)]
        struct Row {
            session_id: String,
            user_id: String,
            username: String,
            display_name: String,
            role: String,
            csrf_token: String,
            expires_at: String,
            last_seen_at: String,
            disabled: i64,
        }

        let row: Option<Row> = sqlx::query_as(
            r#"SELECT s.id AS session_id, s.user_id, s.csrf_token, s.expires_at, s.last_seen_at,
                      u.username, u.display_name, u.role, u.disabled
               FROM sessions s JOIN users u ON u.id = s.user_id
               WHERE s.token_hash = ?"#,
        )
        .bind(&token_hash)
        .fetch_optional(&state.pool)
        .await?;

        let row = row.ok_or(ApiError::Unauthorized)?;
        if row.disabled != 0 {
            return Err(ApiError::Forbidden);
        }

        let now_s = now();
        if row.expires_at <= now_s {
            let _ = sqlx::query("DELETE FROM sessions WHERE id = ?")
                .bind(&row.session_id)
                .execute(&state.pool)
                .await;
            return Err(ApiError::Unauthorized);
        }

        // last_seen_at 每 5 分钟更新一次，避免每个请求都写库
        let stale = chrono::DateTime::parse_from_rfc3339(&row.last_seen_at)
            .map(|t| chrono::Utc::now().signed_duration_since(t).num_seconds() > 300)
            .unwrap_or(true);
        if stale {
            let _ = sqlx::query("UPDATE sessions SET last_seen_at = ? WHERE id = ?")
                .bind(&now_s)
                .bind(&row.session_id)
                .execute(&state.pool)
                .await;
        }

        Ok(AuthUser {
            id: row.user_id,
            username: row.username,
            display_name: row.display_name,
            role: row.role,
            session_id: row.session_id,
            csrf_token: row.csrf_token,
        })
    }
}

/// 写操作必须带 CSRF token（双提交：会话内 csrf_token 与请求头比对）
pub fn check_csrf(user: &AuthUser, headers: &HeaderMap) -> ApiResult<()> {
    let got = headers
        .get(CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if got.is_empty() || got != user.csrf_token {
        return Err(ApiError::Forbidden);
    }
    Ok(())
}
