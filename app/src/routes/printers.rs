//! 打印机管理：增删改查 + 探活
//!
//! 旧实现只认 `AR_PRINTER_HOST` 环境变量，换打印机要改 compose 重启。
//! 这里把 `printers` 表用起来：可存多台打印机、指定默认，打印任务按任务上的
//! `printer_id` 派发，缺省回落默认打印机，再回落环境变量。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::auth::{self, AuthUser};
use crate::error::{now, ApiError, ApiResult};
use crate::AppState;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Printer {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: i64,
    pub protocol: String,
    pub is_default: bool,
    pub uri: String,
    /// CUPS 队列名：打印时 `lp -d` 用的是它，而不是设备 URI
    pub queue: Option<String>,
    /// lpadmin -m 的 PPD/驱动型号；空表示 raw（由打印机自行解释文件）
    pub driver: Option<String>,
    pub last_seen_at: Option<String>,
    pub last_status: Option<String>,
    /// 连接检测时发现的型号（IPP printer-make-and-model，或网页标题）
    pub model: Option<String>,
    /// IPP printer-state：idle / processing / stopped；没走 IPP 时为空
    pub state: Option<String>,
    pub state_text: String,
    pub state_reasons: Option<String>,
    pub created_at: String,
    pub jobs: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchPrinter {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<i64>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub is_default: Option<bool>,
    #[serde(default)]
    pub queue: Option<String>,
    #[serde(default)]
    pub driver: Option<String>,
}

/// 打印机地址：普通 IP/主机名按协议拼 URI；以 `scheme://` 开头时原样使用
/// （例如从 CUPS 网页复制来的 `ipp://…/ipp/print`、`socket://…`）
pub fn device_uri(protocol: &str, host: &str, port: i64) -> String {
    let host = host.trim();
    if host.contains("://") {
        return host.to_string();
    }
    if protocol == "raw" {
        format!("socket://{host}:{port}")
    } else {
        format!("ipp://{host}:{port}/ipp/print")
    }
}

/// 取出 `ipp://` 这类型地址的协议名
fn uri_scheme(host: &str) -> Option<&str> {
    let (scheme, rest) = host.trim().split_once("://")?;
    if rest.is_empty() {
        return None;
    }
    Some(match scheme.to_ascii_lowercase().as_str() {
        "ipp" => "ipp",
        "ipps" => "ipps",
        "socket" => "raw",
        "lpd" => "lpd",
        _ => "custom",
    })
}

/// 从 URI 里解析出 host:port，用于 TCP 探活
fn uri_host_port(uri: &str, default_port: i64) -> Option<(String, i64)> {
    let (_, rest) = uri.split_once("://")?;
    let authority = rest.split('/').next()?.split('?').next()?;
    if authority.is_empty() {
        return None;
    }
    // userinfo@host
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.starts_with('[') {
        // IPv6：[::1]:631
        let end = authority.find(']')?;
        let host = authority[1..end].to_string();
        let port = authority[end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse::<i64>().ok())
            .unwrap_or(default_port);
        return Some((host, port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            Some((h.to_string(), p.parse().unwrap_or(default_port)))
        }
        _ => Some((authority.to_string(), default_port)),
    }
}

fn clean_protocol(p: Option<&str>) -> &'static str {
    match p.unwrap_or("raw").trim().to_ascii_lowercase().as_str() {
        "ipp" => "ipp",
        _ => "raw",
    }
}

fn default_port(protocol: &str, port: Option<i64>) -> i64 {
    match port {
        Some(p) if (1..=65535).contains(&p) => p,
        _ if protocol == "ipp" => 631,
        _ => 9100,
    }
}

fn valid_host(h: &str) -> bool {
    let h = h.trim();
    if h.is_empty() || h.chars().count() > 253 {
        return false;
    }
    // 允许直接粘贴 CUPS 设备 URI（ipp://…/ipp/print、socket://…）
    if h.contains("://") {
        return h.chars().all(|c| {
            c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '`' | '$' | ';' | '|' | '&')
        });
    }
    h.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
}

/// 本服务不支持直通 USB（`usb://` 是容器内本地设备路径，不是网络地址）。
///
/// USB 打印机应先用 printer-ipp 之类的容器/打印服务器网络化，再按 IPP/Socket 接入：
/// 这样多个容器、重启换机都不会抢设备，也不用给容器 privileged。
fn reject_usb_uri(host: &str) -> ApiResult<()> {
    if host.trim().to_ascii_lowercase().starts_with("usb://") {
        return Err(ApiError::BadRequest(
            "不支持直通 USB：请先用 printer-ipp 等容器把 USB 打印机网络化，再按 IPP/Socket 添加"
                .into(),
        ));
    }
    Ok(())
}

