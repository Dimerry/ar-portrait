//! Leptos 前端（CSR）静态托管
//!
//! - `/next/*` 保留为灰度入口（相对路径产物，两处都能加载）
//! - `/` 给 Leptos 壳，产物缺失时返回说明页
//!
//! 构建：仓库根目录 `bash scripts/build_web.sh`，产物在 `app/static/web/dist`；
//! 运行时可用 `AR_WEB_DIST` 指定其他目录（容器内为 `/app/static/web/dist`）。
//! 未构建时返回说明页，提示先构建前端。

use std::path::{Component, Path, PathBuf};

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

/// 静态文件上限：/next 是公开路由，不能把设备文件或超大文件整个读进内存。
const MAX_STATIC_BYTES: u64 = 64 * 1024 * 1024;

const NOT_BUILT: &str = r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>前端未构建</title>
<style>body{font:15px/1.7 -apple-system,"PingFang SC",sans-serif;max-width:640px;margin:12vh auto;padding:0 20px;color:#241f1b;background:#f7f5f2}
code{background:#fff;border:1px solid #e8e0d8;border-radius:6px;padding:2px 6px}a{color:#c2703c}</style>
<h2>Leptos 前端还没有构建</h2>
<p>在仓库根目录执行：</p>
<pre><code>bash scripts/build_web.sh</code></pre>
<p>脚本会把产物写到 <code>app/static/web/dist</code>，Docker 构建会自动打进镜像（<code>AR_WEB_DIST=/app/static/web/dist</code>）。本地从 <code>app/</code> 启动时可用 <code>AR_WEB_DIST=static/web/dist</code>。</p>
<p>构建完成后刷新本页即可。</p></html>"#;

fn dist_dir() -> PathBuf {
    std::env::var("AR_WEB_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("web/dist"))
}

fn mime_of(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "map" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// 文件名是否自带内容哈希（trunk 产物形如 `app-1a2b3c4d.js`）。
/// 仅匹配「末段为 8 位以上十六进制」的命名，避免把 `ar-portrait-web.js` 这种
/// 含普通连字符的文件误判为可长期缓存 —— 那会导致升级后浏览器仍加载旧 wasm。
fn is_hashed_name(name: &str) -> bool {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    match stem.rsplit_once('-') {
        Some((_, tail)) => tail.len() >= 8 && tail.chars().all(|c| c.is_ascii_hexdigit()),
        None => false,
    }
}

/// 资源 URL 里可选的版本段（`/next/v0.1.9/xxx`），用于强制浏览器换缓存
fn strip_version_prefix(path: &str) -> Option<&str> {
    let (first, rest) = path.split_once('/')?;
    let body = first.strip_prefix('v')?;
    let mut parts = body.split('.');
    let ok = parts.clone().count() == 3
        && body.chars().all(|c| c.is_ascii_digit() || c == '.')
        && parts.all(|p| !p.is_empty());
    if ok {
        Some(rest)
    } else {
        None
    }
}

/// `/next/{*path}` 的 catch-all 可能收到绝对路径（甚至 `//etc/passwd`）。
/// 只允许相对、逐段 Normal 的路径；真正的越界防护还会在 canonicalize 后做前缀校验。
fn relative_path(raw: &str) -> Option<&Path> {
    if raw.is_empty() || raw.contains('\\') {
        return None;
    }
    let p = Path::new(raw);
    if p.is_absolute() {
        return None;
    }
    if p.components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(p)
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// 先 canonicalize 再确认目标仍在 dist 目录内，挡住 `..`、绝对路径和符号链接逃逸。
async fn serve_relative(
    rel: &Path,
    index: bool,
    immutable_path: bool,
    req_headers: &axum::http::HeaderMap,
) -> Response {
    let base = match tokio::fs::canonicalize(dist_dir()).await {
        Ok(b) => b,
        Err(_) => return not_found(),
    };
    let target = match tokio::fs::canonicalize(base.join(rel)).await {
        Ok(t) => t,
        Err(_) => return not_found(),
    };
    if !target.starts_with(&base) {
        return not_found();
    }
    serve(target, index, immutable_path, req_headers).await
}

fn etag_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    let d = h.finalize();
    format!("\"{}\"", hex::encode(&d[..8]))
}

async fn serve(
    p: PathBuf,
    index: bool,
    immutable_path: bool,
    req_headers: &axum::http::HeaderMap,
) -> Response {
    // 只允许普通文件且限制大小：/next 是未登录路由，/dev/zero、/proc/self/environ
    // 之类的特殊文件不能进入读取分支。
    match tokio::fs::metadata(&p).await {
        Ok(m) if m.is_file() && m.len() <= MAX_STATIC_BYTES => {}
        _ => return (StatusCode::NOT_FOUND, "not found").into_response(),
    }
    match tokio::fs::read(&p).await {
        Ok(bytes) => {
            let mime = mime_of(&p);
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let cache = if index {
                "no-cache"
            } else if immutable_path || is_hashed_name(name) {
                // 带版本段 / 内容哈希：URL 变了才会重新取
                "public, max-age=31536000, immutable"
            } else {
                // 未带版本的同一 URL：必须用 ETag 回源校验，避免升级后仍用旧文件
                "no-cache"
            };
            let etag = etag_of(&bytes);
            let hit = req_headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                .map(|v| {
                    v.split(',')
                        .any(|t| t.trim().trim_start_matches("W/") == etag)
                })
                .unwrap_or(false);
            if hit {
                return Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .header(header::ETAG, format!("W/{}", etag))
                    .header(header::CACHE_CONTROL, cache)
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            Response::builder()
                .header(header::CONTENT_TYPE, mime)
                .header(header::CACHE_CONTROL, cache)
                .header(header::ETAG, format!("W/{}", etag))
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            NOT_BUILT,
        )
            .into_response(),
    }
}

pub async fn index(headers: axum::http::HeaderMap) -> Response {
    serve(dist_dir().join("index.html"), true, false, &headers).await
}

/// `/` ：Leptos 壳；产物缺失时给说明页
pub async fn root(headers: axum::http::HeaderMap) -> Response {
    let idx = dist_dir().join("index.html");
    if tokio::fs::metadata(&idx).await.is_ok() {
        serve(idx, true, false, &headers).await
    } else {
        not_built()
    }
}

fn not_built() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        NOT_BUILT,
    )
        .into_response()
}

/// 资源别名：产物里引用的是 `/next/<version>/...` 带版本号的绝对路径，
/// `/assets/<name>` 兜住不带版本号的直接访问（手写 index 或调试时常见）。
pub async fn root_asset(
    axum::extract::Path(name): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    const ALLOWED: [&str; 3] = ["ar-portrait-web.js", "ar-portrait-web_bg.wasm", "style.css"];
    if !ALLOWED.contains(&name.as_str()) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    serve(dist_dir().join(name), false, false, &headers).await
}

pub async fn asset(
    axum::extract::Path(path): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    // `/next/v0.1.9/ar-portrait-web.js` 这类带版本段的请求，剥掉版本段再取文件。
    // 注意：rest 仍可能是 `/etc/passwd` 或 `//etc/passwd`，必须重新做相对路径校验。
    let (rel, immutable) = match strip_version_prefix(&path) {
        Some(rest) => (rest, true),
        None => (path.as_str(), false),
    };
    let Some(rel) = relative_path(rel) else {
        return not_found();
    };
    serve_relative(rel, false, immutable, &headers).await
}

#[cfg(test)]
mod tests {
    use super::{relative_path, strip_version_prefix};
    use std::path::Path;

    #[test]
    fn rejects_absolute_and_parent_paths() {
        assert!(relative_path("/etc/passwd").is_none());
        assert!(relative_path("//etc/passwd").is_none());
        assert!(relative_path("../secret").is_none());
        assert!(relative_path("a/../../secret").is_none());
        assert!(relative_path("a\\..\\secret").is_none());
        assert!(relative_path("").is_none());
    }

    #[test]
    fn accepts_versioned_relative_assets() {
        assert_eq!(relative_path("app.js"), Some(Path::new("app.js")));
        assert_eq!(
            relative_path("assets/app.js"),
            Some(Path::new("assets/app.js"))
        );
        assert_eq!(strip_version_prefix("v1.2.3/app.js"), Some("app.js"));
        assert_eq!(
            strip_version_prefix("v1.2.3//etc/passwd"),
            Some("/etc/passwd")
        );
        // strip 之后的绝对路径由 relative_path 拒绝，而不是靠 strip 本身。
        assert!(relative_path(strip_version_prefix("v1.2.3//etc/passwd").unwrap()).is_none());
    }
}
