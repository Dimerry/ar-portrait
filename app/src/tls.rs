//! 内置 HTTPS（可选）
//!
//! 默认不启用：大多数部署把 TLS 交给反向代理（NPM / Caddy / Traefik）。
//! 但对没有反代的用户，让本进程直接终结 TLS 才是可用形态，因此提供：
//!
//! - `AR_TLS_CERT` / `AR_TLS_KEY`：PEM 证书链 + 私钥，两者同时给出才启用；
//! - `AR_TLS_REDIRECT_PORT`：可选，同进程额外监听一个明文端口，308 到 HTTPS。
//!
//! 证书只读加载，续期后需要重启进程（或用容器编排滚动重启）；
//! 不做热重载是刻意的：证书校验失败时应尽快暴露，而不是静默继续用旧证书。

use std::fs::File;
use std::net::SocketAddr;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

use tower::Service;

use anyhow::{anyhow, Context};
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as ConnBuilder;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio_rustls::rustls;
use tokio_rustls::TlsAcceptor;

/// 校验证书与私钥可读、可配对。启动早期调用，出错就 fail fast。
pub fn load_tls(cert_path: &Path, key_path: &Path) -> anyhow::Result<rustls::ServerConfig> {
    let cert_f = File::open(cert_path)
        .with_context(|| format!("打不开证书文件 {}", cert_path.display()))?;
    let certs = rustls_pemfile::certs(&mut BufReader::new(cert_f))
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("解析证书失败 {}", cert_path.display()))?;
    if certs.is_empty() {
        return Err(anyhow!(
            "{} 里没有 PEM 证书（应为 cert.pem 或 fullchain.pem 内容）",
            cert_path.display()
        ));
    }

    let key_f = File::open(key_path)
        .with_context(|| format!("打不开私钥文件 {}", key_path.display()))?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_f))
        .with_context(|| format!("解析私钥失败 {}", key_path.display()))?
        .ok_or_else(|| anyhow!("{} 里没有可用私钥（应为 key.pem）", key_path.display()))?;

    let mut config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("证书与私钥不匹配（常见原因：把 cert 和 key 弄反了或拼错了 fullchain）")?;
    // 只协商 HTTP/1.1：内置静态资源走 gzip，不需要 h2 的复杂度，也避开 ALPN 协商坑
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// 用给定 TLS 配置在 addr 上提供服务，每连接一个任务。
pub async fn serve_https(
    app: Router,
    addr: std::net::SocketAddr,
    tls: rustls::ServerConfig,
) -> anyhow::Result<()> {
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("监听 {addr} 失败"))?;
    tracing::info!(%addr, "ar-portrait listening (https)");

    // 必须用带 ConnectInfo 的 make service：登录限速、审计、CSRF 都依赖客户端 IP，
    // 直接 TowerToHyperService::new(router) 会丢扩展，登录接口会 500。
    let make = app.into_make_service_with_connect_info::<SocketAddr>();
    loop {
        let (stream, peer) = listener.accept().await?;
        let acceptor = acceptor.clone();
        let mut make = make.clone();
        tokio::spawn(async move {
            let tls_stream = match acceptor.accept(stream).await {
                Ok(s) => s,
                Err(e) => {
                    // 客户端握手失败很常见（端口探测、错误协议），不值得刷 warn
                    tracing::debug!(%peer, error = %e, "TLS 握手失败");
                    return;
                }
            };
            let svc = match make.call(peer).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(%peer, error = %e, "构造连接服务失败");
                    return;
                }
            };
            let service = TowerToHyperService::new(svc);
            if let Err(e) = ConnBuilder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls_stream), service)
                .await
            {
                tracing::debug!(%peer, error = %e, "连接结束");
            }
        });
    }
}

/// 明文端口 → 308 跳转到 HTTPS，保留原始路径与查询串。
pub async fn serve_redirect(port: u16, https_port: u16) -> anyhow::Result<()> {
    let app = Router::new().fallback(redirect_handler).with_state(https_port);
    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    tracing::info!(port, https_port, "HTTP→HTTPS 跳转已启用");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn redirect_handler(
    axum::extract::State(https_port): axum::extract::State<u16>,
    req: Request<Body>,
) -> Response {
    // Host 头保留了客户端请求的域名；去掉端口后按 https 端口重新拼
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost");
    let host = host.split(':').next().filter(|h| !h.is_empty()).unwrap_or("localhost");
    let path = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let port_part = if https_port == 443 { String::new() } else { format!(":{https_port}") };
    let location = format!("https://{host}{port_part}{path}");
    (
        StatusCode::PERMANENT_REDIRECT,
        [(header::LOCATION, location)],
        "此地址需要 HTTPS",
    )
        .into_response()
}