fn require_admin(user: &AuthUser) -> ApiResult<()> {
    if user.is_admin() {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

fn printer_from_row(r: &sqlx::sqlite::SqliteRow, jobs: i64) -> Printer {
    let host: String = r.get("host");
    let port: i64 = r.get("port");
    let protocol: String = r.get("protocol");
    Printer {
        uri: device_uri(&protocol, &host, port),
        queue: r.get::<Option<String>, _>("queue"),
        driver: r.get::<Option<String>, _>("driver"),
        is_default: r.get::<i64, _>("is_default") != 0,
        last_seen_at: r.get("last_seen_at"),
        last_status: r.get("last_status"),
        model: r.get("model"),
        state: r.get("state"),
        state_text: state_text(r.get::<Option<String>, _>("state").as_deref()),
        state_reasons: r.get("state_reasons"),
        created_at: r.get("created_at"),
        id: r.get("id"),
        name: r.get("name"),
        host,
        port,
        protocol,
        jobs,
    }
}

async fn row_to_printer(pool: &sqlx::SqlitePool, r: &sqlx::sqlite::SqliteRow) -> Printer {
    let id: String = r.get("id");
    let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM print_jobs WHERE printer_id=?1")
        .bind(&id)
        .fetch_one(pool)
        .await
        .unwrap_or(0);
    printer_from_row(r, jobs)
}

const COLS: &str = "id, name, host, port, protocol, is_default, queue, driver, last_seen_at, last_status, model, state, state_reasons, created_at";

/// CUPS 队列是容器内的易失状态：容器重建后 PPD/队列全部消失，而打印机记录还在
/// 数据库里。读选项和提交打印都可能需要重建同一个队列，这里串行化创建过程，
/// 避免并发 `lpadmin` 互相覆盖。
static QUEUE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn state_text(state: Option<&str>) -> String {
    match state {
        Some("idle") => "空闲".into(),
        Some("processing") => "打印中".into(),
        Some("stopped") => "已停止".into(),
        _ => String::new(),
    }
}

/// 队列名：显式指定优先，否则按 id 前 8 位生成，保证稳定可复现
pub fn queue_of(id: &str, explicit: Option<&str>) -> String {
    explicit
        .map(|q| q.trim().to_string())
        .filter(|q| !q.is_empty())
        .unwrap_or_else(|| format!("ar-{}", id.chars().take(8).collect::<String>()))
}

/// 队列名只允许 CUPS 接受的字符，避免把奇怪的字符串塞进 lpadmin 参数
fn clean_queue_name(q: &str) -> Option<String> {
    let q = q.trim();
    let ok = !q.is_empty()
        && q.chars().count() <= 64
        && q.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    ok.then(|| q.to_string())
}

/// 当前是否有可派发的打印机（DB 里有记录，或配了 AR_PRINTER_HOST）
pub async fn available(st: &AppState) -> bool {
    if st.cfg.printer_host.is_some() {
        return true;
    }
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM printers")
        .fetch_one(&st.pool)
        .await
        .map(|n| n > 0)
        .unwrap_or(false)
}

/// 确保 CUPS 里存在该打印机的队列，返回 `lp -d` 要用的队列名。
///
/// 之前的实现直接把 `socket://ip:9100` 传给 `lp -d`，CUPS 找不到同名队列必然失败。
/// 这里按打印机行（或环境变量兜底）建/更新队列，幂等：
///   lpadmin -p <queue> -E -v <device> -m <model|raw>
/// 失败时把 CUPS 的 stderr 原样带回，便于在打印队列页看到真实原因。
pub async fn ensure_queue(st: &AppState, printer_id: Option<&str>) -> anyhow::Result<String> {
    let (id, queue, mut device, driver, protocol, host, port) = match pick_row(st, printer_id).await
    {
        Some(r) => {
            let id: String = r.get("id");
            let host: String = r.get("host");
            let port: i64 = r.get("port");
            let protocol: String = r.get("protocol");
            let explicit: Option<String> = r.get("queue");
            let driver: Option<String> = r.get("driver");
            (
                id.clone(),
                queue_of(&id, explicit.as_deref()),
                device_uri(&protocol, &host, port),
                driver,
                protocol,
                host,
                port,
            )
        }
        None => {
            // 环境变量兜底：一台虚拟打印机，队列名固定 ar-env
            let host = st.cfg.printer_host.as_ref().ok_or_else(|| {
                anyhow::anyhow!("尚未添加打印机（DB 为空且未设置 AR_PRINTER_HOST）")
            })?;
            (
                "env".to_string(),
                "ar-env".to_string(),
                format!("socket://{host}"),
                None,
                "raw".to_string(),
                host.clone(),
                9100,
            )
        }
    };

    let queue = clean_queue_name(&queue)
        .ok_or_else(|| anyhow::anyhow!("队列名 {queue:?} 含非法字符（只允许字母数字与 -_.）"))?;
    let mut model = driver
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| st.cfg.print_ppd_model.clone())
        .unwrap_or_else(|| "raw".to_string());

    // 关键：raw 队列不会做任何格式转换，PNG/PDF 会被原样写进 9100，
    // 大多数喷墨机（如 Brother DCP-T425W）只认 PWG raster / 厂商私有流，会直接丢弃，
    // 但 socket 后端只看到 TCP 写成功，CUPS 仍把作业记为 completed。
    // 如果同一台机器开放 631 且支持 IPP Everywhere，就改用 driverless 队列，
    // 让 CUPS 把图片转成打印机认识的 PWG raster。
    let mut auto_ipp = false;
    if model == "raw" {
        if protocol == "ipp" {
            model = "everywhere".to_string();
        } else if let Some((ipp_device, ipp_model)) = detect_ipp_everywhere(&host, port).await {
            device = ipp_device;
            model = ipp_model;
            auto_ipp = true;
        }
    }

    let mut cmd = tokio::process::Command::new("lpadmin");
    cmd.arg("-p")
        .arg(&queue)
        .arg("-E")
        .arg("-v")
        .arg(&device)
        .arg("-m")
        .arg(&model)
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| {
            anyhow::anyhow!("lpadmin 超时（20s）：CUPS 未响应，检查 CUPS_SERVER 与 cupsd 是否在跑")
        })??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow::anyhow!(
            "建队列失败（{} → {}）：{}",
            device,
            queue,
            if err.is_empty() {
                "lpadmin 返回非零且无 stderr"
            } else {
                &err
            }
        ));
    }
    // 允许并启用队列（lpadmin -E 只保证 enable，accept 单独来一次更稳）
    for tool in ["cupsaccept", "cupsenable"] {
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::process::Command::new(tool).arg(&queue).output(),
        )
        .await;
    }

    // lpadmin -m everywhere 是异步生成 PPD 的：返回 0 不代表驱动装好了。
    // 如果打印机不满足 IPP Everywhere 的必需属性，CUPS 会在 error_log 里写
    // "PPD creation failed"，队列退化成 raw；此时 lp 会把 PNG 原样发出去，
    // 又回到「CUPS 完成但打印机没出纸」。所以非 raw 队列必须确认 PPD 可用。
    if model != "raw" {
        let mut driver_ok = false;
        for _ in 0..10 {
            let out = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::process::Command::new("lpoptions")
                    .arg("-p")
                    .arg(&queue)
                    .arg("-l")
                    .output(),
            )
            .await;
            match out {
                // lpoptions 在 PPD 缺失时仍可能返回 0，只在 stderr 里说
                // "Unable to get PPD file"，所以不能只看 exit code。
                Ok(Ok(o))
                    if o.status.success()
                        && !String::from_utf8_lossy(&o.stderr)
                            .to_ascii_lowercase()
                            .contains("unable to get ppd") =>
                {
                    driver_ok = true;
                    break;
                }
                _ => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
        if !driver_ok {
            return Err(anyhow::anyhow!(
                "队列 {queue} 的驱动 {model} 安装失败：CUPS 未生成 PPD，打印机可能不支持 IPP Everywhere；\
                 请在打印机设置里指定驱动，或改用支持 PWG raster 的 IPP 队列"
            ));
        }
    }

    if auto_ipp {
        // 把自动切换写回 DB，后续列表显示 IPP 631，也避免每次打印都重新探测
        let ts = now();
        let _ = sqlx::query(
            "UPDATE printers SET protocol='ipp', port=631, updated_at=?2
             WHERE id=?1 AND protocol!='ipp' AND (driver IS NULL OR trim(driver)='')",
        )
        .bind(&id)
        .bind(&ts)
        .execute(&st.pool)
        .await;
    }
    tracing::info!(printer = %id, %queue, %device, %model, auto_ipp, "CUPS 队列已就绪");
    Ok(queue)
}

/// 探测 631 上的 IPP 能力。只有打印机明确声明支持 `image/pwg-raster` 时才返回，
/// 避免把只开了 631、但不会打印 PWG 的设备误切到 driverless 队列。
async fn detect_ipp_everywhere(host: &str, port: i64) -> Option<(String, String)> {
    let h = if host.contains("://") {
        uri_host_port(host, port)?.0
    } else {
        host.trim().to_string()
    };
    // raw 记录的端口通常是 9100/515，IPP 标准端口固定探 631
    let ipp_port = 631u16;
    let attrs = ipp_query(&h, ipp_port).await?;
    if !attrs
        .formats
        .iter()
        .any(|f| f.eq_ignore_ascii_case("image/pwg-raster"))
    {
        return None;
    }
    Some((
        format!("ipp://{h}:{ipp_port}/ipp/print"),
        "everywhere".to_string(),
    ))
}

/// 选一台打印机（显式 → 默认 → 第一台），返回带 queue/driver 的整行
async fn pick_row(st: &AppState, printer_id: Option<&str>) -> Option<sqlx::sqlite::SqliteRow> {
    if let Some(pid) = printer_id {
        if let Ok(Some(r)) = sqlx::query(&format!("SELECT {COLS} FROM printers WHERE id=?1"))
            .bind(pid)
            .fetch_optional(&st.pool)
            .await
        {
            return Some(r);
        }
    }
    sqlx::query(&format!(
        "SELECT {COLS} FROM printers ORDER BY is_default DESC, created_at LIMIT 1"
    ))
    .fetch_optional(&st.pool)
    .await
    .ok()
    .flatten()
}

/// 解析某次打印实际要用的打印机：
/// 显式 printer_id → 默认打印机 → 环境变量 AR_PRINTER_HOST → None
pub async fn resolve(
    st: &AppState,
    printer_id: Option<&str>,
) -> Option<(Option<String>, String, String)> {
    if let Some(r) = pick_row(st, printer_id).await {
        let id: String = r.get("id");
        let name: String = r.get("name");
        let host: String = r.get("host");
        let port: i64 = r.get("port");
        let protocol: String = r.get("protocol");
        return Some((Some(id), name, device_uri(&protocol, &host, port)));
    }
    st.cfg
        .printer_host
        .as_ref()
        .map(|h| (None, "环境变量打印机".to_string(), format!("socket://{h}")))
}

