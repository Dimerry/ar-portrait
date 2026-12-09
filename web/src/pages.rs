//! 子页面：打印队列 / 用户 / 家庭 / 系统
//!
//! 都是与「相册」同级的主内容区页面（`.page` 卡片式布局），
//! 不再使用遮罩弹窗，切换靠左侧导航（`Ctx.nav`）驱动。

use leptos::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{spawn_local, JsFuture};

use crate::api;
use crate::models::*;
use crate::views::{fail, fmt_date, fmt_size, toast, Ctx, PrintDialog};

/* ---------------- 通用小件 ---------------- */

fn head(title: &'static str, sub: String) -> impl IntoView {
    view! {
        <div class="page-head">
            <div>
                <h2>{title}</h2>
                <p class="muted small">{sub}</p>
            </div>
        </div>
    }
}

fn kv(k: &'static str, v: String) -> impl IntoView {
    view! {
        <div class="kv">
            <span class="muted small">{k}</span>
            <b>{v}</b>
        </div>
    }
}

/// 确认框（原生 confirm，避免额外弹窗组件）
fn confirm(msg: &str) -> bool {
    window().confirm_with_message(msg).unwrap_or(false)
}

/// 连接打印机：手动表单与扫描结果行共用同一请求体。
async fn connect_printer_request(
    host: String,
    name: String,
    protocol: String,
    port: i64,
    is_default: bool,
) -> Result<ConnectResp, api::ApiError> {
    let body = serde_json::json!({
        "name": name, "host": host,
        "port": port, "protocol": protocol, "isDefault": is_default,
    });
    api::post::<_, ConnectResp>("/api/v1/printers/connect", &body).await
}

