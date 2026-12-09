mod auth;
mod config;
mod db;
mod error;
mod exif;
mod routes;
mod tls;
mod transcode;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::DefaultBodyLimit;
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::json;
use sqlx::SqlitePool;
use tokio::net::TcpListener;
use tower_http::compression::CompressionLayer;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use config::Config;

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub cfg: Arc<Config>,
    pub started: Instant,
    /// 启动时是否实际加载了 TLS（上传证书后需重启才会变 true）
    pub tls_active: bool,
}

fn init_tracing(cfg: &Config) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,sqlx=warn"));
    if cfg.log_json {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .with_current_span(true)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cfg = Config::from_env()?;
    if cfg.public_url.is_none() {
        tracing::warn!("未配置 AR_PUBLIC_URL：分享/邀请链接会回退到 127.0.0.1，外部设备无法访问");
    }
    if cfg.trust_proxy {
        tracing::warn!(
            "AR_TRUST_PROXY=true：必须由可信反向代理覆盖 X-Forwarded-Proto，否则客户端可伪造该头影响 Secure Cookie"
        );
    }
    init_tracing(&cfg);

    for dir in [
        cfg.data_dir.clone(),
        cfg.media_dir(),
        cfg.lib_dir(),
        cfg.releases_dir(),
        cfg.backups_dir(),
        cfg.tmp_dir(),
    ] {
        tokio::fs::create_dir_all(&dir).await?;
    }

    db::adopt_legacy_db(&cfg).await?;
    let pool = db::connect(&cfg).await?;

    sqlx::migrate!("./migrations").run(&pool).await?;
    tracing::info!(db = %cfg.db_path().display(), "database ready");

    let state = AppState {
        pool,
        cfg: Arc::new(cfg.clone()),
        started: Instant::now(),
        tls_active: cfg.tls_enabled(),
    };

    routes::auth::bootstrap_admin(&state).await?;

    // 重启恢复：把上次进程被杀时残留的 running / processing / submitted 任务回收，
    // 否则作业队列和打印队列会永久卡住（转码记录一直显示「处理中」）。
    if let Err(e) = transcode::recover_stuck(&state.pool).await {
        tracing::warn!(error = %e, "回收残留任务失败");
    }

    // 存量修复：老客户端上传动态照片时没把 videoFileName 写进作品，视频成了孤儿，
    // 这里按同 uuid stem 挂回并重新排队转码（幂等，可重复启动）。
    match transcode::adopt_orphan_motion_videos(&state).await {
        Ok(n) if n > 0 => tracing::info!(count = n, "已修复孤儿动态视频"),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "修复孤儿动态视频失败"),
    }

    // 转码/探测作业队列：进程内多线程消费，重启后自动接管未完成任务
    routes::print::spawn_worker(state.clone());
    routes::system::spawn_janitor(state.clone());
    transcode::spawn_workers(state.clone(), cfg.transcode_concurrency);

    let upload_limit = (cfg.max_upload_mb as usize) * 1024 * 1024;

    let app = Router::new()
        .route("/healthz", get(routes::health::healthz))
        .route("/readyz", get(routes::health::readyz))
        // 认证
        .route("/api/v1/auth/login", post(routes::auth::login))
        .route("/api/v1/auth/logout", post(routes::auth::logout))
        .route("/api/v1/auth/me", get(routes::auth::me))
        .route("/api/v1/auth/password", post(routes::auth::change_password))
        // 用户管理（admin）
        .route(
            "/api/v1/users",
            get(routes::users::list).post(routes::users::create),
        )
        .route(
            "/api/v1/users/{id}",
            axum::routing::patch(routes::users::patch).delete(routes::users::remove),
        )
        // 邀请注册：管理员生成/查看/删除，公开查询与注册
        .route(
            "/api/v1/invites",
            get(routes::invites::list).post(routes::invites::create),
        )
        .route(
            "/api/v1/invites/{id}",
            axum::routing::delete(routes::invites::remove),
        )
        .route("/api/v1/invite/{token}", get(routes::invites::info))
        .route(
            "/api/v1/invite/{token}/register",
            post(routes::invites::register),
        )
        // 记录（AR 作品）
        .route(
            "/api/v1/items",
            get(routes::items::list).post(routes::items::create),
        )
        .route(
            "/api/v1/items/duplicates",
            get(routes::duplicates::list),
        )
        .route("/api/v1/items/stats", get(routes::items::stats))
        // 静态段放在 {id} 之前，语义更清晰；axum 也会静态优先匹配
        .route(
            "/api/v1/items/trash/empty",
            post(routes::items::empty_trash),
        )
        .route(
            "/api/v1/items/trash/restore",
            post(routes::items::restore_all),
        )
        .route(
            "/api/v1/items/batch/trash",
            post(routes::items::trash_selected),
        )
        .route(
            "/api/v1/items/batch/restore",
            post(routes::items::restore_selected),
        )
        .route(
            "/api/v1/items/batch/purge",
            post(routes::items::purge_selected),
        )
        .route(
            "/api/v1/items/{id}",
            get(routes::items::get)
                .patch(routes::items::update)
                .delete(routes::items::remove),
        )
        .route("/api/v1/items/{id}/restore", post(routes::items::restore))
        .route(
            "/api/v1/items/{id}/video",
            post(routes::items::attach_video),
        )
        // 家庭
        .route(
            "/api/v1/families",
            get(routes::families::list).post(routes::families::create),
        )
        .route(
            "/api/v1/families/{id}",
            axum::routing::patch(routes::families::rename).delete(routes::families::remove),
        )
        .route(
            "/api/v1/families/{id}/members",
            get(routes::families::members).post(routes::families::add_member),
        )
        .route(
            "/api/v1/families/{id}/members/{uid}",
            axum::routing::delete(routes::families::remove_member),
        )
        .route(
            "/api/v1/families/{id}/leave",
            post(routes::families::leave),
        )
        .route(
            "/api/v1/families/{id}/items",
            get(routes::families::items).post(routes::families::add_item),
        )
        .route(
            "/api/v1/families/{id}/items/{itemId}",
            axum::routing::delete(routes::families::remove_item),
        )
        // 分享
        .route(
            "/api/v1/items/{id}/shares",
            get(routes::share::list).post(routes::share::create),
        )
        .route(
            "/api/v1/shares",
            get(routes::share::list_all),
        )
        .route(
            "/api/v1/shares/{id}",
            axum::routing::delete(routes::share::revoke),
        )
        .route(
            "/api/public/shares/{token}",
            get(routes::share::public_meta),
        )
        .route(
            "/api/public/shares/{token}/marker",
            get(routes::share::public_marker),
        )
        .route("/p/{token}/{name}", get(routes::share::public_file))
        // 打印队列：打印机未接入时仅入队（AR_PRINTER_HOST 为空）
        .route("/api/v1/items/{id}/print", post(routes::print::create))
        .route(
            "/api/v1/print-jobs",
            get(routes::print::list).delete(routes::print::clear),
        )
        .route(
            "/api/v1/print-jobs/batch",
            post(routes::print::create_batch),
        )
        .route(
            "/api/v1/print-jobs/idphoto",
            post(routes::print::create_idphoto),
        )
        .route(
            "/api/v1/print-jobs/sheet-preview",
            get(routes::print::sheet_preview),
        )
        .route(
            "/api/v1/print-jobs/idphoto-preview",
            get(routes::print::idphoto_preview),
        )
        .route(
            "/api/v1/print-jobs/photo-preview",
            get(routes::print::photo_preview),
        )
        .route("/api/v1/print-jobs/layout", get(routes::print::layout))
        .route(
            "/api/v1/print-jobs/border-fonts",
            get(routes::print::border_fonts),
        )
        .route(
            "/api/v1/print-jobs/border-overlay",
            get(routes::print::border_overlay),
        )
        .route(
            "/api/v1/print-jobs/{id}",
            get(routes::print::detail).patch(routes::print::patch),
        )
        .route(
            "/api/v1/print-jobs/{id}/cancel",
            post(routes::print::cancel),
        )
        .route("/api/v1/print-jobs/{id}/retry", post(routes::print::retry))
        .route(
            "/api/v1/print-jobs/{id}/release",
            post(routes::print::release),
        )
        // 打印机管理：列表/连接/改删 + 端口探活 + 局域网扫描
        .route("/api/v1/printers", get(routes::printers::list))
        .route(
            "/api/v1/printers/probe-all",
            post(routes::printers::probe_all),
        )
        .route("/api/v1/printers/scan", post(routes::printers::scan))
        .route("/api/v1/printers/connect", post(routes::printers::connect))
        .route(
            "/api/v1/printers/{id}",
            axum::routing::patch(routes::printers::patch).delete(routes::printers::remove),
        )
        .route("/api/v1/printers/{id}/probe", post(routes::printers::probe))
        .route(
            "/api/v1/printers/{id}/capabilities",
            get(routes::printers::capabilities),
        )
        .route("/api/v1/scan/targets", get(routes::scan::targets))
        .route("/api/v1/scan/marker/{item_id}", get(routes::scan::marker))
        .route("/api/v1/scan/precompile", post(routes::scan::precompile))
        // 运维：存储用量与衍生缓存清理
        .route("/api/v1/system/storage", get(routes::system::storage))
        .route("/api/v1/system/cleanup", post(routes::system::cleanup))
        .route("/api/v1/system/network", get(routes::system::network))
        .route("/api/v1/system/tls", post(routes::system::upload_tls))
        .route(
            "/api/v1/print-defaults",
            get(routes::system::print_defaults),
        )
        // 运维：概览 / 数据库维护 / 运行参数 / 备份
        .route("/api/v1/system/overview", get(routes::system::overview))
        .route("/api/v1/system/vacuum", post(routes::system::vacuum))
        .route("/api/v1/system/integrity", get(routes::system::integrity))
        .route(
            "/api/v1/system/settings",
            get(routes::system::settings).put(routes::system::put_settings),
        )
        .route("/api/v1/system/backup", post(routes::system::backup))
        .route("/api/v1/system/backups", get(routes::system::backups_list))
        .route(
            "/api/v1/system/backups/{name}",
            get(routes::system::backup_download).delete(routes::system::backup_delete),
        )
        // 客户端版本：升级检查（公开）+ 管理员登记
        .route("/api/app/latest", get(routes::app::latest))
        .route("/api/app/download/{name}", get(routes::app::download))
        .route("/api/v1/app/releases", post(routes::app::publish))
        // 媒体：上传走大 body 上限，读取支持 Range
        .route(
            "/api/v1/media",
            post(routes::media::upload).layer(DefaultBodyLimit::max(upload_limit + 1024 * 1024)),
        )
        .route("/api/v1/media/{name}", delete(routes::media::delete_upload))
        .route("/f/{name}", get(routes::media::serve))
        .route("/s/{token}", get(routes::share::page))
        // 前端：/ 与 /next 均为 Leptos 壳（旧单文件壳已下线）
        .route("/", get(routes::web::root))
        .fallback(fallback)
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(TraceLayer::new_for_http())
        // 静态资源单独一层：wasm 未压缩时 4.5 MB，手机端首屏必须走 gzip
        .merge(
            Router::new()
                .route("/next", get(routes::web::index))
                .route("/next/", get(routes::web::index))
                .route("/next/{*path}", get(routes::web::asset))
                .route("/assets/{name}", get(routes::web::root_asset))
                .layer(CompressionLayer::new()),
        )
        .with_state(state);

    // 基础安全响应头：内置 HTTPS 与反代场景都生效（不设 CSP，避免打断 AR 播放页的内联脚本）
    let app = app
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::HeaderName::from_static("x-content-type-options"),
            axum::http::HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::HeaderName::from_static("x-frame-options"),
            axum::http::HeaderValue::from_static("SAMEORIGIN"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::HeaderName::from_static("referrer-policy"),
            axum::http::HeaderValue::from_static("same-origin"),
        ));
    // 内置 HTTP 8090 与 HTTPS 8091 同时存在时不要发 HSTS：
    // HSTS 不区分端口，会把后续 http://host:8090 升级到 https://host:8090 而失效。
    // 需要 HSTS 的部署由反代统一添加。

    let http_addr = std::net::SocketAddr::from(([0, 0, 0, 0], cfg.port));
    let http_listener = TcpListener::bind(http_addr).await?;
    tracing::info!(%http_addr, "ar-portrait listening (http)");

    if cfg.tls_enabled() {
        let cert = cfg.tls_cert.as_ref().expect("tls_enabled 已保证 cert 存在");
        let key = cfg.tls_key.as_ref().expect("tls_enabled 已保证 key 存在");
        let tls_cfg = tls::load_tls(cert, key)?;
        let https_addr = std::net::SocketAddr::from(([0, 0, 0, 0], cfg.tls_port));

        if let Some(redirect_port) = cfg.tls_redirect_port {
            let https_port = cfg.tls_port;
            tokio::spawn(async move {
                if let Err(e) = tls::serve_redirect(redirect_port, https_port).await {
                    tracing::error!(error = %e, port = redirect_port, "明文跳转监听失败");
                }
            });
        }

        // 同时保留 8090 HTTP 与 8091 HTTPS：
        // 没有证书时只起 HTTP；上传证书并重启后两个入口都可用。
        let http_app = app.clone();
        let http_server = async move {
            axum::serve(
                http_listener,
                http_app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .map_err(anyhow::Error::from)
        };
        let https_server = tls::serve_https(app, https_addr, tls_cfg);
        tokio::try_join!(http_server, https_server)?;
    } else {
        axum::serve(
            http_listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await?;
    }
    Ok(())
}

/// 已决策：不保留旧 /api/* 兼容层。
/// 旧接口统一返回 410，并给出升级指引；其余未知路径返回 404。
async fn fallback(uri: Uri) -> impl IntoResponse {
    let path = uri.path().to_string();
    if !path.starts_with("/api/v1/") && path.starts_with("/api/") {
        let body = Json(json!({
            "error": {
                "code": "API_DEPRECATED",
                "message": "旧接口已停止服务，请升级到 /api/v1 或更新客户端",
                "path": path,
                "upgradeUrl": "/api/v1"
            }
        }));
        (StatusCode::GONE, body).into_response()
    } else {
        let body = Json(json!({
            "error": { "code": "NOT_FOUND", "message": "资源不存在", "path": path }
        }));
        (StatusCode::NOT_FOUND, body).into_response()
    }
}