pub async fn list(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<Value>> {
    let is_admin = user.is_admin();
    // 任务数用一次 LEFT JOIN 聚合，避免每台打印机各查一次（N+1）。
    let rows = sqlx::query(&format!(
        "SELECT {COLS}, COALESCE(j.n, 0) AS jobs
         FROM printers
         LEFT JOIN (
             SELECT printer_id, COUNT(*) AS n FROM print_jobs
             WHERE printer_id IS NOT NULL GROUP BY printer_id
         ) j ON j.printer_id = printers.id
         ORDER BY is_default DESC, created_at"
    ))
    .fetch_all(&st.pool)
    .await?;

    let mut printers = Vec::with_capacity(rows.len());
    for r in &rows {
        let mut p = printer_from_row(r, r.get("jobs"));
        if !is_admin {
            // 地址/URI 只给管理员：普通成员打印只用 printer_id，不需要内网拓扑。
            p.host.clear();
            p.uri.clear();
        }
        printers.push(p);
    }
    let default_id = printers.iter().find(|p| p.is_default).map(|p| p.id.clone());
    Ok(Json(json!({
        "printers": printers,
        "defaultId": default_id,
        "backend": st.cfg.print_backend,
        "envHost": if is_admin { st.cfg.printer_host.clone() } else { None },
        "defaultMedia": default_media(&st).await,
        "defaultPaperReady": !printers.is_empty() || st.cfg.printer_host.is_some(),
    })))
}

/// POST /api/v1/printers/probe-all —— 批量轻量探活并刷新状态（仅管理员）
///
/// 列表接口保持只读；探活属于写操作，单独走 POST + CSRF。
pub async fn probe_all(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;
    let rows = sqlx::query(&format!(
        "SELECT {COLS} FROM printers ORDER BY is_default DESC, created_at"
    ))
    .fetch_all(&st.pool)
    .await?;

    let targets: Vec<(String, String, i64)> = rows
        .iter()
        .map(|r| {
            (
                r.get::<String, _>("id"),
                r.get::<String, _>("host"),
                r.get::<i64, _>("port"),
            )
        })
        .collect();
    let total = targets.len();
    // 只做 TCP 探活，避免每台都走完整 IPP 查询
    let results: Vec<(String, bool)> = futures_util::stream::iter(targets)
        .map(|(id, host, port)| async move { (id, light_probe(&host, port).await) })
        .buffer_unordered(8)
        .collect()
        .await;
    let ts = now();
    for (id, ok) in results {
        let status = if ok { "reachable" } else { "unreachable" };
        let _ = sqlx::query(
            "UPDATE printers SET last_status=?2, last_seen_at=?3, updated_at=?3 WHERE id=?1",
        )
        .bind(&id)
        .bind(status)
        .bind(&ts)
        .execute(&st.pool)
        .await;
    }
    Ok(Json(json!({ "ok": true, "probed": total })))
}

pub async fn default_media(st: &AppState) -> String {
    let v: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key='print_media_default'")
            .fetch_optional(&st.pool)
            .await
            .ok()
            .flatten();
    v.filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| st.cfg.print_media_default.clone())
}

pub async fn patch(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<PatchPrinter>,
) -> ApiResult<Json<Printer>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;
    let cur = sqlx::query(&format!("SELECT {COLS} FROM printers WHERE id=?1"))
        .bind(&id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or_else(|| ApiError::NotFound("打印机不存在".into()))?;

    let cur_protocol: String = cur.get("protocol");
    let protocol = clean_protocol(Some(body.protocol.as_deref().unwrap_or(&cur_protocol)));
    let port = default_port(
        protocol,
        body.port.or_else(|| Some(cur.get::<i64, _>("port"))),
    );
    let name = body
        .name
        .as_deref()
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| cur.get::<String, _>("name"));
    if name.is_empty() || name.chars().count() > 40 {
        return Err(ApiError::BadRequest("打印机名称需为 1~40 字".into()));
    }
    let host = body
        .host
        .as_deref()
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| cur.get::<String, _>("host"));
    if !valid_host(&host) {
        return Err(ApiError::BadRequest("IP/主机名/URI 不合法".into()));
    }
    reject_usb_uri(&host)?;

    let mut tx = st.pool.begin().await?;
    if body.is_default == Some(true) {
        sqlx::query("UPDATE printers SET is_default=0")
            .execute(&mut *tx)
            .await?;
    }
    let set_default = match body.is_default {
        Some(v) => {
            if v {
                1
            } else {
                0
            }
        }
        None => cur.get::<i64, _>("is_default"),
    };
    // queue/driver 允许用空串显式清空（回到自动队列名 / raw）
    let queue: Option<String> =
        match body.queue.as_deref() {
            Some(q) if q.trim().is_empty() => None,
            Some(q) => Some(clean_queue_name(q).ok_or_else(|| {
                ApiError::BadRequest("队列名只允许字母数字与 -_.，长度 1~64".into())
            })?),
            None => cur.get::<Option<String>, _>("queue"),
        };
    let driver: Option<String> = match body.driver.as_deref() {
        Some(s) if s.trim().is_empty() => None,
        Some(s) => Some(s.trim().to_string()),
        None => cur.get::<Option<String>, _>("driver"),
    };
    sqlx::query(
        "UPDATE printers SET name=?2, host=?3, port=?4, protocol=?5, is_default=?6, queue=?7, driver=?8, updated_at=?9 WHERE id=?1",
    )
    .bind(&id)
    .bind(&name)
    .bind(&host)
    .bind(port)
    .bind(protocol)
    .bind(set_default)
    .bind(&queue)
    .bind(&driver)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    // 允许显式取消唯一默认：打印解析会回落到最早创建的一台，不再立刻把同一台设回，
    // 否则用户看到的是“取消默认无效”。删除打印机时仍会自动补一台默认。
    tx.commit().await?;

    let r = sqlx::query(&format!("SELECT {COLS} FROM printers WHERE id=?1"))
        .bind(&id)
        .fetch_one(&st.pool)
        .await?;
    Ok(Json(row_to_printer(&st.pool, &r).await))
}