/// 复制文本到剪贴板。
///
/// 不用 `navigator.clipboard`：局域网 http 不是安全上下文，该 API 往往不可用，
/// 直接调用会抛 JS 异常。这里用临时只读 input + `execCommand("copy")`，
/// 兼容 http/https 且由点击手势触发，桌面和移动端都可复制。
pub(crate) fn copy_text(text: &str) -> bool {
    let Some(doc) = window().document() else { return false };
    let Some(body) = doc.body() else { return false };
    let Ok(node) = doc.create_element("input") else { return false };
    let Ok(input) = node.dyn_into::<web_sys::HtmlInputElement>() else { return false };
    input.set_value(text);
    let _ = input.set_attribute("style", "position:fixed;left:-9999px;top:0;opacity:0");
    if body.append_child(&input).is_err() {
        return false;
    }
    input.select();
    // web-sys 没有生成已废弃的 execCommand，这里通过 Reflect 调，避免额外 JS 依赖。
    let ok = js_sys::Reflect::get(doc.as_ref(), &JsValue::from_str("execCommand"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call1(doc.as_ref(), &JsValue::from_str("copy")).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let _ = body.remove_child(&input);
    ok
}

/* ---------------- 打印队列 ---------------- */

#[component]
pub fn PrintQueuePage(ctx: Ctx) -> impl IntoView {
    // 打印机管理 / 默认设置都是 admin-only 接口；普通成员只保留自己的任务列表。
    let is_admin = move || ctx.user.get().map(|u| u.is_admin()).unwrap_or(false);
    let jobs = RwSignal::new(Vec::<PrintJob>::new());
    let jobs_total = RwSignal::new(0i64);
    let printers = RwSignal::new(Vec::<Printer>::new());
    let printer_ok = RwSignal::new(false);
    let backend = RwSignal::new(String::new());
    let filter = RwSignal::new(String::from("all"));

    // 编辑排队中的任务：直接打开和相册一致的预览/微调弹窗
    let dialog = RwSignal::new(None::<PrintDraft>);

    // 打印机表单
    let p_name = RwSignal::new(String::new());
    let p_host = RwSignal::new(String::new());
    let p_port = RwSignal::new(String::from("631"));
    let p_proto = RwSignal::new(String::from("ipp"));
    let p_default = RwSignal::new(true);
    let show_printer_form = RwSignal::new(false);
    // 连接检测：连接中 / 结果（成功、失败都展示原因）
    let connecting = RwSignal::new(false);
    let conn_result = RwSignal::new(Option::<ConnectResp>::None);
    // 局域网自动扫描
    let scanning = RwSignal::new(false);
    let scan_msg = RwSignal::new(String::new());
    let scanned = RwSignal::new(Vec::<ScannedPrinter>::new());
    let scan_subnet = RwSignal::new(String::new());

    // 打印与保留（从系统页迁入，和打印机一起管理）
    let settings = RwSignal::new(SettingsResp::default());
    let print_media = RwSignal::new(String::from("4x6"));
    let print_margin = RwSignal::new(0i64);
    let print_quality = RwSignal::new(String::from("high"));
    let print_color_mode = RwSignal::new(String::from("color"));
    let print_media_type = RwSignal::new(String::from("photo"));
    let keep_days = RwSignal::new(String::from("7"));
    let reload = move || {
        spawn_local(async move {
            // 普通成员没有权限读系统设置/打印机列表；不要每次进页面都打一轮 403。
            let admin = ctx
                .user
                .get_untracked()
                .map(|u| u.is_admin())
                .unwrap_or(false);
            if admin {
                if let Ok(r) = api::get::<SettingsResp>("/api/v1/system/settings").await {
                    print_media.set(r.print_media_default.clone());
                    print_margin.set(r.print_margin_mm);
                    print_quality.set(r.print_quality.clone());
                    print_color_mode.set(r.print_color_mode.clone());
                    print_media_type.set(r.print_media_type.clone());
                    keep_days.set(r.cleanup_keep_days.to_string());
                    settings.set(r);
                }
            }
            if let Ok(r) = api::get::<JobsResp>("/api/v1/print-jobs").await {
                printer_ok.set(r.printer_configured);
                backend.set(r.backend.unwrap_or_default());
                jobs_total.set(r.total);
                jobs.set(r.jobs);
            }
            // 探活是写操作，单独 POST；列表接口保持只读。
            if admin {
                let _ = api::post_empty::<serde_json::Value>("/api/v1/printers/probe-all").await;
                match api::get::<PrintersResp>("/api/v1/printers").await {
                    Ok(r) => {
                        printers.set(r.printers);
                    }
                    Err(e) => fail(ctx, e),
                }
            }
        });
    };
    reload();

    // 打印状态由后台 worker 收敛：页面不刷新就会一直停在「打印中/已提交」。
    // 这里每 6 秒静默拉一次任务列表；正在编辑任务时跳过，避免打断输入。
    let refresh_jobs = move || {
        spawn_local(async move {
            if let Ok(r) = api::get::<JobsResp>("/api/v1/print-jobs").await {
                printer_ok.set(r.printer_configured);
                backend.set(r.backend.unwrap_or_default());
                jobs_total.set(r.total);
                jobs.set(r.jobs);
            }
        });
    };
    let poll = set_interval_with_handle(refresh_jobs, std::time::Duration::from_secs(6)).ok();
    on_cleanup(move || {
        if let Some(h) = poll.as_ref() {
            h.clear();
        }
    });

    // 「连接」：先检测，成功才保存；失败把原因和排查建议直接显示出来
    let connect_printer = move |_| {
        if connecting.get() {
            return;
        }
        let host = p_host.get().trim().to_string();
        if host.is_empty() {
            toast(ctx, "先填打印机 IP 或 IPP 地址");
            return;
        }
        let name = p_name.get().trim().to_string();
        let protocol = p_proto.get();
        let port = p_port.get().parse::<i64>().unwrap_or(631);
        let is_default = p_default.get();
        connecting.set(true);
        conn_result.set(None);
        spawn_local(async move {
            match connect_printer_request(host, name, protocol, port, is_default).await {
                Ok(r) => {
                    if r.ok {
                        let title = r.detected.title();
                        toast(ctx, &format!("连接成功：{title}"));
                        if p_name.get().trim().is_empty() {
                            p_name.set(title);
                        }
                    }
                    conn_result.set(Some(r));
                }
                Err(e) => fail(ctx, e),
            }
            connecting.set(false);
            reload();
        });
    };

    let run_scan = move |_| {
        if scanning.get() {
            return;
        }
        scanning.set(true);
        scan_msg.set(String::from("正在扫描局域网打印机，通常几秒（指定网段更快）…"));
        scanned.set(Vec::new());
        let subnet: String = scan_subnet
            .get()
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        spawn_local(async move {
            let url = if subnet.is_empty() {
                String::from("/api/v1/printers/scan")
            } else {
                format!("/api/v1/printers/scan?subnet={subnet}")
            };
            match api::post_empty::<ScanResp>(&url).await {
                Ok(r) => {
                    let n = r.found.len();
                    let seg = r.prefixes.join(" / ");
                    scan_msg.set(if n == 0 {
                        format!(
                            "已扫描 {seg} 共 {} 个地址，未发现设备；可在右侧填网段重扫，或用「手动连接」直接填 IP",
                            r.scanned
                        )
                    } else {
                        format!(
                            "发现 {n} 台设备（扫描 {seg}，用时 {:.1} 秒）",
                            r.elapsed_ms as f64 / 1000.0
                        )
                    });
                    scanned.set(r.found);
                }
                Err(e) => {
                    scan_msg.set(String::new());
                    fail(ctx, e);
                }
            }
            scanning.set(false);
        });
    };

    // 清空：删掉服务端已结束的任务记录，再重新拉一次列表
    let clear_jobs = move |_| {
        if !confirm("删除已完成 / 已取消 / 失败的打印记录？正在进行的任务会保留。") {
            return;
        }
        spawn_local(async move {
            match api::delete::<serde_json::Value>("/api/v1/print-jobs").await {
                Ok(_) => {
                    toast(ctx, "已清空已结束的任务");
                    reload();
                }
                Err(e) => fail(ctx, e),
            }
        });
    };

    let open_edit = move |id: String| {
        spawn_local(async move {
            match api::get::<JobDetail>(&format!("/api/v1/print-jobs/{id}")).await {
                Ok(d) => {
                    let mode = match d.variant.as_str() {
                        "sheet" => "sheet",
                        "idphoto" => "idphoto",
                        _ => "photo",
                    };
                    let mut transforms = d.transforms.clone();
                    transforms.resize(d.items.len(), PhotoTransform::default());
                    dialog.set(Some(PrintDraft {
                        job_id: Some(d.id),
                        mode: mode.to_string(),
                        items: d.items,
                        copies: d.copies.max(1),
                        paper: d.paper.unwrap_or_else(|| "4x6".into()),
                        printer_id: d.printer_id,
                        id_size: d.id_size.unwrap_or_else(|| "1".into()),
                        note: d.note,
                        margin_mm: d.margin_mm,
                        quality: d.quality,
                        color_mode: d.color_mode,
                        media_type: d.media_type,
                        border_custom: d.border_custom,
                        border_text: d.border_text,
                        border_font: d.border_font,
                        border_size: d.border_size,
                        transforms,
                    }));
                }
                Err(e) => fail(ctx, e),
            }
        });
    };

    let save_settings = move |_| {
        let body = serde_json::json!({
            "printMediaDefault": print_media.get(),
            "printMarginMm": print_margin.get(),
            "printQuality": print_quality.get(),
            "printColorMode": print_color_mode.get(),
            "printMediaType": print_media_type.get(),
            "cleanupKeepDays": keep_days.get().parse::<u64>().unwrap_or(7),
        });
        spawn_local(async move {
            match api::send_json::<_, SettingsResp>("PUT", "/api/v1/system/settings", &body).await {
                Ok(r) => {
                    ctx.print_defaults.set(PrintDefaults {
                        print_media_default: r.print_media_default.clone(),
                        print_margin_mm: r.print_margin_mm,
                        print_quality: r.print_quality.clone(),
                        print_color_mode: r.print_color_mode.clone(),
                        print_media_type: r.print_media_type.clone(),
                    });
                    toast(ctx, "默认设置已保存");
                    reload();
                }
                Err(e) => fail(ctx, e),
            }
        });
    };

    view! {
        {head("打印队列", "任务的派发、重试与取消；打印机、打印默认值与保留设置在这里统一管理".to_string())}

        <Show when=is_admin>
        <section class="pcard">
            <div class="pcard-head">
                <b>"打印机"</b>
            </div>
            <div class="pcard-body">
                <div class="row printer-bar">
                    <p class="muted small grow">
                    {move || if printer_ok.get() {
                        format!("已接入可用打印机，任务会自动派发（后端 {}）", backend.get())
                    } else {
                        "还没有可用打印机：先连接一台，打印任务才会真正送出".to_string()
                    }}
                    </p>
                    <div class="row tight">
                        <input class="search" type="text" placeholder="网段 192.168.1（可留空）"
                            prop:value=move || scan_subnet.get()
                            on:input=move |ev| scan_subnet.set(event_target_value(&ev))/>
                        <button class="btn" disabled=move || scanning.get() on:click=run_scan>
                            {move || if scanning.get() { "扫描中…" } else { "自动扫描" }}
                        </button>
                        <button class="btn" on:click=move |_| show_printer_form.update(|v| *v = !*v)>
                            {move || if show_printer_form.get() { "收起" } else { "手动连接" }}
                        </button>
                        <button class="btn" on:click=move |_| reload()>"刷新"</button>
                    </div>
                </div>
                <Show when=move || show_printer_form.get()>
                    <div class="printer-form">
                        <label class="field name"><span>"名称"</span>
                            <input type="text" placeholder="留空则自动识别，如 客厅打印机"
                                prop:value=move || p_name.get()
                                on:input=move |ev| p_name.set(event_target_value(&ev))/></label>
                        <label class="field host"><span>"地址"</span>
                            <input type="text" placeholder="192.168.1.20 或 ipp://192.168.1.20:631/ipp/print"
                                prop:value=move || p_host.get()
                                on:input=move |ev| p_host.set(event_target_value(&ev))/></label>
                        <label class="field port"><span>"端口"</span>
                            <input type="number"
                                prop:value=move || p_port.get()
                                on:input=move |ev| p_port.set(event_target_value(&ev))/></label>
                        <label class="field protocol"><span>"协议"</span>
                            <select on:change=move |ev| {
                                let v = event_target_value(&ev);
                                p_port.set(if v == "ipp" { String::from("631") } else { String::from("9100") });
                                p_proto.set(v);
                            }>
                                <option value="ipp" selected=move || p_proto.get() == "ipp">"IPP (631)"</option>
                                <option value="socket" selected=move || p_proto.get() == "socket">"Socket (9100)"</option>
                            </select></label>
                        <label class="field default"><span>"默认"</span>
                            <select on:change=move |ev| p_default.set(event_target_value(&ev) == "1")>
                                <option value="1" selected=move || p_default.get()>"是"</option>
                                <option value="0" selected=move || !p_default.get()>"否"</option>
                            </select></label>
                        <button class="btn primary" disabled=move || connecting.get() on:click=connect_printer>
                            {move || if connecting.get() { "连接中…" } else { "连接" }}
                        </button>
                    </div>
                    <p class="muted small">"连接会先探测端口 / IPP 属性，成功后才保存；失败会给出原因和可尝试的端口建议。"</p>
                    {move || connecting.get().then(|| view! {
                        <p class="conn-live">"正在连接打印机，最多约 10 秒…"</p>
                    })}
                    {move || match conn_result.get() {
                        None => view! { <span></span> }.into_any(),
                        Some(r) => {
                            let ok = r.ok;
                            let title = if ok {
                                format!("连接成功 · {}", r.detected.title())
                            } else {
                                "连接失败".to_string()
                            };
                            let addr = r.detected.address.clone();
                            let latency = r.detected.latency_ms;
                            let state = r.detected.state_text.clone();
                            let model = r.detected.model.clone().unwrap_or_default();
                            let reasons = r.detected.state_reasons.clone().unwrap_or_default();
                            let msg = r.message.clone();
                            let hints = r.detected.hints.clone();
                            let meta = if state.is_empty() {
                                format!("{addr} · {latency} ms")
                            } else {
                                format!("{addr} · {latency} ms · {state}")
                            };
                            view! {
                                <div class=if ok { "conn-note ok" } else { "conn-note bad" }>
                                    <b>{title}</b>
                                    <span class="muted small">{meta}</span>
                                    {(!model.is_empty()).then(|| view! {
                                        <span class="muted small">{format!("型号：{model}")}</span>
                                    })}
                                    {(!reasons.is_empty()).then(|| view! {
                                        <span class="muted small">{format!("状态详情：{reasons}")}</span>
                                    })}
                                    <span class="muted small">{msg}</span>
                                    {hints.into_iter().map(|h| view! {
                                        <span class="conn-hint">{format!("· {h}")}</span>
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        }
                    }}
                </Show>

                {move || (!scan_msg.get().is_empty()).then(|| view! {
                    <p class="muted small">{move || scan_msg.get()}</p>
                })}

                <div class="list-col">
                {move || scanned.get().into_iter().map(|d| {
                    let name = d.name.clone();
                    let meta = format!(
                        "{} · {} · {}",
                        d.host,
                        d.uri,
                        match (d.ipp, d.raw) {
                            (true, true) => "IPP 631 + RAW 9100",
                            (true, false) => "IPP 631",
                            _ => "RAW 9100",
                        }
                    );
                    let added = d.added;
                    let add_host = d.host.clone();
                    let add_name = d.name.clone();
                    let add_proto = d.protocol.clone();
                    let add_port = d.port;
                    view! {
                        <div class="list-row">
                            <div class="grow">
                                <b>{name}</b>
                                <small class="muted small">{meta}</small>
                            </div>
                            <div class="row-actions">
                            {added.then(|| view! { <span class="pill blue">"已添加"</span> })}
                            {(!added).then(|| view! {
                                <button class="btn primary" on:click=move |_| {
                                    let host = add_host.clone();
                                    let name = add_name.clone();
                                    let proto = add_proto.clone();
                                    let port = add_port;
                                    let key = host.clone();
                                    connecting.set(true);
                                    conn_result.set(None);
                                    spawn_local(async move {
                                        match connect_printer_request(host, name, proto, port, false).await {
                                            Ok(r) => {
                                                if r.ok {
                                                    toast(ctx, &format!("已连接：{}", r.detected.title()));
                                                    scanned.update(|v| {
                                                        for x in v.iter_mut() {
                                                            if x.host == key {
                                                                x.added = true;
                                                            }
                                                        }
                                                    });
                                                    reload();
                                                } else {
                                                    toast(ctx, &r.message);
                                                }
                                                conn_result.set(Some(r));
                                                connecting.set(false);
                                            }
                                            Err(e) => { connecting.set(false); fail(ctx, e); }
                                        }
                                    });
                                }>"连接"</button>
                            })}
                            </div>
                        </div>
                    }
                }).collect_view()}
                </div>

                <div class="list-col">
                {move || printers.get().into_iter().map(|p| {
                    let probe_id = p.id.clone();
                    let def_id = p.id.clone();
                    let del_id = p.id.clone();
                    let pname = p.name.clone();
                    let model = p.model_label();
                    let addr = p.addr();
                    let uri = p.uri.clone();
                    let jobs_n = p.jobs;
                    let is_def = p.is_default;
                    let status = p.status_text();
                    let status_class = match p.last_status.as_deref() {
                        Some("reachable") => "ok",
                        Some("unreachable") => "bad",
                        _ => "",
                    };
                    let state_label = p.state_label();
                    let state_class = p.state_class();
                    let reasons = p.state_reasons.clone().unwrap_or_default();
                    let meta = if model.is_empty() || model == pname {
                        format!("{} · 已派 {} 单", addr, jobs_n)
                    } else {
                        format!("{} · {} · 已派 {} 单", model, addr, jobs_n)
                    };
                    let show_uri = uri != addr;
                    let uri_line = uri.clone();
                    view! {
                        <div class="list-row">
                            <div class="grow">
                                <b>{pname}</b>
                                <small class="muted small">{meta}</small>
                                {show_uri.then(|| view! {
                                    <small class="muted small">{uri_line}</small>
                                })}
                                {(!reasons.is_empty()).then(|| view! {
                                    <small class="muted small">{format!("状态详情：{reasons}")}</small>
                                })}
                            </div>
                            <div class="row-actions">
                            {is_def.then(|| view! { <span class="pill blue">"默认"</span> })}
                            <span class=format!("pill {}", status_class)>{status}</span>
                            {(!p.state_text.trim().is_empty() && p.last_status.as_deref() != Some("unreachable")).then(|| view! {
                                <span class=format!("pill {}", state_class)>{state_label}</span>
                            })}
                            <button class="btn" on:click=move |_| {
                                let id = probe_id.clone();
                                spawn_local(async move {
                                    match api::post_empty::<ProbeResp>(&format!("/api/v1/printers/{id}/probe")).await {
                                        Ok(r) => {
                                            // 检测结果里的型号/地址/延迟/端口以前直接丢掉，只弹一句 message；
                                            // 现在把可操作的摘要带回，便于判断是队列没建好还是网络不通。
                                            let mut detail = r.message.clone();
                                            let d = &r.detected;
                                            if !d.address.is_empty() && d.address != r.address {
                                                detail.push_str(&format!(" · {}", d.address));
                                            }
                                            if !d.title().is_empty() {
                                                detail.push_str(&format!(" · {}", d.title()));
                                            }
                                            if d.latency_ms > 0 {
                                                detail.push_str(&format!(" · {}ms", d.latency_ms));
                                            }
                                            if !d.open_ports.is_empty() {
                                                detail.push_str(&format!(" · 端口 {:?}", d.open_ports));
                                            }
                                            toast(ctx, detail);
                                            reload();
                                        }
                                        Err(e) => fail(ctx, e),
                                    }
                                });
                            }>"检测状态"</button>
                            {(!is_def).then(|| view! {
                                <button class="btn" on:click=move |_| {
                                    let id = def_id.clone();
                                    spawn_local(async move {
                                        let body = serde_json::json!({ "isDefault": true });
                                        match api::send_json::<_, serde_json::Value>("PATCH", &format!("/api/v1/printers/{id}"), &body).await {
                                            Ok(_) => { toast(ctx, "已设为默认"); reload(); }
                                            Err(e) => fail(ctx, e),
                                        }
                                    });
                                }>"设为默认"</button>
                            })}
                            <button class="btn danger" on:click=move |_| {
                                if !confirm("删除这台打印机？历史任务记录会保留。") { return; }
                                let id = del_id.clone();
                                spawn_local(async move {
                                    match api::delete::<serde_json::Value>(&format!("/api/v1/printers/{id}")).await {
                                        Ok(_) => { toast(ctx, "已删除"); reload(); }
                                        Err(e) => fail(ctx, e),
                                    }
                                });
                            }>"删除"</button>
                            </div>
                        </div>
                    }
                }).collect_view()}
                </div>
                {move || printers.get().is_empty().then(|| view! {
                    <div class="empty">"还没有配置打印机：点「手动连接」填 IP 或 IPP 地址"</div>
                })}
            </div>
        </section>

        <section class="pcard">
            <div class="pcard-head">
                <b>"默认设置"</b>
                <span class="muted small">"影响所有打印任务与衍生缓存清理"</span>
            </div>
            <div class="pcard-body">
                <div class="form-grid">
                    <label class="field"><span>"默认纸张"</span>
                        <select on:change=move |ev| print_media.set(event_target_value(&ev))>
                            <option value="4x6" selected=move || print_media.get() == "4x6">"4x6 明信片"</option>
                            <option value="5x7" selected=move || print_media.get() == "5x7">"5x7"</option>
                            <option value="a4" selected=move || print_media.get() == "a4">"A4"</option>
                        </select></label>
                    <label class="field"><span>"默认页边距"</span>
                        <select on:change=move |ev| print_margin.set(event_target_value(&ev).parse().unwrap_or(0))>
                            <option value="0" selected=move || print_margin.get() == 0>"无边距"</option>
                            <option value="3" selected=move || print_margin.get() == 3>"默认边距（3mm）"</option>
                            <option value="-1" selected=move || print_margin.get() < 0>"铺满"</option>
                        </select></label>
                    <label class="field"><span>"默认打印质量"</span>
                        <select on:change=move |ev| print_quality.set(event_target_value(&ev))>
                            <option value="draft" selected=move || print_quality.get() == "draft">"草稿"</option>
                            <option value="normal" selected=move || print_quality.get() == "normal">"普通"</option>
                            <option value="high" selected=move || print_quality.get() == "high">"高"</option>
                        </select></label>
                    <label class="field"><span>"默认色彩"</span>
                        <select on:change=move |ev| print_color_mode.set(event_target_value(&ev))>
                            <option value="color" selected=move || print_color_mode.get() == "color">"彩色"</option>
                            <option value="monochrome" selected=move || print_color_mode.get() == "monochrome">"黑白"</option>
                        </select></label>
                    <label class="field"><span>"默认纸张类型"</span>
                        <select on:change=move |ev| print_media_type.set(event_target_value(&ev))>
                            <option value="photo" selected=move || print_media_type.get() == "photo">"照片纸"</option>
                            <option value="inkjet" selected=move || print_media_type.get() == "inkjet">"喷墨纸"</option>
                            <option value="plain" selected=move || print_media_type.get() == "plain">"普通纸"</option>
                            <option value="brother-bp71" selected=move || print_media_type.get() == "brother-bp71">"Brother BP71"</option>
                        </select></label>
                    <label class="field"><span>"衍生缓存保留"</span>
                        <select on:change=move |ev| keep_days.set(event_target_value(&ev))>
                            <option value="30" selected=move || keep_days.get() == "30">"30 天"</option>
                            <option value="7" selected=move || keep_days.get() == "7">"7 天"</option>
                            <option value="1" selected=move || keep_days.get() == "1">"1 天"</option>
                            <option value="0" selected=move || keep_days.get() == "0">"不自动清理"</option>
                        </select></label>
                    <label class="field"><span>"上传上限"</span>
                        <input type="text" readonly=true
                            prop:value=move || format!("{} MB", settings.get().upload_limit_mb)/></label>
                </div>
                <div class="row">
                    <button class="btn primary" on:click=save_settings>"保存默认设置"</button>
                </div>
                <p class="muted small">"这些默认值会带入相册的新打印预览；仍可在预览弹窗里临时调整。衍生缓存保留期每 6 小时自动执行一次（0 = 关闭自动清理），也是「系统 → 存储与清理」手动清理的默认值。"</p>
            </div>
        </section>
        </Show>


        <section class="pcard">
            <div class="pcard-head">
                <b>"任务列表"</b>
                <div class="row tight">
                    <select on:change=move |ev| {
                        // 任务已全部在 jobs 里，切筛选是纯客户端过滤，不需要重新探活打印机。
                        filter.set(event_target_value(&ev));
                    }>
                        <option value="all">"全部"</option>
                        <option value="active">"进行中"</option>
                        <option value="done">"已完成"</option>
                        <option value="failed">"失败 / 已取消"</option>
                    </select>
                    <button class="btn" on:click=clear_jobs>"清空"</button>
                </div>
            </div>
            <Show when=move || { jobs_total.get() > jobs.get().len() as i64 }>
                <p class="muted small" style="margin:0 0 8px;">
                    {move || format!("共 {} 条，仅显示最近 {} 条", jobs_total.get(), jobs.get().len())}
                </p>
            </Show>
            <div class="pcard-body">
                <div class="list-col">
                {move || {
                    let f = filter.get();
                    let admin = ctx.user.get().map(|u| u.is_admin()).unwrap_or(false);
                    let list: Vec<PrintJob> = jobs.get().into_iter().filter(|j| match f.as_str() {
                        "active" => matches!(j.status.as_str(), "queued" | "submitted" | "printing"),
                        "done" => j.status == "done",
                        "failed" => matches!(j.status.as_str(), "failed" | "canceled"),
                        _ => true,
                    }).collect();
                    if list.is_empty() {
                        return view! { <div class="empty">"暂无打印任务"</div> }.into_any();
                    }
                    list.into_iter().map(|j| {
                        let jid = j.id.clone();
                        let jid_retry = j.id.clone();
                        let jid_release = j.id.clone();
                        let jid_edit = j.id.clone();
                        let waiting = j.status == "queued" && !j.approved;
                        let can_release = waiting && admin;
                        // 任何未结束的任务都可以取消：卡在「已提交 / 打印中」的也需要能手动止损
                        let can_cancel = !matches!(j.status.as_str(), "done" | "canceled");
                        let can_retry = j.status == "failed" || j.status == "canceled";
                        // 排队中才可改；管理员放行后普通用户不能再改。
                        let can_edit = j.status == "queued" && (admin || !j.approved);
                        let cancel_msg = if matches!(j.status.as_str(), "submitted" | "printing") {
                            "该任务可能已经发送到打印机。取消会尝试撤回 CUPS 作业，但已经输出的纸张无法收回。仍要取消？"
                        } else {
                            "取消这个打印任务？"
                        };
                        let printer_text = j.printer_name.clone().unwrap_or_else(|| "跟随默认".into());
                        let paper = j.paper.clone().unwrap_or_else(|| "—".into());
                        let error = if matches!(j.status.as_str(), "failed" | "canceled") { j.error.clone() } else { None };
                        let status_class = match j.status.as_str() {
                            "done" => "ok",
                            "failed" | "canceled" => "bad",
                            "printing" | "submitted" => "blue",
                            _ => "",
                        };
                        let thumb = match j.image_name.clone() {
                            Some(name) if !name.is_empty() => view! {
                                <div class="queue-thumb">
                                    <img src=format!("/f/{}?w=160", name) alt="打印预览" loading="lazy"/>
                                </div>
                            }.into_any(),
                            _ => view! {
                                <div class="queue-thumb queue-thumb-empty">"无预览"</div>
                            }.into_any(),
                        };
                        view! {
                            <div class="list-row">
                                {thumb}
                                <div class="grow">
                                    <b>{j.label()}</b>
                                    <small class="muted small">
                                        {format!("{} · {} 份 · {} · {}", fmt_date(&j.created_at), j.copies, paper, printer_text)}
                                    </small>
                                    {error.map(|e| view! { <small class="err">{e}</small> })}
                                </div>
                                <div class="row-actions">
                                <span class=format!("pill {}", status_class)>{j.status_text()}</span>
                                {can_edit.then(|| view! {
                                    <button class="btn" on:click=move |_| open_edit(jid_edit.clone())>"编辑"</button>
                                })}
                                {can_release.then(|| view! {
                                    <button class="btn primary" on:click=move |_| {
                                        let id = jid_release.clone();
                                        spawn_local(async move {
                                            match api::post_empty::<serde_json::Value>(&format!("/api/v1/print-jobs/{id}/release")).await {
                                                Ok(_) => { toast(ctx, "已发送到打印机"); reload(); }
                                                Err(e) => fail(ctx, e),
                                            }
                                        });
                                    }>"放行打印"</button>
                                })}
                                {can_retry.then(|| view! {
                                    <button class="btn" on:click=move |_| {
                                        let id = jid_retry.clone();
                                        spawn_local(async move {
                                            match api::post_empty::<serde_json::Value>(&format!("/api/v1/print-jobs/{id}/retry")).await {
                                                Ok(_) => { toast(ctx, "已重新排队"); reload(); }
                                                Err(e) => fail(ctx, e),
                                            }
                                        });
                                    }>"重试"</button>
                                })}
                                {can_cancel.then(|| view! {
                                    <button class="btn danger" on:click=move |_| {
                                        if !confirm(&cancel_msg) { return; }
                                        let id = jid.clone();
                                        spawn_local(async move {
                                            match api::post_empty::<serde_json::Value>(&format!("/api/v1/print-jobs/{id}/cancel")).await {
                                                Ok(_) => { toast(ctx, "已取消"); reload(); }
                                                Err(e) => fail(ctx, e),
                                            }
                                        });
                                    }>"取消"</button>
                                })}
                                </div>
                            </div>
                        }
                    }).collect_view().into_any()
                }}
                </div>
            </div>
        </section>

        <PrintDialog ctx=ctx draft=dialog on_saved=Callback::new(move |_| reload())/>
    }
}

/* ---------------- 用户管理 ---------------- */

#[component]
pub fn UsersPage(ctx: Ctx) -> impl IntoView {
    let rows = RwSignal::new(Vec::<UserRow>::new());
    let me = RwSignal::new(String::new());
    let editing = RwSignal::new(String::new());
    // 邀请注册：生成成功后弹层展示链接（明文只出现这一次）
    let invite = RwSignal::new(None::<InviteCreated>);
    let invite_busy = RwSignal::new(false);
    let i_am_admin = ctx.user.get().map(|u| u.is_admin()).unwrap_or(false);

    let n_name = RwSignal::new(String::new());
    let n_pass = RwSignal::new(String::new());
    let n_display = RwSignal::new(String::new());
    let n_role = RwSignal::new(String::from("user"));

    let reload = move || {
        spawn_local(async move {
            match api::get::<Vec<UserRow>>("/api/v1/users").await {
                Ok(r) => rows.set(r),
                Err(e) => fail(ctx, e),
            }
        });
    };
    reload();
    if let Some(u) = ctx.user.get() {
        me.set(u.id.clone());
    }

    let create = move |_| {
        let u = n_name.get().trim().to_string();
        let p = n_pass.get();
        if u.is_empty() || p.chars().count() < 8 {
            toast(ctx, "用户名必填，密码至少 8 位");
            return;
        }
        let body = serde_json::json!({
            "username": u, "password": p,
            "displayName": n_display.get(),
            "role": n_role.get(),
        });
        spawn_local(async move {
            match api::post::<_, serde_json::Value>("/api/v1/users", &body).await {
                Ok(_) => {
                    toast(ctx, "已创建用户");
                    n_name.set(String::new());
                    n_pass.set(String::new());
                    n_display.set(String::new());
                    reload();
                }
                Err(e) => fail(ctx, e),
            }
        });
    };

    let open_invite = move |_| {
        if invite_busy.get() {
            return;
        }
        invite_busy.set(true);
        spawn_local(async move {
            match api::post::<_, InviteCreated>("/api/v1/invites", &serde_json::json!({})).await {
                Ok(r) => invite.set(Some(r)),
                Err(e) => fail(ctx, e),
            }
            invite_busy.set(false);
        });
    };
    // 延后一拍再卸载弹层：事件还在派发路径上时直接移除 DOM，
    // 会让浏览器继续调用已被释放的 overlay/panel 监听闭包。
    let close_invite = move |_| {
        let cb = wasm_bindgen::closure::Closure::once_into_js(move || invite.set(None));
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.unchecked_ref(),
            0,
        );
    };

    view! {
        {head(
            if i_am_admin { "用户" } else { "我的账号" },
            if i_am_admin { "成员账号、角色与启用状态；管理员账号不可禁用".to_string() }
            else { "修改自己的用户名、显示名和密码".to_string() },
        )}

        {i_am_admin.then(|| view! { <section class="pcard">
            <div class="pcard-head">
                <b>"新建用户"</b>
                <span class="muted small">"用户名用于登录；密码至少 8 位"</span>
            </div>
            <div class="pcard-body">
                <div class="form-grid">
                    <label class="field"><span>"用户名"</span>
                        <input type="text" placeholder="登录名"
                            prop:value=move || n_name.get()
                            on:input=move |ev| n_name.set(event_target_value(&ev))/></label>
                    <label class="field"><span>"显示名"</span>
                        <input type="text" placeholder="可选"
                            prop:value=move || n_display.get()
                            on:input=move |ev| n_display.set(event_target_value(&ev))/></label>
                    <label class="field"><span>"初始密码"</span>
                        <input type="password" placeholder="≥8 位"
                            prop:value=move || n_pass.get()
                            on:input=move |ev| n_pass.set(event_target_value(&ev))/></label>
                    <label class="field"><span>"角色"</span>
                        <select on:change=move |ev| n_role.set(event_target_value(&ev))>
                            <option value="user" selected=move || n_role.get() == "user">"成员"</option>
                            <option value="admin" selected=move || n_role.get() == "admin">"管理员"</option>
                        </select></label>
                </div>
                <div class="row">
                    <button class="btn primary" on:click=create>"创建"</button>
                    <button class="btn" disabled=move || invite_busy.get() on:click=open_invite>
                        {move || if invite_busy.get() { "生成中…" } else { "邀请注册" }}
                    </button>
                </div>
            </div>
        </section> })}

        <section class="pcard">
            <div class="pcard-head">
                <b>"成员列表"</b>
                <button class="btn" on:click=move |_| reload()>"刷新"</button>
            </div>
            <div class="pcard-body">
                {move || rows.get().into_iter().map(|u| {
                    let uid = u.id.clone();
                    let toggle_id = u.id.clone();
                    let edit_id = u.id.clone();
                    // 保存/删除都直接取当前编辑中的用户 id（信号可 Copy，闭包保持 Fn）

                    let is_admin = u.role == "admin";
                    let is_off = u.disabled != 0;
                    let is_me = u.id == me.get();
                    // 主标题必须是登录名：以前显示显示名「管理员」，用户会拿它去登录
                    let uname = u.username.clone();
                    let dname = u.display_name.trim().to_string();
                    let title = if dname.is_empty() { uname.clone() } else { format!("{uname}（{dname}）") };
                    let meta = format!("{} 件作品 · {} 个家庭", u.items, u.families);
                    let role_text = if is_admin { "管理员" } else { "成员" };
                    let edit_me = edit_id.clone();
                    let edit_open = move || editing.get() == edit_me;
                    // 用信号存原始登录名：String 被 move 闭包捕获会让 view! 变成 FnOnce
                    let orig_name = RwSignal::new(u.username.clone());
                    let e_name = RwSignal::new(u.username.clone());
                    let e_display = RwSignal::new(if u.display_name.trim().is_empty() { u.username.clone() } else { u.display_name.clone() });
                    let e_role = RwSignal::new(if is_admin { "admin".to_string() } else { "user".to_string() });
                    let e_pass = RwSignal::new(String::new());
                    view! {
                        <div class="list-col">
                            <div class="list-row">
                                <div class="ava small">{uname.chars().next().unwrap_or('U').to_uppercase().to_string()}</div>
                                <div class="grow">
                                    <b>{title}</b>
                                    <small class="muted small">{meta}</small>
                                </div>
                                <div class="row-actions">
                                {is_me.then(|| view! { <span class="pill">"我"</span> })}
                                <span class=if is_admin { "pill blue" } else { "pill" }>{role_text}</span>
                                {is_off.then(|| view! { <span class="pill bad">"已禁用"</span> })}
                                <button class="btn" on:click=move |_| {
                                    let id = edit_id.clone();
                                    if editing.get() == id { editing.set(String::new()); } else { editing.set(id); }
                                }>{move || if edit_open() { "收起" } else { "编辑" }}</button>
                                {(!is_admin && !is_me).then(|| view! {
                                    <button class="btn" on:click=move |_| {
                                        let next = !is_off;
                                        if next && !confirm("禁用后该成员将无法登录，确定禁用？") { return; }
                                        let id = toggle_id.clone();
                                        spawn_local(async move {
                                            let body = serde_json::json!({ "disabled": next });
                                            match api::send_json::<_, serde_json::Value>("PATCH", &format!("/api/v1/users/{id}"), &body).await {
                                                Ok(_) => { toast(ctx, if next { "已禁用" } else { "已启用" }); reload(); }
                                                Err(e) => fail(ctx, e),
                                            }
                                        });
                                    }>{if is_off { "启用" } else { "禁用" }}</button>
                                })}
                                </div>
                            </div>
                            <Show when=move || editing.get() == uid.clone()>
                                <div class="sub-form">
                                    <div class="sub-title">"编辑账号"</div>
                                    <div class="form-grid">
                                        <label class="field"><span>"用户名（登录名）"</span>
                                            <input type="text" prop:value=move || e_name.get()
                                                on:input=move |ev| e_name.set(event_target_value(&ev))/></label>
                                        <label class="field"><span>"显示名"</span>
                                            <input type="text" prop:value=move || e_display.get()
                                                on:input=move |ev| e_display.set(event_target_value(&ev))/></label>
                                        {(i_am_admin && !is_me).then(|| view! {
                                            <label class="field"><span>"角色"</span>
                                                <select on:change=move |ev| e_role.set(event_target_value(&ev))>
                                                    <option value="user" selected=move || e_role.get() == "user">"成员"</option>
                                                    <option value="admin" selected=move || e_role.get() == "admin">"管理员"</option>
                                                </select></label>
                                        })}
                                        <label class="field"><span>"重置密码"</span>
                                            <input type="password" placeholder="留空表示不改"
                                                prop:value=move || e_pass.get()
                                                on:input=move |ev| e_pass.set(event_target_value(&ev))/></label>
                                    </div>
                                    <div class="row">
                                        <button class="btn primary" on:click=move |_| {
                                            let mut body = serde_json::Map::new();
                                            let new_name = e_name.get().trim().to_string();
                                            if new_name.as_str() != orig_name.get().as_str() {
                                                if new_name.is_empty() {
                                                    toast(ctx, "用户名不能为空");
                                                    return;
                                                }
                                                body.insert("username".into(), serde_json::json!(new_name));
                                            }
                                            body.insert("displayName".into(), serde_json::json!(e_display.get()));
                                            if i_am_admin && !is_me {
                                                body.insert("role".into(), serde_json::json!(e_role.get()));
                                            }
                                            if !e_pass.get().is_empty() {
                                                if e_pass.get().chars().count() < 8 {
                                                    toast(ctx, "新密码至少 8 位");
                                                    return;
                                                }
                                                body.insert("password".into(), serde_json::json!(e_pass.get()));
                                            }
                                            let id = editing.get();
                                            spawn_local(async move {
                                                match api::send_json::<_, serde_json::Value>("PATCH", &format!("/api/v1/users/{id}"), &serde_json::Value::Object(body)).await {
                                                    Ok(_) => { toast(ctx, "已保存"); editing.set(String::new()); reload(); }
                                                    Err(e) => fail(ctx, e),
                                                }
                                            });
                                        }>"保存"</button>
                                        {(!is_me).then(|| view! {
                                        <button class="btn danger" on:click=move |_| {
                                            if !confirm("删除该成员？其作品会保留但不再可见。") { return; }
                                            let id = editing.get();
                                            spawn_local(async move {
                                                match api::delete::<serde_json::Value>(&format!("/api/v1/users/{id}")).await {
                                                    Ok(_) => { toast(ctx, "已删除"); editing.set(String::new()); reload(); }
                                                    Err(e) => fail(ctx, e),
                                                }
                                            });
                                        }>"删除成员"</button>
                                        })}
                                    </div>
                                </div>
                            </Show>
                        </div>
                    }
                }).collect_view()}
            </div>
        </section>

        {move || invite.get().map(|r| {
            let url = r.url.clone();
            let copy_url = url.clone();
            let expires = fmt_date(&r.expires_at);
            view! {
                <div class="overlay" on:click=close_invite>
                    <div class="panel" on:click=|ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <div class="panel-head">
                            <b>"邀请注册链接"</b>
                            <button class="btn ghost" on:click=close_invite>"×"</button>
                        </div>
                        <div class="panel-body">
                            <p class="muted small">
                                "链接 3 天内有效，仅能注册一个账号；对方打开后填写用户名和密码，注册成功会自动登录。"
                            </p>
                            <input class="search" readonly=true prop:value=url/>
                            <p class="muted small">{format!("有效期至 {expires}")}</p>
                            <div class="row">
                                <button class="btn primary" on:click=move |_| {
                                    if copy_text(&copy_url) {
                                        toast(ctx, "邀请链接已复制");
                                    } else {
                                        toast(ctx, "复制失败，请手动选择链接复制");
                                    }
                                }>"复制链接"</button>
                                <button class="btn" on:click=close_invite>"关闭"</button>
                            </div>
                        </div>
                    </div>
                </div>
            }
        })}
    }
}

/* ---------------- 家庭相册 ---------------- */

#[component]
pub fn FamiliesPage(ctx: Ctx) -> impl IntoView {
    let is_admin = ctx.user.get().map(|u| u.is_admin()).unwrap_or(false);

    let fams = RwSignal::new(Vec::<Family>::new());
    let open_id = RwSignal::new(String::new());
    let detail_seq = RwSignal::new(0u64);
    let members = RwSignal::new(Vec::<FamilyMember>::new());
    let family_items = RwSignal::new(Vec::<Item>::new());
    let family_total = RwSignal::new(0i64);
    let users = RwSignal::new(Vec::<UserRow>::new());
    let new_name = RwSignal::new(String::new());
    let m_user = RwSignal::new(String::new());
    let m_role = RwSignal::new(String::from("viewer"));
    let add_items = RwSignal::new(Vec::<Item>::new());
    // 管理员加入家庭时只有可读写选项。
    let selected_is_admin =
        move || users.get().iter().any(|u| u.username == m_user.get() && u.role == "admin");
    let browse_open = RwSignal::new(false);
    let browse_picked = RwSignal::new(Vec::<String>::new());

    let reload = move || {
        spawn_local(async move {
            match api::get::<Vec<Family>>("/api/v1/families").await {
                Ok(r) => fams.set(r),
                Err(e) => fail(ctx, e),
            }
        });
    };
    reload();
    if is_admin {
        spawn_local(async move {
            if let Ok(r) = api::get::<Vec<UserRow>>("/api/v1/users").await {
                users.set(r);
            }
        });
    }

    let load_detail = move |fid: String| {
        let seq = detail_seq.get().wrapping_add(1);
        detail_seq.set(seq);
        open_id.set(fid.clone());
        members.set(Vec::new());
        family_items.set(Vec::new());
        family_total.set(0);
        add_items.set(Vec::new());
        browse_open.set(false);
        browse_picked.set(Vec::new());
        m_user.set(String::new());
        spawn_local(async move {
            if let Ok(r) = api::get::<Vec<FamilyMember>>(&format!("/api/v1/families/{fid}/members")).await {
                if detail_seq.get() == seq && open_id.get() == fid {
                    members.set(r);
                }
            }
            if let Ok(r) = api::get::<ListResp>(&format!("/api/v1/families/{fid}/items")).await {
                if detail_seq.get() == seq && open_id.get() == fid {
                    family_total.set(r.total);
                    family_items.set(r.items);
                }
            }
        });
    };

    let open_browse = move |_| {
        browse_open.set(true);
        browse_picked.set(Vec::new());
        spawn_local(async move {
            let me = ctx.user.get().map(|u| u.id.clone()).unwrap_or_default();
            let mut all = Vec::<Item>::new();
            let mut page = 1i64;
            // 不分页：一次把本人相册拉完（服务端单页上限 200）。
            loop {
                match api::get::<ListResp>(&format!("/api/v1/items?page={page}&pageSize=200")).await {
                    Ok(r) => {
                        let total = r.total;
                        let got = r.items.len() as i64;
                        // 只保留本人作品：家庭成员共享进来的条目 owner_id 不是自己。
                        all.extend(r.items.into_iter().filter(|it| it.owner_id == me));
                        if got == 0 || page * 200 >= total || page >= 50 { break; }
                        page += 1;
                    }
                    Err(e) => { fail(ctx, e); break; }
                }
            }
            add_items.set(all);
        });
    };
    let close_browse = move || {
        browse_open.set(false);
        browse_picked.set(Vec::new());
    };
    let toggle_browse = move |id: String| {
        let mut cur = browse_picked.get();
        if let Some(pos) = cur.iter().position(|x| *x == id) {
            cur.remove(pos);
        } else {
            cur.push(id);
        }
        browse_picked.set(cur);
    };
    let confirm_browse = move |_| {
        let fid = open_id.get();
        let ids = browse_picked.get();
        if ids.is_empty() { toast(ctx, "先选择照片"); return; }
        browse_open.set(false);
        spawn_local(async move {
            let mut ok = 0usize;
            for iid in ids {
                let body = serde_json::json!({ "itemId": iid });
                match api::post::<_, serde_json::Value>(&format!("/api/v1/families/{fid}/items"), &body).await {
                    Ok(_) => ok += 1,
                    Err(e) => { fail(ctx, e); break; }
                }
            }
            toast(ctx, format!("已加入 {ok} 件"));
            browse_picked.set(Vec::new());
            load_detail(fid.clone());
            reload();
        });
    };

    let create = move |_| {
        let name = new_name.get().trim().to_string();
        if name.is_empty() {
            toast(ctx, "家庭名称必填");
            return;
        }
        spawn_local(async move {
            let body = serde_json::json!({ "name": name });
            match api::post::<_, serde_json::Value>("/api/v1/families", &body).await {
                Ok(_) => { toast(ctx, "已创建家庭"); new_name.set(String::new()); reload(); }
                Err(e) => fail(ctx, e),
            }
        });
    };

    view! {
        {head("家庭相册", "创建家庭、管理成员，查看与整理家庭共享的作品".to_string())}

        <section class="pcard">
            <div class="pcard-head">
                <b>"新建家庭"</b>
                <span class="muted small">"创建后可在下方管理成员与家庭相册"</span>
            </div>
            <div class="pcard-body">
                <div class="row">
                    <input class="search grow" type="text" placeholder="家庭名称（1~40 字）"
                        prop:value=move || new_name.get()
                        on:input=move |ev| new_name.set(event_target_value(&ev))/>
                    <button class="btn primary" on:click=create>"创建"</button>
                    <button class="btn" on:click=move |_| reload()>"刷新"</button>
                </div>
            </div>
        </section>

        <section class="pcard">
            <div class="pcard-head"><b>"家庭列表"</b></div>
            <div class="pcard-body">
                {move || fams.get().into_iter().map(|f| {
                    let fid = f.id.clone();
                    let open = fid.clone();
                    let fid_text = fid.clone();
                    let fid_show = fid.clone();
                    let ren_id = f.id.clone();
                    let del_id = f.id.clone();
                    let name = f.name.clone();
                    let can_manage = is_admin || f.role == "owner";
                    let can_write = can_manage || f.role == "editor";
                    // 只读成员也能添加/移出自己的作品
                    let can_add_items = can_write || f.role == "viewer";
                    let subtitle = format!(
                        "{} 位成员 · {} 件作品 · 我：{}",
                        f.member_count, f.item_count, f.role_text()
                    );
                    view! {
                        <div class="list-col">
                            <div class="list-row">
                                <div class="grow">
                                    <b>{name}</b>
                                    <small class="muted small">{subtitle}</small>
                                </div>
                                <div class="row-actions">
                                    <button class="btn" on:click=move |_| {
                                        let id = open.clone();
                                        if open_id.get() == id { open_id.set(String::new()); } else { load_detail(id); }
                                    }>{move || if open_id.get() == fid_text { "收起" } else { "查看" }}</button>
                                    {can_manage.then(|| view! {
                                        <button class="btn" on:click=move |_| {
                                            let msg = window().prompt_with_message("新的家庭名称：").ok().flatten().unwrap_or_default();
                                            if msg.trim().is_empty() { return; }
                                            let id = ren_id.clone();
                                            spawn_local(async move {
                                                let body = serde_json::json!({ "name": msg.trim() });
                                                match api::send_json::<_, serde_json::Value>("PATCH", &format!("/api/v1/families/{id}"), &body).await {
                                                    Ok(_) => { toast(ctx, "已重命名"); reload(); }
                                                    Err(e) => fail(ctx, e),
                                                }
                                            });
                                        }>"重命名"</button>
                                    })}
                                    {can_manage.then(|| view! {
                                        <button class="btn danger" on:click=move |_| {
                                            if !confirm("解散家庭？家庭相册中的作品不会删除，但会移出该家庭。") { return; }
                                            let id = del_id.clone();
                                            spawn_local(async move {
                                                match api::delete::<serde_json::Value>(&format!("/api/v1/families/{id}")).await {
                                                    Ok(_) => { toast(ctx, "已解散"); open_id.set(String::new()); reload(); }
                                                    Err(e) => fail(ctx, e),
                                                }
                                            });
                                        }>"解散"</button>
                                    })}
                                </div>
                            </div>

                            <Show when=move || open_id.get() == fid_show>
                                <div class="sub-form">
                                    <div class="sub-title">"家庭相册"</div>
                                    <Show when=move || { family_total.get() > family_items.get().len() as i64 }>
                                        <p class="muted small">
                                            {move || format!("共 {} 件，仅显示最近 {} 件", family_total.get(), family_items.get().len())}
                                        </p>
                                    </Show>
                                    {move || family_items.get().is_empty().then(|| view! {
                                        <p class="muted small">"还没有作品，可从下方选择自己的作品加入。"</p>
                                    })}
                                    <div class="fam-grid">
                                        {move || family_items.get().into_iter().map(|it| {
                                            let iid = it.id.clone();
                                            let open_item = it.id.clone();
                                            let fid_del = open_id.get();
                                            let img = format!("/f/{}?w=320", it.image_name);
                                            let title = it.display_title();
                                            let meta = format!("{} · {}", fmt_date(&it.created_at), fmt_size(it.size_bytes));
                                            view! {
                                                <div class="fam-card" on:click=move |_| {
                                                    let id = open_item.clone();
                                                    spawn_local(async move {
                                                        match api::get::<Item>(&format!("/api/v1/items/{id}")).await {
                                                            Ok(d) => ctx.detail.set(Some(d)),
                                                            Err(e) => fail(ctx, e),
                                                        }
                                                    });
                                                }>
                                                    <div class="fam-thumb"><img src=img loading="lazy" alt=""/></div>
                                                    <div class="fam-meta">
                                                        <b>{title}</b>
                                                        <small>{meta}</small>
                                                    </div>
                                                    {can_write.then(|| view! {
                                                        <button class="btn danger" on:click=move |ev: leptos::ev::MouseEvent| {
                                                            ev.stop_propagation();
                                                            let fid = fid_del.clone();
                                                            let id = iid.clone();
                                                            spawn_local(async move {
                                                                match api::delete::<serde_json::Value>(&format!("/api/v1/families/{fid}/items/{id}")).await {
                                                                    Ok(_) => { toast(ctx, "已移出家庭相册"); load_detail(fid.clone()); reload(); }
                                                                    Err(e) => fail(ctx, e),
                                                                }
                                                            });
                                                        }>"移出"</button>
                                                    })}
                                                </div>
                                            }
                                        }).collect_view()}
                                    </div>

                                    {can_add_items.then(|| view! {
                                        <div class="row">
                                            <button class="btn primary" on:click=open_browse>"浏览"</button>
                                            <span class="muted small">{move || format!("已选 {} 件", browse_picked.get().len())}</span>
                                        </div>
                                    })}
                                    <Show when=move || browse_open.get()>
                                        <div class="overlay" on:click=move |_| close_browse()>
                                            <div class="panel wide" on:click=|ev: web_sys::MouseEvent| ev.stop_propagation()>
                                                <div class="panel-head">
                                                    <b>"选择照片"</b>
                                                    <button class="btn ghost" on:click=move |_| close_browse()>"×"</button>
                                                </div>
                                                <div class="panel-body">
                                                    <div class="grid" style="max-height:60vh; overflow:auto;">
                                                        {move || add_items.get().into_iter().map(|it| {
                                                            let id = it.id.clone();
                                                            let sid = it.id.clone();
                                                            let bid = it.id.clone();
                                                            let img = format!("/f/{}?w=320", it.image_name);
                                                            let title = it.display_title();
                                                            view! {
                                                                <div class="card" class:sel=move || browse_picked.get().contains(&sid)
                                                                    on:click=move |_| toggle_browse(id.clone())>
                                                                    <div class="thumb">
                                                                        <img src=img loading="lazy" alt=""/>
                                                                        {move || browse_picked.get().iter().position(|x| x == &bid).map(|i| i + 1)
                                                                            .map(|n| view! { <span class="badge selno">{n.to_string()}</span> })}
                                                                    </div>
                                                                    <div class="meta"><b>{title}</b></div>
                                                                </div>
                                                            }
                                                        }).collect_view()}
                                                    </div>
                                                    {move || add_items.get().is_empty().then(|| view! {
                                                        <div class="empty">"自己的相册里还没有照片"</div>
                                                    })}
                                                    <div class="row" style="justify-content:flex-end; gap:8px; margin-top:12px;">
                                                        <button class="btn" on:click=move |_| close_browse()>"取消"</button>
                                                        <button class="btn primary" disabled=move || browse_picked.get().is_empty()
                                                            on:click=confirm_browse>"确定"</button>
                                                    </div>
                                                </div>
                                            </div>
                                        </div>
                                    </Show>
                                    <p class="muted small">"创建者与可读写成员可以管理全部作品；只读成员仅能添加和移出自己的作品。"</p>

                                    <div class="sub-title">"成员"</div>
                                    {move || members.get().into_iter().map(|m| {
                                        let mid = m.user_id.clone();
                                        let fid2 = open_id.get();
                                        let fid_leave = fid2.clone();
                                        let role_text = match m.role.as_str() {
                                            "owner" => "创建者",
                                            "editor" => "可读写",
                                            _ => "只读",
                                        };
                                        let is_owner = m.role == "owner";
                                        let me = ctx.user.get().map(|u| u.id.clone()).unwrap_or_default();
                                        let is_self = m.user_id == me;
                                        view! {
                                            <div class="list-row">
                                                <div class="grow">
                                                    <b>{m.name()}</b>
                                                    <small class="muted small">{format!("@{}", m.username)}</small>
                                                </div>
                                                <div class="row-actions">
                                                    <span class=if is_owner { "pill blue" } else { "pill" }>{role_text}</span>
                                                    {(can_manage && !is_owner && !is_self).then(|| view! {
                                                        <button class="btn" on:click=move |_| {
                                                            let fid3 = fid2.clone();
                                                            let uid = mid.clone();
                                                            spawn_local(async move {
                                                                match api::delete::<serde_json::Value>(&format!("/api/v1/families/{fid3}/members/{uid}")).await {
                                                                    Ok(_) => { toast(ctx, "已移出"); load_detail(fid3); reload(); }
                                                                    Err(e) => fail(ctx, e),
                                                                }
                                                            });
                                                        }>"移出"</button>
                                                    })}
                                                    {(is_self && !is_owner).then(|| view! {
                                                        <button class="btn danger" on:click=move |_| {
                                                            if !window()
                                                                .confirm_with_message("退出家庭？你添加到家庭相册的照片会移出家庭。")
                                                                .unwrap_or(false)
                                                            {
                                                                return;
                                                            }
                                                            let fid = fid_leave.clone();
                                                            spawn_local(async move {
                                                                match api::post_empty::<serde_json::Value>(
                                                                    &format!("/api/v1/families/{fid}/leave"),
                                                                ).await {
                                                                    Ok(_) => {
                                                                        toast(ctx, "已退出家庭");
                                                                        open_id.set(String::new());
                                                                        reload();
                                                                    }
                                                                    Err(e) => fail(ctx, e),
                                                                }
                                                            });
                                                        }>"退出家庭"</button>
                                                    })}
                                                </div>
                                            </div>
                                        }
                                    }).collect_view()}

                                    {can_manage.then(|| view! {
                                        <div class="sub-title">"添加成员"</div>
                                        <div class="row">
                                            <label class="field"><span>"用户"</span>
                                                {if is_admin {
                                                    view! {
                                                        <select on:change=move |ev| {
                                                            let v = event_target_value(&ev);
                                                            if users.get().iter().any(|u| u.username == v && u.role == "admin") {
                                                                m_role.set("editor".into());
                                                            }
                                                            m_user.set(v);
                                                        }>
                                                            <option value="">"— 选择用户 —"</option>
                                                            {move || users.get().into_iter().filter(|u| {
                                                                // 已是读写成员（创建者/可读写）不再出现在添加列表；
                                                                // 只读成员保留，添加后由后端升级为可读写。
                                                                let role = members.get().iter()
                                                                    .find(|m| m.user_id == u.id)
                                                                    .map(|m| m.role.clone())
                                                                    .unwrap_or_default();
                                                                !matches!(role.as_str(), "owner" | "editor")
                                                            }).map(|u| {
                                                                let mem_role = members.get().iter()
                                                                    .find(|m| m.user_id == u.id)
                                                                    .map(|m| m.role.clone())
                                                                    .unwrap_or_default();
                                                                let label = if mem_role == "viewer" {
                                                                    format!("{} (@{}) · 只读，可升级", u.username, u.role)
                                                                } else {
                                                                    format!("{} (@{})", u.username, u.role)
                                                                };
                                                                view! { <option value=u.username.clone()>{label}</option> }
                                                            }).collect_view()}
                                                        </select>
                                                    }.into_any()
                                                } else {
                                                    view! {
                                                        <input class="search grow" type="text" placeholder="对方登录名"
                                                            prop:value=move || m_user.get()
                                                            on:input=move |ev| m_user.set(event_target_value(&ev))/>
                                                    }.into_any()
                                                }}
                                            </label>
                                            <label class="field"><span>"角色"</span>
                                                <select on:change=move |ev| m_role.set(event_target_value(&ev))>
                                                    {move || (!selected_is_admin()).then(|| view! {
                                                        <option value="viewer" selected=move || m_role.get() == "viewer">"只读"</option>
                                                    })}
                                                    <option value="editor" selected=move || m_role.get() == "editor">"可读写"</option>
                                                </select></label>
                                            <button class="btn primary" on:click=move |_| {
                                                let fid = open_id.get();
                                                let who = m_user.get().trim().to_string();
                                                if who.is_empty() { toast(ctx, "先填用户"); return; }
                                                spawn_local(async move {
                                                    let body = serde_json::json!({ "username": who, "role": m_role.get() });
                                                    match api::post::<_, serde_json::Value>(&format!("/api/v1/families/{fid}/members"), &body).await {
                                                        Ok(_) => { toast(ctx, "已加入成员"); load_detail(fid); reload(); }
                                                        Err(e) => fail(ctx, e),
                                                    }
                                                });
                                            }>"加入家庭"</button>
                                        </div>
                                    })}
                                </div>
                            </Show>
                        </div>
                    }
                }).collect_view()}
                {move || fams.get().is_empty().then(|| view! {
                    <div class="empty">"还没有家庭，可以先创建一个"</div>
                })}
            </div>
        </section>
    }
}

/* ---------------- 系统 ---------------- */

async fn read_text_file(file: &web_sys::File) -> Result<String, String> {
    let v = JsFuture::from(file.text())
        .await
        .map_err(|e| format!("读取文件失败：{e:?}"))?;
    v.as_string().ok_or_else(|| "文件内容不是文本".to_string())
}

#[component]
pub fn SystemPage(ctx: Ctx) -> impl IntoView {
    let ov = RwSignal::new(SystemOverview::default());
    let st = RwSignal::new(StorageResp::default());
    let backups = RwSignal::new(Vec::<BackupRow>::new());
    let invites = RwSignal::new(Vec::<InviteRow>::new());
    let integrity = RwSignal::new(String::new());
    let net = RwSignal::new(NetworkResp::default());
    let tls_msg = RwSignal::new(String::new());
    let tls_busy = RwSignal::new(false);
    let cert_ref = NodeRef::<leptos::html::Input>::new();
    let key_ref = NodeRef::<leptos::html::Input>::new();
    let days = RwSignal::new(String::from("7"));
    let precompiling = RwSignal::new(false);
    // 自动清理是否已关闭（设置值为 0）；手动清理里 0 另有含义，不能混用
    let auto_off = RwSignal::new(false);

    let reload = move || {
        spawn_local(async move {
            if let Ok(r) = api::get::<SystemOverview>("/api/v1/system/overview").await {
                ov.set(r);
            }
            if let Ok(r) = api::get::<StorageResp>("/api/v1/system/storage").await {
                ctx.storage.set(Some(r.clone()));
                st.set(r);
            }
            if let Ok(r) = api::get::<BackupsResp>("/api/v1/system/backups").await {
                backups.set(r.backups);
            }
            if let Ok(r) = api::get::<Vec<InviteRow>>("/api/v1/invites").await {
                invites.set(r);
            }
            if let Ok(r) = api::get::<NetworkResp>("/api/v1/system/network").await {
                net.set(r);
            }
            if let Ok(r) = api::get::<SettingsResp>("/api/v1/system/settings").await {
                auto_off.set(r.cleanup_keep_days == 0);
                // 设置里的 0 表示「关闭自动清理」，手动清理的 0 表示「只留 1 小时」，
                // 含义不同，预填时退回 7 天，避免点一下就把近 1 小时的缓存删光
                days.set(if r.cleanup_keep_days == 0 {
                    "7".to_string()
                } else {
                    r.cleanup_keep_days.to_string()
                });
            }
        });
    };
    reload();

    let cleanup = move |_| {
        let keep = days.get().parse::<i64>().unwrap_or(7);
        let span = if keep <= 0 { "1 小时".to_string() } else { format!("{keep} 天") };
        if !confirm(&format!("删除 {span}以前生成的衍生缓存（拼版 / 边框，含历史目标图），打印时按需重建？")) {
            return;
        }
        spawn_local(async move {
            let body = serde_json::json!({ "keepDays": keep });
            match api::post::<_, CleanupResp>("/api/v1/system/cleanup", &body).await {
                Ok(r) => { toast(ctx, &format!("已清理 {} 个文件，释放 {}", r.removed, fmt_size(r.freed_bytes))); reload(); }
                Err(e) => fail(ctx, e),
            }
        });
    };

    let precompile = move |_| {
        if precompiling.get() { return; }
        precompiling.set(true);
        spawn_local(async move {
            match api::post_empty::<serde_json::Value>("/api/v1/scan/precompile").await {
                Ok(v) => {
                    let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0);
                    let compiled = v.get("compiled").and_then(|x| x.as_u64()).unwrap_or(0);
                    let failed = v.get("failed").and_then(|x| x.as_u64()).unwrap_or(0);
                    let mut msg = format!("扫描目标预编译完成：{compiled}/{total}");
                    if failed > 0 { msg.push_str(&format!("，失败 {failed}")); }
                    toast(ctx, &msg);
                }
                Err(e) => fail(ctx, e),
            }
            precompiling.set(false);
        });
    };

    let upload_tls = move |_| {
        if tls_busy.get() {
            return;
        }
        let Some(cert_input) = cert_ref.get_untracked() else { return };
        let Some(key_input) = key_ref.get_untracked() else { return };
        let cert_file = cert_input.files().and_then(|f| f.get(0));
        let key_file = key_input.files().and_then(|f| f.get(0));
        let (Some(cert_file), Some(key_file)) = (cert_file, key_file) else {
            tls_msg.set("请同时选择证书链（PEM）和私钥（PEM）".into());
            return;
        };
        tls_busy.set(true);
        tls_msg.set(String::new());
        spawn_local(async move {
            let body = match (read_text_file(&cert_file).await, read_text_file(&key_file).await) {
                (Ok(cert), Ok(key)) => serde_json::json!({ "cert": cert, "key": key }),
                (Err(e), _) | (_, Err(e)) => {
                    tls_msg.set(e);
                    tls_busy.set(false);
                    return;
                }
            };
            match api::post::<_, serde_json::Value>("/api/v1/system/tls", &body).await {
                Ok(_) => {
                    tls_msg.set("证书已保存；重启服务后 HTTPS 端口才会监听。".into());
                    if let Some(el) = cert_ref.get_untracked() { el.set_value(""); }
                    if let Some(el) = key_ref.get_untracked() { el.set_value(""); }
                    if let Ok(r) = api::get::<NetworkResp>("/api/v1/system/network").await {
                        net.set(r);
                    }
                }
                Err(e) => tls_msg.set(e.message),
            }
            tls_busy.set(false);
        });
    };

    view! {
        {head("系统", "运行状态、存储清理与备份维护".to_string())}

        <section class="pcard">
            <div class="pcard-head">
                <b>"运行状态"</b>
                <button class="btn" on:click=move |_| reload()>"刷新"</button>
            </div>
            <div class="pcard-body">
                <div class="kv-grid">
                    {move || kv("版本", ov.get().version)}
                    {move || kv("已运行", ov.get().uptime_text())}
                    {move || kv("打印后端", ov.get().print_backend)}
                    {move || kv("数据目录", ov.get().data_dir)}
                    {move || kv("媒体目录", ov.get().media_dir)}
                    {move || kv("数据库", fmt_size(ov.get().db_bytes))}
                    {move || kv("备份", format!("{} 个 · {}", ov.get().backups.files, fmt_size(ov.get().backups.bytes)))}
                </div>
                <div class="kv-grid">
                    {move || kv("用户", format!("{} 位（禁用 {}）", ov.get().counts.users, ov.get().counts.disabled_users))}
                    {move || kv("作品", ov.get().counts.items.to_string())}
                    {move || kv("家庭", ov.get().counts.families.to_string())}
                    {move || kv("分享链接", ov.get().counts.shares.to_string())}
                    {move || kv("活动会话", ov.get().counts.sessions.to_string())}
                </div>
            </div>
        </section>

        <section class="pcard">
            <div class="pcard-head">
                <b>"邀请注册"</b>
                <button class="btn" on:click=move |_| reload()>"刷新"</button>
            </div>
            <div class="pcard-body">
                <p class="muted small">
                    "邀请链接 3 天内有效、仅可注册一个账号；注册成功会记录用户名。"
                    "删除后链接立即失效，已注册账号不受影响。"
                </p>
                <div class="list-col">
                {move || {
                    let list = invites.get();
                    if list.is_empty() {
                        return view! {
                            <div class="empty">"暂无邀请链接；在「用户 → 新建用户」右侧点「邀请注册」生成"</div>
                        }.into_any();
                    }
                    list.into_iter().map(|r| {
                        let del_id = r.id.clone();
                        let title = if r.hint.is_empty() {
                            "邀请链接".to_string()
                        } else {
                            format!("邀请链接 · 尾号 {}", r.hint)
                        };
                        let used = r.status == "used";
                        let meta = if used {
                            let when = r.used_at.as_deref().map(fmt_date).unwrap_or_default();
                            if r.used_by_username.is_empty() {
                                "链接已被使用".to_string()
                            } else if when.is_empty() {
                                format!("注册用户：{}", r.used_by_username)
                            } else {
                                format!("注册用户：{} · {}", r.used_by_username, when)
                            }
                        } else {
                            format!(
                                "创建 {} · 到期 {}",
                                fmt_date(&r.created_at),
                                fmt_date(&r.expires_at)
                            )
                        };
                        let (label, pill_class) = match r.status.as_str() {
                            "used" => ("已使用", "pill blue"),
                            "expired" => ("已过期", "pill bad"),
                            _ => ("待使用", "pill ok"),
                        };
                        view! {
                            <div class="list-row">
                                <div class="grow">
                                    <b>{title}</b>
                                    <small class="muted small">{meta}</small>
                                </div>
                                <span class=pill_class>{label}</span>
                                <button class="btn danger" on:click=move |_| {
                                    let id = del_id.clone();
                                    if !confirm("删除该邀请链接？删除后链接立即失效，已注册账号不受影响。") { return; }
                                    spawn_local(async move {
                                        match api::delete::<serde_json::Value>(&format!("/api/v1/invites/{id}")).await {
                                            Ok(_) => { toast(ctx, "邀请链接已删除"); reload(); }
                                            Err(e) => fail(ctx, e),
                                        }
                                    });
                                }>"删除"</button>
                            </div>
                        }
                    }).collect_view().into_any()
                }}
                </div>
            </div>
        </section>

        <section class="pcard">
            <div class="pcard-head">
                <b>"网络与 HTTPS"</b>
                <span class="muted small">"默认 HTTP 8090 / HTTPS 8091"</span>
            </div>
            <div class="pcard-body">
                <div class="kv-grid">
                    {move || kv("HTTP 端口", net.get().http_port.to_string())}
                    {move || kv("HTTPS 端口", net.get().https_port.to_string())}
                    {move || kv("HTTPS 状态", if net.get().https_active {
                        "已启用".into()
                    } else if net.get().https_configured {
                        "已配置，重启后生效".into()
                    } else {
                        "未配置".into()
                    })}
                    {move || kv("证书", if net.get().cert_present { "已上传" } else { "未上传" }.into())}
                    {move || kv("私钥", if net.get().key_present { "已上传" } else { "未上传" }.into())}
                </div>
                <p class="muted small">
                    "上传 PEM 证书链（fullchain）和私钥后，需重启服务才会在 8091 监听 HTTPS；"
                    "8090 的 HTTP 入口会继续保留。修改端口需要同步调整 compose 的端口映射。"
                </p>
                <div class="row" style="gap:10px; flex-wrap:wrap; align-items:flex-end;">
                    <label class="field grow"><span>"证书链 PEM"</span>
                        <input node_ref=cert_ref type="file" accept=".pem,.crt,.cer,application/x-pem-file"/>
                    </label>
                    <label class="field grow"><span>"私钥 PEM"</span>
                        <input node_ref=key_ref type="file" accept=".pem,.key,application/x-pem-file"/>
                    </label>
                    <button class="btn primary" disabled=move || tls_busy.get() on:click=upload_tls>
                        {move || if tls_busy.get() { "上传中…" } else { "上传证书与私钥" }}
                    </button>
                </div>
                {move || (!tls_msg.get().is_empty()).then(|| view! {
                    <p class="muted small">{move || tls_msg.get()}</p>
                })}
                <p class="muted small">
                    {move || format!(
                        "证书路径：{} · 私钥路径：{}",
                        net.get().cert_path.clone().unwrap_or_else(|| "—".into()),
                        net.get().key_path.clone().unwrap_or_else(|| "—".into()),
                    )}
                </p>
            </div>
        </section>

        <section class="pcard">
            <div class="pcard-head"><b>"存储与清理"</b></div>
            <div class="pcard-body">
                {move || {
                    let d = st.get();
                    let total = d.total_bytes.max(1);
                    let cap = d.container_limit_bytes.unwrap_or(0);
                    // 进度条按容器上限计算，而不是按「已用总量」——后者在总量很小时
                    // 会让几十 MB 的原件看起来占满整条，容易误判容量。
                    let basis = if cap > 0 { cap } else { total };
                    let pct = |bytes: i64| {
                        (bytes as f64 / basis as f64 * 100.0).clamp(0.0, 100.0)
                    };
                    let summary = format!(
                        "合计 {} · 容器上限 {} · 队列 {} 待打 / {} 失败",
                        fmt_size(d.total_bytes),
                        if cap > 0 { fmt_size(cap) } else { "未设置".into() },
                        d.print_jobs.queued, d.print_jobs.failed,
                    );
                    view! {
                        <div class="usage-row">
                            <div class="usage"><div class="usage-top"><span>"作品媒体（原件+转码）"</span>
                                <span>{format!("{} · {} 个文件", fmt_size(d.media.bytes), d.media.files)}</span></div>
                                <div class="usage-track"><div class="usage-fill" style=format!("width:{:.2}%;background:#2563eb", pct(d.media.bytes))></div></div></div>
                            <div class="usage"><div class="usage-top"><span>"衍生缓存（可清理）"</span>
                                <span>{format!("{} · {} 个文件", fmt_size(d.derived.bytes), d.derived.files)}</span></div>
                                <div class="usage-track"><div class="usage-fill" style=format!("width:{:.2}%;background:#f59e0b", pct(d.derived.bytes))></div></div></div>
                            <div class="usage"><div class="usage-top"><span>"数据库"</span>
                                <span>{format!("{} · 1 个文件", fmt_size(d.database.bytes))}</span></div>
                                <div class="usage-track"><div class="usage-fill" style=format!("width:{:.2}%;background:#0ea5e9", pct(d.database.bytes))></div></div></div>
                            <p class="muted small">{summary}</p>
                        </div>
                    }
                }}
                <p class="muted small">{move || if auto_off.get() {
                    "自动清理已关闭（保留期设为 0）；这里选择的是本次手动清理的范围。"
                } else {
                    "自动清理按「打印队列 → 打印机 → 打印与保留」里的保留期每 6 小时执行一次；这里选择的是本次手动清理的范围。"
                }}</p>
                <div class="row">
                    <select on:change=move |ev| days.set(event_target_value(&ev))>
                        <option value="30" selected=move || days.get() == "30">"清理 30 天前的缓存"</option>
                        <option value="7" selected=move || days.get() == "7">"清理 7 天前的缓存"</option>
                        <option value="1" selected=move || days.get() == "1">"清理 1 天前的缓存"</option>
                        <option value="0" selected=move || days.get() == "0">"清理 1 小时前的缓存"</option>
                    </select>
                    <button class="btn primary" on:click=cleanup>"清理衍生缓存"</button>
                    <button class="btn" disabled=move || precompiling.get() on:click=precompile>
                        {move || if precompiling.get() { "预编译中…" } else { "预编译扫描目标" }}
                    </button>
                </div>
                <p class="muted small">"清理只影响拼版 / 边框和历史目标图 PNG，下次打印按需重建；相册原件与数据库不受影响。"</p>
            </div>
        </section>

        <section class="pcard">
            <div class="pcard-head"><b>"数据库维护"</b></div>
            <div class="pcard-body">
                <div class="row">
                    <button class="btn" on:click=move |_| {
                        spawn_local(async move {
                            match api::get::<IntegrityResp>("/api/v1/system/integrity").await {
                                Ok(r) => {
                                    integrity.set(format!(
                                        "检查结果：{} · 外键异常 {} 处 · {}",
                                        r.quick_check, r.foreign_key_issues,
                                        if r.ok { "正常" } else { "需要关注" }
                                    ));
                                }
                                Err(e) => fail(ctx, e),
                            }
                        });
                    }>"完整性检查"</button>
                    <button class="btn" on:click=move |_| {
                        if !confirm("执行 VACUUM 压缩数据库？期间写入会短暂等待。") { return; }
                        spawn_local(async move {
                            match api::post_empty::<VacuumResp>("/api/v1/system/vacuum").await {
                                Ok(r) => {
                                    toast(ctx, &format!("已压缩，释放 {}", fmt_size(r.saved_bytes)));
                                    reload();
                                }
                                Err(e) => fail(ctx, e),
                            }
                        });
                    }>"压缩数据库"</button>
                    <button class="btn primary" on:click=move |_| {
                        spawn_local(async move {
                            match api::post_empty::<serde_json::Value>("/api/v1/system/backup").await {
                                Ok(_) => { toast(ctx, "已生成备份"); reload(); }
                                Err(e) => fail(ctx, e),
                            }
                        });
                    }>"立即备份"</button>
                </div>
                <p class="muted small">{move || integrity.get()}</p>

                <div class="sub-title">"备份文件"</div>
                <div class="list-col">
                {move || {
                    let list = backups.get();
                    if list.is_empty() {
                        return view! { <div class="empty">"暂无备份"</div> }.into_any();
                    }
                    list.into_iter().map(|b| {
                        let href = format!("/api/v1/system/backups/{}", b.name);
                        let name = b.name.clone();
                        let del_name = b.name.clone();
                        view! {
                            <div class="list-row">
                                <div class="grow">
                                    <b>{name}</b>
                                    <small class="muted small">{fmt_size(b.bytes)}</small>
                                </div>
                                <a class="btn" href=href download=true>"下载"</a>
                                <button class="btn danger" on:click=move |_| {
                                    let n = del_name.clone();
                                    if !confirm(&format!("删除备份 {n}？删除后不可恢复。")) { return; }
                                    spawn_local(async move {
                                        match api::delete::<serde_json::Value>(&format!("/api/v1/system/backups/{n}")).await {
                                            Ok(_) => { toast(ctx, "备份已删除"); reload(); }
                                            Err(e) => fail(ctx, e),
                                        }
                                    });
                                }>"删除"</button>
                            </div>
                        }
                    }).collect_view().into_any()
                }}
                </div>
            </div>
        </section>
    }
}