pub async fn remove(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;
    let cur = sqlx::query("SELECT id, is_default FROM printers WHERE id=?1")
        .bind(&id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or_else(|| ApiError::NotFound("打印机不存在".into()))?;
    let was_default: i64 = cur.get("is_default");
    let mut tx = st.pool.begin().await?;
    sqlx::query("DELETE FROM printers WHERE id=?1")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    if was_default != 0 {
        sqlx::query("UPDATE printers SET is_default=1 WHERE id=(SELECT id FROM printers ORDER BY created_at LIMIT 1)")
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    tracing::info!(by = %user.username, printer = %id, "printer removed");
    Ok(Json(json!({ "ok": true })))
}

/// 连接检测：TCP 端口 + IPP 属性，返回型号与状态供前端展示
#[derive(Debug, Default, Clone)]
struct DetectInfo {
    reachable: bool,
    address: String,
    latency_ms: u64,
    name: Option<String>,
    model: Option<String>,
    state: Option<String>,
    state_reasons: Option<String>,
    accepting_jobs: Option<bool>,
    formats: Vec<String>,
    source: Option<String>,
    open_ports: Vec<u16>,
    hints: Vec<String>,
    message: String,
}

impl DetectInfo {
    fn to_json(&self) -> Value {
        json!({
            "reachable": self.reachable,
            "address": self.address,
            "latencyMs": self.latency_ms,
            "name": self.name,
            "model": self.model,
            "state": self.state,
            "stateText": state_text(self.state.as_deref()),
            "stateReasons": self.state_reasons,
            "acceptingJobs": self.accepting_jobs,
            "formats": self.formats,
            "source": self.source,
            "openPorts": self.open_ports,
            "hints": self.hints,
            "message": self.message,
        })
    }

    fn display_name(&self, fallback: &str) -> String {
        self.model
            .clone()
            .or_else(|| self.name.clone())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    }
}

/// 轻量探活：只连记录里的端口，供列表刷新用，避免每台都做完整 IPP 查询
async fn light_probe(host: &str, port: i64) -> bool {
    let scheme = uri_scheme(host);
    let (h, p) = if scheme.is_some() {
        match uri_host_port(host, port) {
            Some(v) => v,
            None => return false,
        }
    } else {
        (host.to_string(), port)
    };
    if !(1..=65535).contains(&p) {
        return false;
    }
    matches!(
        tokio::time::timeout(
            Duration::from_millis(1500),
            TcpStream::connect((h.as_str(), p as u16))
        )
        .await,
        Ok(Ok(_))
    )
}

async fn tcp_open(host: &str, port: u16, timeout: Duration) -> Option<u128> {
    let started = std::time::Instant::now();
    match tokio::time::timeout(timeout, TcpStream::connect((host, port))).await {
        Ok(Ok(_)) => Some(started.elapsed().as_millis()),
        _ => None,
    }
}

/// 完整连接检测。普通地址会同时探 9100/631/80，拿到更多可操作信息。
async fn probe_target(host: &str, port: i64, protocol: &str) -> DetectInfo {
    let host = host.trim();
    let mut info = DetectInfo {
        address: if host.contains("://") {
            host.to_string()
        } else {
            format!("{host}:{port}")
        },
        ..Default::default()
    };

    if let Some(scheme) = uri_scheme(host) {
        let default = if scheme == "ipp" || scheme == "ipps" {
            631
        } else {
            9100
        };
        let Some((h, p)) = uri_host_port(host, default) else {
            info.message = "URI 不合法：应形如 ipp://192.168.1.20:631/ipp/print".into();
            return info;
        };
        if (1..=65535).contains(&p) {
            if let Some(ms) = tcp_open(&h, p as u16, Duration::from_secs(3)).await {
                info.reachable = true;
                info.latency_ms = ms as u64;
                info.open_ports.push(p as u16);
                if scheme == "ipp" {
                    if let Some(attrs) = ipp_query(&h, p as u16).await {
                        apply_ipp(&mut info, attrs);
                    }
                }
            }
        }
        if info.reachable {
            info.message = format!("已连接 {}", info.address);
        } else {
            info.message = format!("无法连接 {}，检查设备地址与网络", info.address);
            info.hints.push("确认打印机已联网，且与服务器在同一网段；USB 打印机请先用 printer-ipp 等容器网络化后按 IPP 接入".into());
        }
        return info;
    }

    let want = if (1..=65535).contains(&port) {
        port as u16
    } else {
        9100
    };
    let mut ports: Vec<u16> = vec![want, 9100, 631, 515, 80];
    ports.sort_unstable();
    ports.dedup();
    let hits: Vec<u16> = futures_util::stream::iter(ports)
        .map(|p| async move { (p, tcp_open(host, p, Duration::from_millis(1800)).await) })
        .buffer_unordered(5)
        .filter_map(|(p, ms)| async move { ms.map(|ms| (p, ms)) })
        .collect::<Vec<(u16, u128)>>()
        .await
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    info.open_ports = {
        let mut v = hits.clone();
        v.sort_unstable();
        v
    };
    info.reachable = info.open_ports.contains(&want);
    if info.reachable {
        if let Some(ms) = tcp_open(host, want, Duration::from_secs(2)).await {
            info.latency_ms = ms as u64;
        }
    }

    // 非标准 IPP 端口（如端口映射到 8631）也要能读到属性：
    // 协议选 IPP 时查指定端口，否则优先标准 631
    let ipp_port = if protocol == "ipp" && info.open_ports.contains(&want) {
        Some(want)
    } else if info.open_ports.contains(&631) {
        Some(631)
    } else {
        None
    };
    if let Some(p) = ipp_port {
        if let Some(attrs) = ipp_query(host, p).await {
            apply_ipp(&mut info, attrs);
        }
    }
    if info.name.is_none() && info.open_ports.contains(&80) {
        if let Some(t) = http_title(host, 80).await {
            info.name = Some(t);
            info.source = Some("web".into());
        }
    }
    if info.open_ports.contains(&9100) && info.model.is_none() && info.name.is_none() {
        info.name = Some(format!("打印机 {host}"));
        info.source = Some("port".into());
    }

    if info.reachable {
        info.message = if let Some(model) = info.model.clone().or(info.name.clone()) {
            format!("已连接 {model}")
        } else {
            format!("已连接 {}（端口可达）", info.address)
        };
        if info.state.is_some() {
            info.message = format!("{} · {}", info.message, state_text(info.state.as_deref()));
        }
        if info.open_ports.contains(&631) {
            info.hints.push(
                "631(IPP) 可用：优先选 IPP，CUPS 会自动把图片转成打印机认识的格式；9100(RAW) 不做格式转换"
                    .into(),
            );
        } else if info.open_ports.contains(&9100) && protocol != "raw" {
            info.hints
                .push("9100(RAW) 也可用；如 IPP 不稳定可切换到 Socket 协议".into());
        }
    } else {
        info.message = format!("无法连接 {}：端口无响应", info.address);
        if info.open_ports.contains(&631) {
            info.hints.push(format!(
                "端口 {} 不通，但 631(IPP) 开放：把协议改为 IPP 后重试",
                want
            ));
        } else if info.open_ports.contains(&9100) {
            info.hints.push(format!(
                "端口 {} 不通，但 9100(RAW) 开放：把协议改为 Socket/RAW 后重试",
                want
            ));
        } else if !info.open_ports.is_empty() {
            info.hints.push(format!(
                "开放端口：{}，确认打印机使用的打印端口",
                info.open_ports
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(" / ")
            ));
        } else {
            info.hints
                .push("检查打印机电源与网线/Wi-Fi；在路由器后台确认打印机 IP 是否变化".into());
            info.hints.push(
                "USB 打印机请先用 printer-ipp 等容器把 USB 口网络化，再按 IPP/Socket 接入".into(),
            );
        }
    }
    info
}

fn apply_ipp(info: &mut DetectInfo, attrs: IppInfo) {
    if attrs.name.is_some() {
        info.name = attrs.name;
    }
    if attrs.model.is_some() {
        info.model = attrs.model;
    }
    if attrs.state.is_some() {
        info.state = attrs.state;
    }
    if attrs.reasons.is_some() {
        info.state_reasons = attrs.reasons;
    }
    if attrs.accepting_jobs.is_some() {
        info.accepting_jobs = attrs.accepting_jobs;
    }
    info.formats = attrs.formats;
    info.source = Some("ipp".into());
}

/* ---------------- IPP：读打印机名称 / 型号 / 状态 ---------------- */

#[derive(Debug, Default, Clone)]
struct IppInfo {
    name: Option<String>,
    model: Option<String>,
    state: Option<String>,
    reasons: Option<String>,
    accepting_jobs: Option<bool>,
    formats: Vec<String>,
}

fn push_ipp_attr(buf: &mut Vec<u8>, tag: u8, name: &str, value: &[u8]) {
    buf.push(tag);
    buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
    buf.extend_from_slice(name.as_bytes());
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value);
}

fn push_ipp_multi(buf: &mut Vec<u8>, tag: u8, name: &str, values: &[&str]) {
    for (i, v) in values.iter().enumerate() {
        buf.push(tag);
        if i == 0 {
            buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
            buf.extend_from_slice(name.as_bytes());
        } else {
            buf.extend_from_slice(&0u16.to_be_bytes());
        }
        buf.extend_from_slice(&(v.len() as u16).to_be_bytes());
        buf.extend_from_slice(v.as_bytes());
    }
}

fn ipp_get_printer_request(host: &str, port: u16, path: &str) -> Vec<u8> {
    let mut buf = vec![0x02, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x01, 0x01];
    push_ipp_attr(&mut buf, 0x47, "attributes-charset", b"utf-8");
    push_ipp_attr(&mut buf, 0x48, "attributes-natural-language", b"en");
    let uri = format!("ipp://{host}:{port}{path}");
    push_ipp_attr(&mut buf, 0x45, "printer-uri", uri.as_bytes());
    push_ipp_multi(
        &mut buf,
        0x44,
        "requested-attributes",
        &[
            "printer-name",
            "printer-info",
            "printer-make-and-model",
            "printer-state",
            "printer-state-reasons",
            "printer-is-accepting-jobs",
            "printer-location",
            "document-format-supported",
        ],
    );
    buf.push(0x03);
    buf
}

/// 向打印机发 IPP Get-Printer-Attributes。先试标准 /ipp/print，再试根路径。
async fn ipp_query(host: &str, port: u16) -> Option<IppInfo> {
    for path in ["/ipp/print", "/ipp/printer", "/"] {
        let body = ipp_get_printer_request(host, port, path);
        // 标准 IPP 走 HTTP POST；打印机通常 1~2 秒内返回
        let Some((status, resp)) = http_post(
            host,
            port,
            path,
            "application/ipp",
            &body,
            Duration::from_secs(3),
        )
        .await
        else {
            continue;
        };
        if status == 200 {
            if let Some(info) = parse_ipp(&resp) {
                return Some(info);
            }
        }
    }
    None
}

async fn http_post(
    host: &str,
    port: u16,
    path: &str,
    content_type: &str,
    body: &[u8],
    timeout: Duration,
) -> Option<(u16, Vec<u8>)> {
    let mut s = tokio::time::timeout(
        Duration::from_millis(1200),
        TcpStream::connect((host, port)),
    )
    .await
    .ok()?
    .ok()?;
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    tokio::time::timeout(Duration::from_secs(2), s.write_all(req.as_bytes()))
        .await
        .ok()?
        .ok()?;
    tokio::time::timeout(Duration::from_secs(2), s.write_all(body))
        .await
        .ok()?
        .ok()?;

    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() || buf.len() > 2 * 1024 * 1024 {
            break;
        }
        match tokio::time::timeout(left, s.read(&mut tmp)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                buf.extend_from_slice(&tmp[..n]);
                // 打印机常忽略 Connection: close，读完 Content-Length / chunked 结尾就停，
                // 否则每次连接都要白等一个超时
                if http_response_complete(&buf) {
                    break;
                }
            }
            _ => break,
        }
    }
    parse_http_response(&buf)
}

fn http_response_complete(buf: &[u8]) -> bool {
    let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..split]);
    let body = &buf[split + 4..];
    let mut chunked = false;
    let mut content_len: Option<usize> = None;
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if k == "content-length" {
                content_len = v.parse().ok();
            }
        }
    }
    if chunked {
        body.ends_with(b"0\r\n\r\n") || body.ends_with(b"0\r\n")
    } else if let Some(n) = content_len {
        body.len() >= n
    } else {
        false
    }
}

fn parse_http_response(buf: &[u8]) -> Option<(u16, Vec<u8>)> {
    let split = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buf[..split]);
    let body = &buf[split + 4..];
    let status = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    let mut chunked = false;
    let mut content_len: Option<usize> = None;
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if k == "content-length" {
                content_len = v.parse().ok();
            }
        }
    }
    let body = if chunked {
        dechunk(body)
    } else if let Some(n) = content_len {
        body.get(..n).unwrap_or(body).to_vec()
    } else {
        body.to_vec()
    };
    Some((status, body))
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = String::from_utf8_lossy(&data[..pos]);
        let size =
            usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
        data = &data[pos + 2..];
        if size == 0 || data.len() < size {
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

/// 解析 IPP 响应体（8 字节头 + 属性组）。只取展示需要的字段。
fn parse_ipp(data: &[u8]) -> Option<IppInfo> {
    if data.len() < 8 {
        return None;
    }
    let status = u16::from_be_bytes([data[2], data[3]]);
    if status > 0x0002 {
        return None;
    }
    let mut out = IppInfo::default();
    let mut reasons: Vec<String> = Vec::new();
    // IPP 多值属性的第 2 个起 name-length=0，需要沿用上一个属性名；
    // 否则 document-format-supported 只会读到第一个 application/octet-stream。
    let mut last_name = String::new();
    let mut i = 8usize;
    while i < data.len() {
        let tag = data[i];
        i += 1;
        if tag == 0x03 {
            break;
        }
        if tag <= 0x05 {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let nlen = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        i += 2;
        if i + nlen > data.len() {
            break;
        }
        let name = if nlen == 0 {
            last_name.clone()
        } else {
            let n = String::from_utf8_lossy(&data[i..i + nlen]).to_string();
            last_name = n.clone();
            n
        };
        i += nlen;
        if i + 2 > data.len() {
            break;
        }
        let vlen = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        i += 2;
        if i + vlen > data.len() {
            break;
        }
        let val = &data[i..i + vlen];
        i += vlen;
        match name.as_str() {
            "printer-name" => out.name = Some(text(val)),
            "printer-info" => {
                if out.name.is_none() {
                    out.name = Some(text(val));
                }
            }
            "printer-make-and-model" => out.model = Some(text(val)),
            "printer-state" if val.len() >= 4 => {
                out.state = Some(
                    match i32::from_be_bytes([val[0], val[1], val[2], val[3]]) {
                        3 => "idle",
                        4 => "processing",
                        5 => "stopped",
                        _ => "unknown",
                    }
                    .to_string(),
                );
            }
            "printer-state-reasons" => {
                let r = text(val);
                if !r.is_empty() && r != "none" {
                    reasons.push(r);
                }
            }
            "printer-is-accepting-jobs" if !val.is_empty() => {
                out.accepting_jobs = Some(val[0] != 0);
            }
            "document-format-supported" => {
                let f = text(val);
                if !f.is_empty() && out.formats.len() < 24 && !out.formats.contains(&f) {
                    out.formats.push(f);
                }
            }
            _ => {}
        }
    }
    if !reasons.is_empty() {
        out.reasons = Some(reasons.join(", "));
    }
    Some(out)
}

fn text(v: &[u8]) -> String {
    String::from_utf8_lossy(v)
        .trim_matches('\0')
        .trim()
        .to_string()
}

/// 手动连接：检测 → 成功则保存/更新打印机记录，失败不落库
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectReq {
    #[serde(default)]
    pub name: String,
    pub host: String,
    #[serde(default)]
    pub port: Option<i64>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub is_default: Option<bool>,
    #[serde(default)]
    pub queue: Option<String>,
    #[serde(default)]
    pub driver: Option<String>,
}

pub async fn connect(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(body): Json<ConnectReq>,
) -> ApiResult<Json<Value>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;
    let host = body.host.trim();
    if !valid_host(host) {
        return Err(ApiError::BadRequest("IP/主机名/URI 不合法".into()));
    }
    reject_usb_uri(host)?;
    let name = body.name.trim();
    if name.chars().count() > 40 {
        return Err(ApiError::BadRequest("打印机名称需为 1~40 字".into()));
    }
    let protocol = match uri_scheme(host) {
        Some("ipp") | Some("ipps") => "ipp",
        Some("raw") | Some("lpd") => "raw",
        Some(_) => clean_protocol(body.protocol.as_deref()),
        None => clean_protocol(body.protocol.as_deref()),
    }
    .to_string();
    let port = default_port(&protocol, body.port);

    // 实时反馈的核心：先探测，失败直接返回原因，不产生半成品记录
    let info = probe_target(host, port, &protocol).await;
    if !info.reachable {
        tracing::info!(by = %user.username, %host, port, "printer connect failed: {}", info.message);
        return Ok(Json(json!({
            "ok": false,
            "address": info.address,
            "message": info.message,
            "detected": info.to_json(),
        })));
    }

    let detected_name = info.display_name(&format!("打印机 {host}"));
    let wanted_name: String = if !name.is_empty() {
        name.to_string()
    } else {
        detected_name.chars().take(40).collect()
    };
    let queue =
        match body.queue.as_deref().filter(|q| !q.trim().is_empty()) {
            Some(q) => Some(clean_queue_name(q).ok_or_else(|| {
                ApiError::BadRequest("队列名只允许字母数字与 -_.，长度 1~64".into())
            })?),
            None => None,
        };
    let driver = body
        .driver
        .as_deref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let existing = sqlx::query(&format!(
        "SELECT {COLS} FROM printers WHERE host=?1 AND port=?2 LIMIT 1"
    ))
    .bind(host)
    .bind(port)
    .fetch_optional(&st.pool)
    .await?;
    let ts = now();
    let id = if let Some(cur) = existing {
        let id: String = cur.get("id");
        let cur_name: String = cur.get("name");
        let final_name = if !name.is_empty() || cur_name.trim().is_empty() {
            wanted_name
        } else {
            cur_name
        };
        let is_default: i64 = cur.get("is_default");
        let mut tx = st.pool.begin().await?;
        if body.is_default == Some(true) {
            sqlx::query("UPDATE printers SET is_default=0")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "UPDATE printers SET name=?2, protocol=?3, is_default=?4, queue=COALESCE(?5,queue),
                    driver=COALESCE(?6,driver), last_status='reachable', last_seen_at=?7,
                    model=COALESCE(?8,model), state=?9, state_reasons=?10, updated_at=?7
             WHERE id=?1",
        )
        .bind(&id)
        .bind(&final_name)
        .bind(&protocol)
        .bind(if body.is_default.unwrap_or(false) || is_default != 0 {
            1
        } else {
            0
        })
        .bind(&queue)
        .bind(&driver)
        .bind(&ts)
        .bind(&info.model)
        .bind(&info.state)
        .bind(&info.state_reasons)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        tracing::info!(by = %user.username, %id, %host, "printer updated by connect");
        id
    } else {
        let id = uuid::Uuid::new_v4().to_string();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM printers")
            .fetch_one(&st.pool)
            .await?;
        let is_default = body.is_default.unwrap_or(false) || count == 0;
        let mut tx = st.pool.begin().await?;
        if is_default {
            sqlx::query("UPDATE printers SET is_default=0")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "INSERT INTO printers
                (id,name,host,port,protocol,is_default,queue,driver,last_status,last_seen_at,
                 model,state,state_reasons,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'reachable',?9,?10,?11,?12,?9,?9)",
        )
        .bind(&id)
        .bind(&wanted_name)
        .bind(host)
        .bind(port)
        .bind(&protocol)
        .bind(if is_default { 1 } else { 0 })
        .bind(&queue)
        .bind(&driver)
        .bind(&ts)
        .bind(&info.model)
        .bind(&info.state)
        .bind(&info.state_reasons)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        tracing::info!(by = %user.username, %id, %host, "printer added by connect");
        id
    };

    let r = sqlx::query(&format!("SELECT {COLS} FROM printers WHERE id=?1"))
        .bind(&id)
        .fetch_one(&st.pool)
        .await?;
    let printer = row_to_printer(&st.pool, &r).await;
    let mut message = info.message.clone();
    let model = info.model.clone().unwrap_or_default();
    if !model.is_empty() && printer.name != model {
        message = format!("{message}（型号 {model}）");
    }
    Ok(Json(json!({
        "ok": true,
        "address": info.address,
        "message": message,
        "printer": printer,
        "detected": info.to_json(),
    })))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaTypeCap {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterCaps {
    pub available: bool,
    #[serde(default)]
    pub papers: Vec<String>,
    #[serde(default)]
    pub borderless: Vec<String>,
    #[serde(default)]
    pub quality: Vec<String>,
    #[serde(default)]
    pub color_modes: Vec<String>,
    #[serde(default)]
    pub media_types: Vec<MediaTypeCap>,
    #[serde(default)]
    pub message: Option<String>,
}

/// 读取 CUPS 队列 PPD 的可选项。`lpoptions -l` 的格式是
/// `PageSize/Media Size: A4 *4x6 4x6.Borderless ...`。
fn parse_queue_options(out: &str) -> HashMap<String, Vec<(String, bool)>> {
    let mut map = HashMap::new();
    for line in out.lines() {
        let Some((left, right)) = line.split_once(':') else {
            continue;
        };
        let key = left.split('/').next().unwrap_or(left).trim();
        if key.is_empty() {
            continue;
        }
        let values = right
            .split_whitespace()
            .filter(|v| !v.is_empty())
            .map(|v| {
                let is_default = v.starts_with('*');
                (v.trim_start_matches('*').to_string(), is_default)
            })
            .collect::<Vec<_>>();
        if !values.is_empty() {
            map.insert(key.to_string(), values);
        }
    }
    map
}

fn parse_caps(out: &str) -> PrinterCaps {
    let opts = parse_queue_options(out);
    let mut caps = PrinterCaps::default();

    let mut papers = Vec::new();
    let mut borderless = Vec::new();
    if let Some(values) = opts.get("PageSize") {
        for (value, _) in values {
            if value.starts_with("Custom.") {
                continue;
            }
            let base = value.strip_suffix(".Borderless").unwrap_or(value);
            let base = base.to_ascii_lowercase();
            if !papers.contains(&base) {
                papers.push(base.clone());
            }
            if value.ends_with(".Borderless") && !borderless.contains(&base) {
                borderless.push(base);
            }
        }
    }
    caps.available = !papers.is_empty();
    caps.papers = papers;
    caps.borderless = borderless;

    if let Some(values) = opts.get("cupsPrintQuality") {
        for (value, _) in values {
            let v = value.to_ascii_lowercase();
            if matches!(v.as_str(), "draft" | "normal" | "high") && !caps.quality.contains(&v) {
                caps.quality.push(v);
            }
        }
    }
    if caps.quality.is_empty() {
        caps.quality = vec!["normal".into()];
    }

    if let Some(values) = opts.get("ColorModel") {
        for (value, _) in values {
            match value.as_str() {
                "Gray" | "Grayscale" | "Monochrome"
                    if !caps.color_modes.contains(&"monochrome".to_string()) =>
                {
                    caps.color_modes.push("monochrome".into());
                }
                "RGB" | "Color" if !caps.color_modes.contains(&"color".to_string()) => {
                    caps.color_modes.push("color".into());
                }
                _ => {}
            }
        }
    }
    if caps.color_modes.is_empty() {
        caps.color_modes = vec!["color".into()];
    }

    if let Some(values) = opts.get("MediaType") {
        for (value, _) in values {
            let (key, label) = match value.as_str() {
                "Stationery" => ("plain", "普通纸"),
                "PhotographicGlossy" => ("photo", "照片纸"),
                "StationeryInkjet" => ("inkjet", "喷墨纸"),
                "Com.brotherBp71" => ("brother-bp71", "兄弟专用纸"),
                other => (other, other),
            };
            if !caps.media_types.iter().any(|m| m.value == key) {
                caps.media_types.push(MediaTypeCap {
                    value: key.to_string(),
                    label: label.to_string(),
                });
            }
        }
    }
    if caps.media_types.is_empty() {
        caps.media_types.push(MediaTypeCap {
            value: "plain".into(),
            label: "普通纸".into(),
        });
    }
    caps
}

/// Fallback shape when the queue/PPD cannot be read or created.
fn caps_unavailable(message: String) -> PrinterCaps {
    PrinterCaps {
        available: false,
        quality: vec!["normal".into()],
        color_modes: vec!["color".into()],
        media_types: vec![MediaTypeCap {
            value: "plain".into(),
            label: "普通纸".into(),
        }],
        message: Some(message),
        ..Default::default()
    }
}

/// 读取某个 CUPS 队列的 PPD 选项。队列不存在/PPD 未生成时返回错误。
pub async fn queue_capabilities(queue: &str) -> anyhow::Result<PrinterCaps> {
    let out = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::process::Command::new("lpoptions")
            .arg("-p")
            .arg(queue)
            .arg("-l")
            .output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("lpoptions 超时"))??;
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() || stderr.to_ascii_lowercase().contains("unable to get ppd") {
        anyhow::bail!(
            "读取打印选项失败：{}",
            if stderr.trim().is_empty() {
                "CUPS 未生成 PPD"
            } else {
                stderr.trim()
            }
        );
    }
    let caps = parse_caps(&String::from_utf8_lossy(&out.stdout));
    if !caps.available {
        anyhow::bail!("PPD 中没有可用的纸张选项");
    }
    Ok(caps)
}

/// GET /api/v1/printers/{id}/capabilities —— 打印机支持的纸张/无边距/质量/颜色/纸张类型
pub async fn capabilities(
    State(st): State<AppState>,
    _user: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<PrinterCaps>> {
    // 正常情况下只读已有队列的 PPD。CUPS 队列在容器重建后会消失，而打印机
    // 记录仍在数据库里；此时（且仅在此时）按需重建一次，再返回真实选项。
    // 重建被 QUEUE_LOCK 串行化，不会让并发请求重复执行 lpadmin。
    let row: Option<Option<String>> =
        sqlx::query_scalar("SELECT queue FROM printers WHERE id=?1")
            .bind(&id)
            .fetch_optional(&st.pool)
            .await?;
    let Some(explicit) = row else {
        return Err(ApiError::NotFound("打印机不存在".into()));
    };
    let queue = clean_queue_name(&queue_of(&id, explicit.as_deref()))
        .ok_or_else(|| ApiError::BadRequest("打印机队列名非法".into()))?;
    if let Ok(caps) = queue_capabilities(&queue).await {
        return Ok(Json(caps));
    }

    let _guard = QUEUE_LOCK.lock().await;
    // Another request may have created it while we waited.
    if let Ok(caps) = queue_capabilities(&queue).await {
        return Ok(Json(caps));
    }
    if let Err(e) = ensure_queue(&st, Some(&id)).await {
        return Ok(Json(caps_unavailable(format!("打印机队列未就绪：{e}"))));
    }
    match queue_capabilities(&queue).await {
        Ok(caps) => Ok(Json(caps)),
        Err(e) => Ok(Json(caps_unavailable(e.to_string()))),
    }
}

/// 探活：完整检测（端口/IPP），并把型号与状态写回记录
pub async fn probe(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;
    let cur = sqlx::query(&format!("SELECT {COLS} FROM printers WHERE id=?1"))
        .bind(&id)
        .fetch_optional(&st.pool)
        .await?
        .ok_or_else(|| ApiError::NotFound("打印机不存在".into()))?;
    let host: String = cur.get("host");
    let port: i64 = cur.get("port");
    let protocol: String = cur.get("protocol");
    let info = probe_target(&host, port, &protocol).await;
    let status = if info.reachable {
        "reachable"
    } else {
        "unreachable"
    };
    sqlx::query(
        "UPDATE printers SET last_seen_at=?2, last_status=?3, model=COALESCE(?4,model),
                state=?5, state_reasons=?6, updated_at=?2 WHERE id=?1",
    )
    .bind(&id)
    .bind(now())
    .bind(status)
    .bind(&info.model)
    .bind(&info.state)
    .bind(&info.state_reasons)
    .execute(&st.pool)
    .await?;
    Ok(Json(json!({
        "ok": info.reachable,
        "address": info.address,
        "status": status,
        "message": info.message,
        "detected": info.to_json(),
    })))
}

/* ---------------- 局域网自动扫描 ---------------- */

#[derive(Deserialize)]
pub struct ScanQuery {
    #[serde(default)]
    pub subnet: Option<String>,
}

/// 本机出口 IP（UDP connect 不发包，只取路由选中的源地址）
fn local_v4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("223.5.5.5:53").ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        _ => None,
    }
}

/// 接受 `192.168.1` / `192.168.1.0/24` 形式，取前三段
fn parse_prefix(s: &str) -> Option<[u8; 3]> {
    let head = s.trim().split('/').next().unwrap_or("").trim();
    let parts: Vec<&str> = head.split('.').filter(|p| !p.is_empty()).collect();
    if parts.len() < 3 {
        return None;
    }
    Some([
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ])
}

fn html_title(body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let start = lower.find("<title>")? + 7;
    let end = lower[start..].find("</title>")? + start;
    let raw = body.get(start..end)?.trim();
    let t = raw
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace(['\n', '\r', '\t'], " ");
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        None
    } else {
        Some(t.chars().take(48).collect())
    }
}

/// 读设备 web 页标题当打印机名（Brother 等机型的首页 title 就是型号）
async fn http_title(host: &str, port: u16) -> Option<String> {
    let mut s = tokio::time::timeout(Duration::from_millis(500), TcpStream::connect((host, port)))
        .await
        .ok()?
        .ok()?;
    let req = format!(
        "GET / HTTP/1.0\r\nHost: {host}\r\nUser-Agent: ar-portrait-scan\r\nConnection: close\r\n\r\n"
    );
    tokio::time::timeout(Duration::from_millis(500), s.write_all(req.as_bytes()))
        .await
        .ok()?
        .ok()?;
    let mut buf = vec![0u8; 8192];
    let n = tokio::time::timeout(Duration::from_millis(700), s.read(&mut buf))
        .await
        .ok()?
        .ok()?;
    html_title(&String::from_utf8_lossy(&buf[..n]))
}

/// 自动扫描局域网打印机：只探打印端口 9100(socket/RAW)、631(IPP)、515(LPD)
///
/// 容器多为 bridge 网络，探测靠宿主机 NAT 出去，因此按「指定网段 → 已保存打印机网段
/// → 本机网段 → 常见家用网段」取最多 6 个 /24。
/// 每 IP 只探 3 个打印端口；默认 192 并发、300ms 超时，单个 /24 约 1~3 秒。
/// 并发/超时可用 `AR_SCAN_CONCURRENCY` / `AR_SCAN_TIMEOUT_MS` 调整（USB 转网络
/// 打印服务器建议 16 并发、800ms）。指定 `?subnet=192.168.1` 时只扫该网段，
/// 不再追加常见网段兜底；格式不合法直接返回 400，避免静默退化成全量扫描。
pub async fn scan(
    State(st): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Query(q): Query<ScanQuery>,
) -> ApiResult<Json<Value>> {
    require_admin(&user)?;
    auth::check_csrf(&user, &headers)?;
    let started = std::time::Instant::now();

    let local = local_v4();
    let explicit = match q.subnet.as_deref() {
        Some(s) => Some(parse_prefix(s).ok_or_else(|| {
            ApiError::BadRequest("subnet 格式不合法，应形如 192.168.1".into())
        })?),
        None => None,
    };
    let mut prefixes: Vec<[u8; 3]> = Vec::new();
    let rows = sqlx::query("SELECT host, port FROM printers")
        .fetch_all(&st.pool)
        .await?;
    if let Some(p) = explicit {
        // 指定网段时只扫这一个 /24：之前仍追加 4 个兜底网段，用户填了网段也要等 30 秒。
        prefixes.push(p);
    } else {
        // 已配置的打印机所在网段优先扫（AR_PRINTER_HOST 常见就是打印机 IP）
        if let Ok(h) = std::env::var("AR_PRINTER_HOST") {
            if let Some(p) = parse_prefix(&h) {
                prefixes.push(p);
            }
        }
        // Web 里已连接的打印机网段也要优先扫：用户手动填过一次地址后，
        // 下次自动扫描就不该再漏掉它所在的 /24。
        for r in &rows {
            let host: String = r.get("host");
            if let Some(p) = parse_prefix(&host) {
                prefixes.push(p);
            }
        }
        if let Some(ip) = local {
            let o = ip.octets();
            // docker 默认网桥（172.17~172.31）扫了没意义，只会挤占名额
            let docker_bridge = o[0] == 172 && (17..=31).contains(&o[1]);
            if !docker_bridge {
                prefixes.push([o[0], o[1], o[2]]);
            }
        }
        // 常见家用网段兜底；只保留确定常见的，10.0.0.0/192.168.3.0 等交给 ?subnet= 指定
        for p in [
            [192u8, 168, 1],
            [192, 168, 0],
            [192, 168, 31],
            [192, 168, 2],
        ] {
            prefixes.push(p);
        }
    }
    let mut uniq: Vec<[u8; 3]> = Vec::new();
    for p in prefixes {
        if !uniq.contains(&p) {
            uniq.push(p);
        }
    }
    uniq.truncate(6);

    let concurrency = std::env::var("AR_SCAN_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(192)
        .clamp(1, 512);
    let timeout_ms = std::env::var("AR_SCAN_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(300)
        .clamp(50, 5000);

    let mut targets: Vec<(String, u16)> = Vec::new();
    for p in &uniq {
        for host in 1u16..=254 {
            let ip = format!("{}.{}.{}.{}", p[0], p[1], p[2], host);
            // 只探打印端口：9100 socket / 631 IPP / 515 LPD（80 管理页与 54921 太慢且误报多，已移除）
            for port in [9100u16, 631, 515] {
                targets.push((ip.clone(), port));
            }
        }
    }
    let total = targets.len();

    let hits: Vec<(String, u16)> = futures_util::stream::iter(targets)
        .map(|(ip, port)| async move {
            let ok = matches!(
                tokio::time::timeout(
                    Duration::from_millis(timeout_ms),
                    TcpStream::connect((ip.as_str(), port))
                )
                .await,
                Ok(Ok(_))
            );
            if ok {
                Some((ip, port))
            } else {
                None
            }
        })
        .buffer_unordered(concurrency)
        .filter_map(|x| async move { x })
        .collect()
        .await;

    let mut by_ip: std::collections::BTreeMap<String, [bool; 3]> =
        std::collections::BTreeMap::new();
    for (ip, port) in hits {
        let e = by_ip.entry(ip).or_insert([false; 3]);
        let idx = match port {
            9100 => 0,
            631 => 1,
            _ => 2,
        };
        e[idx] = true;
    }

    let existing: Vec<(String, i64)> = rows
        .iter()
        .map(|r| (r.get::<String, _>("host"), r.get::<i64, _>("port")))
        .collect();

    // 能走到这里的都是命中了打印端口的主机，直接进入标题抓取
    let need_title: Vec<String> = by_ip.keys().cloned().collect();
    let titles: Vec<(String, Option<String>)> = futures_util::stream::iter(need_title)
        .map(|ip| async {
            // IPP 631 的网页标题通常就是打印机型号；80 端口可能被 NAS/路由器占用，
            // 所以先问 631，再退回 80。
            let mut t = http_title(&ip, 631).await;
            if t.is_none() {
                t = http_title(&ip, 80).await;
            }
            (ip, t)
        })
        .buffer_unordered(24)
        .collect()
        .await;
    let names: std::collections::BTreeMap<String, Option<String>> = titles.into_iter().collect();

    let mut found: Vec<Value> = Vec::new();
    for (ip, f) in by_ip {
        let title = names.get(&ip).and_then(|t| t.clone());
        // 631 优先：raw 9100 不转换格式，图片会被打印机当垃圾丢掉；
        // IPP Everywhere 才能让 CUPS 转成 PWG raster。
        let (port, protocol) = if f[1] {
            (631i64, "ipp")
        } else if f[0] {
            (9100i64, "raw")
        } else {
            // 只有 LPD/Brother 管理口：仍按 socket 9100 预填，用户可改
            (9100i64, "raw")
        };
        let name = title.unwrap_or_else(|| format!("打印机 {ip}"));
        let added = existing.iter().any(|(h, p)| h == &ip && *p == port);
        found.push(json!({
            "host": ip,
            "port": port,
            "protocol": protocol,
            "name": name,
            "uri": device_uri(protocol, &ip, port),
            "added": added,
            "raw": f[0],
            "ipp": f[1],
            "lpd": f[2],
        }));
    }

    Ok(Json(json!({
        "found": found,
        "scanned": total,
        "prefixes": uniq.iter().map(|p| format!("{}.{}.{}", p[0], p[1], p[2])).collect::<Vec<_>>(),
        "localIp": local.map(|ip| ip.to_string()),
        "elapsedMs": started.elapsed().as_millis() as u64,
        "concurrency": concurrency,
        "timeoutMs": timeout_ms,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ipp_body() -> Vec<u8> {
        let mut d = vec![0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01];
        push_ipp_attr(&mut d, 0x47, "attributes-charset", b"utf-8");
        push_ipp_attr(&mut d, 0x42, "printer-name", b"Brother DCP-T425W");
        push_ipp_attr(
            &mut d,
            0x41,
            "printer-make-and-model",
            b"Brother DCP-T425W series",
        );
        let state = 3i32.to_be_bytes();
        push_ipp_attr(&mut d, 0x23, "printer-state", &state);
        push_ipp_attr(&mut d, 0x44, "printer-state-reasons", b"media-empty");
        push_ipp_attr(&mut d, 0x21, "printer-is-accepting-jobs", &[1]);
        push_ipp_attr(&mut d, 0x49, "document-format-supported", b"image/jpeg");
        push_ipp_attr(
            &mut d,
            0x49,
            "document-format-supported",
            b"application/pdf",
        );
        d.push(0x03);
        d
    }

    #[test]
    fn parses_ipp_printer_attributes() {
        let info = parse_ipp(&ipp_body()).expect("IPP 响应应能解析");
        assert_eq!(info.name.as_deref(), Some("Brother DCP-T425W"));
        assert_eq!(info.model.as_deref(), Some("Brother DCP-T425W series"));
        assert_eq!(info.state.as_deref(), Some("idle"));
        assert_eq!(info.accepting_jobs, Some(true));
        assert_eq!(info.reasons.as_deref(), Some("media-empty"));
        assert_eq!(info.formats, vec!["image/jpeg", "application/pdf"]);
    }

    #[test]
    fn parses_ipp_multi_value_zero_length_names() {
        // IPP 多值属性第 2 个起 name-length=0；Brother DCP-T425W 就靠这个
        // 返回 application/octet-stream/image/pwg-raster/application/vnd.brother-hbp。
        let mut d = vec![0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01];
        push_ipp_multi(
            &mut d,
            0x49,
            "document-format-supported",
            &[
                "application/octet-stream",
                "image/pwg-raster",
                "application/vnd.brother-hbp",
            ],
        );
        d.push(0x03);
        let info = parse_ipp(&d).expect("IPP 响应应能解析");
        assert_eq!(
            info.formats,
            vec![
                "application/octet-stream",
                "image/pwg-raster",
                "application/vnd.brother-hbp"
            ]
        );
    }

    #[test]
    fn rejects_non_success_ipp_status() {
        let mut body = ipp_body();
        body[3] = 0x05; // client-error-not-found
        assert!(parse_ipp(&body).is_none());
    }

    #[test]
    fn parses_http_chunked_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n3\r\nefg\r\n0\r\n\r\n";
        let (code, body) = parse_http_response(raw).expect("HTTP 响应应能解析");
        assert_eq!(code, 200);
        assert_eq!(body, b"abcdefg");
    }

    #[test]
    fn detects_complete_http_response() {
        assert!(http_response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd"
        ));
        assert!(!http_response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabc"
        ));
        assert!(http_response_complete(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n0\r\n\r\n"
        ));
    }

    #[test]
    fn parses_http_content_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcdEXTRA";
        let (code, body) = parse_http_response(raw).unwrap();
        assert_eq!(code, 200);
        assert_eq!(body, b"abcd");
    }

    #[test]
    fn device_uri_keeps_explicit_scheme() {
        assert_eq!(
            device_uri("ipp", "192.168.1.20", 631),
            "ipp://192.168.1.20:631/ipp/print"
        );
        assert_eq!(
            device_uri("raw", "192.168.1.20", 9100),
            "socket://192.168.1.20:9100"
        );
        assert_eq!(
            device_uri("ipp", "ipp://192.168.1.20/ipp/print", 631),
            "ipp://192.168.1.20/ipp/print"
        );
    }

    #[test]
    fn uri_host_port_handles_ipv4_and_ipv6() {
        assert_eq!(
            uri_host_port("ipp://192.168.1.20:631/ipp/print", 631),
            Some(("192.168.1.20".to_string(), 631))
        );
        assert_eq!(
            uri_host_port("socket://192.168.1.20:9100", 9100),
            Some(("192.168.1.20".to_string(), 9100))
        );
        assert_eq!(
            uri_host_port("ipp://[fe80::1]:631/ipp/print", 631),
            Some(("fe80::1".to_string(), 631))
        );
    }

    #[test]
    fn valid_host_accepts_uri_and_hostname() {
        assert!(valid_host("192.168.1.20"));
        assert!(valid_host("printer.local"));
        assert!(valid_host("ipp://192.168.1.20/ipp/print"));
        assert!(!valid_host(""));
        assert!(!valid_host("bad host"));
        assert!(!valid_host("ipp://192.168.1.20/ipp/print;reboot"));
    }
}
