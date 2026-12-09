//! 核心视图：登录 / 相册 / 回收站 / 扫描 / 详情 / 打印队列 / 用户 / 系统
//!
//! 版式遵循方案 A（Aperture Light）：左侧 248px 导航栏 + 右侧内容区，
//! 顶部为面包屑、搜索与上传入口。旧单文件壳已下线，不再有 `/classic`。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::spawn_local;

use crate::api;
use crate::models::*;
use crate::pages;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Album,
    Trash,
}

/// 左侧导航选中项
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Album,
    Trash,
    Queue,
    Users,
    Families,
    System,
}

impl Nav {
    /// 左侧导航是否处在“工作台内容区”（相册 / 回收站）
    fn is_browser(self) -> bool {
        matches!(self, Nav::Album | Nav::Trash)
    }
}

#[derive(Clone, Copy)]
pub struct Ctx {
    pub user: RwSignal<Option<User>>,
    pub toast: RwSignal<Option<String>>,
    pub tab: RwSignal<Tab>,
    pub page: RwSignal<i64>,
    pub items: RwSignal<Vec<Item>>,
    pub total: RwSignal<i64>,
    pub stats: RwSignal<Stats>,
    pub q: RwSignal<String>,
    /// 相册/回收站排序键：taken（拍摄时间）/ added（入库时间）/ deleted（删除时间）
    pub sort_key: RwSignal<String>,
    /// 排序方向：true=新→旧
    pub sort_desc: RwSignal<bool>,
    /// 每页数量：50 / 100 / 200
    pub page_size: RwSignal<i64>,
    pub detail: RwSignal<Option<Item>>,
    pub busy: RwSignal<bool>,
    /// 分享结果弹层
    pub share: RwSignal<Option<ShareResp>>,
    /// 左侧导航当前项
    pub nav: RwSignal<Nav>,
    /// 侧栏存储用量（管理员才有）
    pub storage: RwSignal<Option<StorageResp>>,
    /// 全屏扫描识别层
    pub scan_open: RwSignal<bool>,
    /// 所有用户可读的打印默认值
    pub print_defaults: RwSignal<PrintDefaults>,
    /// 登录/登出代次：长任务（上传等）用它判断会话是否已经切换。
    pub auth_epoch: RwSignal<u64>,
    /// 列表请求代次：后发请求优先，旧响应不能覆盖新视图。
    pub load_seq: RwSignal<u64>,
    /// toast 代次：旧定时器不能清掉新 toast。
    pub toast_seq: RwSignal<u64>,
}

impl Ctx {
    pub fn new() -> Self {
        Self {
            user: RwSignal::new(None),
            toast: RwSignal::new(None),
            tab: RwSignal::new(Tab::Album),
            page: RwSignal::new(1),
            items: RwSignal::new(Vec::new()),
            total: RwSignal::new(0),
            stats: RwSignal::new(Stats::default()),
            q: RwSignal::new(String::new()),
            sort_key: RwSignal::new(String::from("taken")),
            sort_desc: RwSignal::new(true),
            page_size: RwSignal::new(50),
            detail: RwSignal::new(None),
            busy: RwSignal::new(false),
            share: RwSignal::new(None),
            nav: RwSignal::new(Nav::Album),
            storage: RwSignal::new(None),
            scan_open: RwSignal::new(false),
            print_defaults: RwSignal::new(PrintDefaults::default()),
            auth_epoch: RwSignal::new(0),
            load_seq: RwSignal::new(0),
            toast_seq: RwSignal::new(0),
        }
    }
}

/// 建作品失败后删掉刚上传的孤儿文件；服务端会拒绝删除仍被引用的文件。
async fn cleanup_upload(name: &str) {
    if name.is_empty() {
        return;
    }
    let _ = api::delete::<serde_json::Value>(&format!("/api/v1/media/{}", enc(name))).await;
}

pub fn toast(ctx: Ctx, msg: impl Into<String>) {
    ctx.toast.set(Some(msg.into()));
    let seq = ctx.toast_seq.get().wrapping_add(1);
    ctx.toast_seq.set(seq);
    let cb = Closure::once_into_js(move || {
        // 旧 toast 的计时器不能把新 toast 提前清掉。
        if ctx.toast_seq.get() == seq {
            ctx.toast.set(None);
        }
    });
    let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(
        cb.unchecked_ref::<js_sys::Function>(),
        2400,
    );
}

pub fn fail(ctx: Ctx, e: api::ApiError) {
    if e.unauthorized() {
        api::set_csrf("");
        ctx.user.set(None);
    }
    toast(ctx, e.message);
}

fn scan_document() -> Option<web_sys::Document> {
    web_sys::window().and_then(|w| w.document())
}

/// 扫描时把浏览器 UI 收起来。必须由用户手势同步调用。
/// 同时把 theme-color 改成黑色，让 Android 状态栏与扫描背景一致。
fn set_scan_theme(scanning: bool) {
    if let Some(doc) = scan_document() {
        if let Ok(Some(meta)) = doc.query_selector("meta[name=theme-color]") {
            let _ = meta.set_attribute("content", if scanning { "#000000" } else { "#f5f6f8" });
        }
    }
}

fn request_scan_fullscreen() {
    if let Some(doc) = scan_document() {
        if doc.fullscreen_element().is_none() {
            if let Some(el) = doc.document_element() {
                let _ = el.request_fullscreen();
            }
        }
    }
    set_scan_theme(true);
}

fn exit_scan_fullscreen() {
    if let Some(doc) = scan_document() {
        if doc.fullscreen_element().is_some() {
            let _ = doc.exit_fullscreen();
        }
    }
    set_scan_theme(false);
}

/// 主页面标题右侧共用的全屏扫描入口。
#[component]
pub fn ScanButton(ctx: Ctx) -> impl IntoView {
    view! {
        <button class="btn scan-btn" type="button" title="进入全屏扫描识别"
            aria-label="进入全屏扫描识别"
            on:click=move |_| {
                request_scan_fullscreen();
                ctx.scan_open.set(true);
            }>
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
                <path d="M4 8V5a1 1 0 011-1h3M16 4h3a1 1 0 011 1v3M20 16v3a1 1 0 01-1 1h-3M8 20H5a1 1 0 01-1-1v-3"/>
                <path d="M4 12h16"/>
            </svg>
            <span>"扫描"</span>
        </button>
    }
}

fn page_count(total: i64, size: i64) -> i64 {
    ((total + size - 1) / size).max(1)
}

fn enc(s: &str) -> String {
    js_sys::encode_uri_component(s).as_string().unwrap_or_default()
}

pub async fn load(ctx: Ctx) {
    let seq = ctx.load_seq.get().wrapping_add(1);
    ctx.load_seq.set(seq);
    let size = ctx.page_size.get().max(1);
    let mut qs = format!("/api/v1/items?page={}&pageSize={size}", ctx.page.get());
    if ctx.tab.get() == Tab::Trash {
        qs.push_str("&trash=1");
    }
    let kw = ctx.q.get();
    if !kw.trim().is_empty() {
        qs.push_str(&format!("&q={}", enc(kw.trim())));
    }
    qs.push_str("&sort=");
    qs.push_str(&ctx.sort_key.get());
    qs.push_str(if ctx.sort_desc.get() { "&order=desc" } else { "&order=asc" });
    match api::get::<ListResp>(&qs).await {
        Ok(r) => {
            if ctx.load_seq.get() != seq {
                return;             // 已有更新的列表请求
            }
            // 末页删/恢复最后一件后，页码可能越界：夹到最后一页重新拉一次。
            if r.items.is_empty() && r.total > 0 && ctx.page.get() > 1 {
                let pages = page_count(r.total, size);
                if pages < ctx.page.get() {
                    ctx.page.set(pages);
                    spawn_local(async move { load(ctx).await });
                    return;
                }
            }
            ctx.items.set(r.items);
            ctx.total.set(r.total);
        }
        Err(e) => {
            if ctx.load_seq.get() == seq {
                fail(ctx, e);
            }
            return;
        }
    }
    if ctx.load_seq.get() != seq {
        return;
    }
    if let Ok(s) = api::get::<Stats>("/api/v1/items/stats").await {
        if ctx.load_seq.get() == seq {
            ctx.stats.set(s);
        }
    }
}

async fn boot(ctx: Ctx) {
    match api::get::<AuthResp>("/api/v1/auth/me").await {
        Ok(r) => {
            api::set_csrf(&r.csrf_token);
            clear_ui_state(ctx);
            ctx.user.set(Some(r.user));
            load_globals(ctx).await;
            load(ctx).await;
        }
        Err(_) => {
            ctx.user.set(None);
            clear_ui_state(ctx);
        }
    }
}

/// 退出/换账号时清掉所有跨账号的内存状态，避免新用户首屏看到上一个账号的详情/分享。
fn clear_ui_state(ctx: Ctx) {
    ctx.auth_epoch.update(|n| *n = n.wrapping_add(1));
    ctx.load_seq.update(|n| *n = n.wrapping_add(1));
    ctx.busy.set(false);
    ctx.tab.set(Tab::Album);
    ctx.detail.set(None);
    ctx.share.set(None);
    ctx.nav.set(Nav::Album);
    ctx.q.set(String::new());
    ctx.page.set(1);
    ctx.scan_open.set(false);
    ctx.items.set(Vec::new());
    ctx.total.set(0);
    ctx.stats.set(Stats::default());
    ctx.storage.set(None);
    ctx.print_defaults.set(PrintDefaults::default());
}

/// 登录成功后补拉全局数据（打印默认值、管理员侧栏存储），不再要求刷新页面。
async fn load_globals(ctx: Ctx) {
    if let Ok(d) = api::get::<PrintDefaults>("/api/v1/print-defaults").await {
        ctx.print_defaults.set(d);
    }
    if ctx.user.get_untracked().map(|u| u.is_admin()).unwrap_or(false) {
        if let Ok(st) = api::get::<StorageResp>("/api/v1/system/storage").await {
            ctx.storage.set(Some(st));
        }
    }
}

/// 邀请注册 token：来自 `/?invite=<token>`
fn invite_token_from_url() -> Option<String> {
    let search = window().location().search().ok()?;
    search
        .trim_start_matches('?')
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == "invite")
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
}

pub fn app() -> impl IntoView {
    let ctx = Ctx::new();
    spawn_local(boot(ctx));
    // 邀请链接优先于登录态：被邀请人打开链接即可注册，不被本机旧会话挡住
    let invite = RwSignal::new(invite_token_from_url());

    view! {
        <div class="app">
            {move || match invite.get() {
                Some(_) => view! { <InviteRegister ctx=ctx invite=invite/> }.into_any(),
                None => match ctx.user.get() {
                    Some(u) => view! { <Shell ctx=ctx user=u/> }.into_any(),
                    None => view! { <Login ctx=ctx/> }.into_any(),
                },
            }}
            {move || ctx.toast.get().map(|t| view! { <div class="toast show">{t}</div> })}
        </div>
    }
}

/* ---------------- 邀请注册 ---------------- */

/// 邀请注册页：校验链接 → 填账号 → 注册成功直接登录进工作台。
#[component]
fn InviteRegister(ctx: Ctx, invite: RwSignal<Option<String>>) -> impl IntoView {
    let token = invite.get_untracked().unwrap_or_default();
    let info = RwSignal::new(InviteInfo::default());
    let loaded = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let msg = RwSignal::new(String::new());
    let name = RwSignal::new(String::new());
    let display = RwSignal::new(String::new());
    let pass = RwSignal::new(String::new());
    let pass2 = RwSignal::new(String::new());

    let token_for_info = token.clone();
    spawn_local(async move {
        match api::get::<InviteInfo>(&format!("/api/v1/invite/{token_for_info}")).await {
            Ok(r) => info.set(r),
            Err(e) => msg.set(e.message),
        }
        loaded.set(true);
    });

    let back = move |_| {
        if let Ok(h) = window().history() {
            let _ = h.replace_state_with_url(&JsValue::NULL, "", Some("/"));
        }
        invite.set(None);
    };

    // 包一层 Arc：视图闭包会重算，FnOnce 的提交闭包不能直接 move 进去。
    let submit: std::sync::Arc<dyn Fn(leptos::ev::SubmitEvent) + Send + Sync> =
        std::sync::Arc::new(move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get() || info.get().status != "active" {
            return;
        }
        let u = name.get().trim().to_string();
        let p = pass.get();
        if u.chars().count() < 2 || u.chars().count() > 32 {
            msg.set("用户名需 2-32 位".into());
            return;
        }
        if !u
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.')
        {
            msg.set("用户名只能包含字母、数字、下划线、点、短横线".into());
            return;
        }
        if p.chars().count() < 8 {
            msg.set("密码至少 8 位".into());
            return;
        }
        if p != pass2.get() {
            msg.set("两次输入的密码不一致".into());
            return;
        }
        busy.set(true);
        msg.set(String::new());
        let path = format!("/api/v1/invite/{token}/register");
        let body = serde_json::json!({
            "username": u,
            "password": p,
            "displayName": display.get(),
        });
        spawn_local(async move {
            match api::post::<_, AuthResp>(&path, &body).await {
                Ok(r) => {
                    api::set_csrf(&r.csrf_token);
                    clear_ui_state(ctx);
                    ctx.user.set(Some(r.user));
                    load_globals(ctx).await;
                    load(ctx).await;
                    if let Ok(h) = window().history() {
                        let _ = h.replace_state_with_url(&JsValue::NULL, "", Some("/"));
                    }
                    invite.set(None);
                    toast(ctx, "注册成功，已自动登录");
                }
                Err(e) => {
                    msg.set(e.message);
                    busy.set(false);
                }
            }
        });
    });

    view! {
        <div class="login-wrap">
            <div class="login-card">
                <h1>"AR Portrait"</h1>
                <p class="muted">"邀请注册 · 链接 3 天内有效，仅可注册一个账号"</p>
                {move || {
                    if !loaded.get() {
                        view! { <div class="msg">"正在校验邀请链接…"</div> }.into_any()
                    } else if info.get().status == "active" {
                        let expires = fmt_date(&info.get().expires_at);
                        let submit = submit.clone();
                        view! {
                            <form on:submit=move |ev| submit(ev)>
                                <label class="field">
                                    <span>"用户名"</span>
                                    <input type="text" autocomplete="username" placeholder="2-32 位"
                                        prop:value=move || name.get()
                                        on:input=move |ev| name.set(event_target_value(&ev))/>
                                </label>
                                <label class="field">
                                    <span>"显示名"</span>
                                    <input type="text" placeholder="可选"
                                        prop:value=move || display.get()
                                        on:input=move |ev| display.set(event_target_value(&ev))/>
                                </label>
                                <label class="field">
                                    <span>"密码"</span>
                                    <input type="password" autocomplete="new-password" placeholder="至少 8 位"
                                        prop:value=move || pass.get()
                                        on:input=move |ev| pass.set(event_target_value(&ev))/>
                                </label>
                                <label class="field">
                                    <span>"确认密码"</span>
                                    <input type="password" autocomplete="new-password" placeholder="再输入一次"
                                        prop:value=move || pass2.get()
                                        on:input=move |ev| pass2.set(event_target_value(&ev))/>
                                </label>
                                <div class="msg">{move || msg.get()}</div>
                                <button class="btn primary wide" type="submit" disabled=move || busy.get()>
                                    {move || if busy.get() { "注册中…" } else { "注册并登录" }}
                                </button>
                                <p class="muted small">{format!("有效期至 {expires}")}</p>
                            </form>
                        }.into_any()
                    } else {
                        let text = if !msg.get().is_empty() {
                            msg.get()
                        } else if !info.get().message.is_empty() {
                            info.get().message
                        } else {
                            "邀请链接不可用".to_string()
                        };
                        view! {
                            <div class="msg">{text}</div>
                            <button class="btn wide" on:click=back>"返回登录"</button>
                        }.into_any()
                    }
                }}
            </div>
        </div>
    }
}

/* ---------------- 登录 ---------------- */

#[component]
fn Login(ctx: Ctx) -> impl IntoView {
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let msg = RwSignal::new(String::new());
    let busy = RwSignal::new(false);

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let u = username.get().trim().to_string();
        let p = password.get();
        if u.is_empty() || p.is_empty() {
            msg.set("请输入账号和密码".into());
            return;
        }
        busy.set(true);
        msg.set(String::new());
        spawn_local(async move {
            let body = serde_json::json!({ "username": u, "password": p });
            match api::post::<_, AuthResp>("/api/v1/auth/login", &body).await {
                Ok(r) => {
                    api::set_csrf(&r.csrf_token);
                    password.set(String::new());
                    clear_ui_state(ctx);
                    ctx.user.set(Some(r.user));
                    load_globals(ctx).await;
                    load(ctx).await;
                }
                Err(e) => msg.set(if e.status == 401 { "账号或密码不正确".into() } else { e.message }),
            }
            busy.set(false);
        });
    };

    view! {
        <div class="login-wrap">
            <form class="login-card" on:submit=submit>
                <h1>"AR Portrait"</h1>
                <p class="muted">"家里的 AR 相册 · 打印照片 · 手机扫图看动起来"</p>
                <label class="field">
                    <span>"账号"</span>
                    <input type="text" autocomplete="username"
                        prop:value=move || username.get()
                        on:input=move |ev| username.set(event_target_value(&ev))/>
                </label>
                <label class="field">
                    <span>"密码"</span>
                    <input type="password" autocomplete="current-password"
                        prop:value=move || password.get()
                        on:input=move |ev| password.set(event_target_value(&ev))/>
                </label>
                <div class="msg">{move || msg.get()}</div>
                <button class="btn primary wide" type="submit" disabled=move || busy.get()>
                    {move || if busy.get() { "登录中…" } else { "登录" }}
                </button>
            </form>
        </div>
    }
}

/* ---------------- 主壳 ---------------- */

#[component]
fn Shell(ctx: Ctx, user: User) -> impl IntoView {
    // 上传弹窗：照片必选、视频可选，按下标一一配对
    let photo_ref = NodeRef::<html::Input>::new();
    let video_ref = NodeRef::<html::Input>::new();
    let upload_open = RwSignal::new(false);
    let up_photos = RwSignal::new(Vec::<web_sys::File>::new());
    let up_videos = RwSignal::new(Vec::<web_sys::File>::new());

    let open_upload = move |_| {
        up_photos.set(Vec::new());
        up_videos.set(Vec::new());
        upload_open.set(true);
    };

    let on_photos = move |_| {
        if let Some(el) = photo_ref.get() {
            if let Some(fl) = el.files() {
                let list: Vec<web_sys::File> =
                    (0..fl.length()).filter_map(|i| fl.get(i)).collect();
                up_photos.set(list);
            }
            el.set_value("");
        }
    };

    let on_videos = move |_| {
        if let Some(el) = video_ref.get() {
            if let Some(fl) = el.files() {
                let list: Vec<web_sys::File> =
                    (0..fl.length()).filter_map(|i| fl.get(i)).collect();
                up_videos.set(list);
            }
            el.set_value("");
        }
    };

    let start_upload = move |_| {
        let photos = up_photos.get();
        let videos = up_videos.get();
        if photos.is_empty() {
            toast(ctx, "请先选择至少一张照片");
            return;
        }
        if videos.len() > 1 {
            toast(ctx, "一次最多 1 段视频，请分批上传");
            return;
        }
        if !videos.is_empty() && photos.len() > 1 {
            toast(ctx, "1 段视频只能配 1 张照片，请分批上传");
            return;
        }
        upload_open.set(false);
        ctx.busy.set(true);
        let epoch = ctx.auth_epoch.get();
        spawn_local(async move {
            let total = photos.len();
            let mut done = 0usize;
            let mut auto_video = 0usize;
            for (i, f) in photos.into_iter().enumerate() {
                // 上传循环跨 await；用户登出/换号后必须停，不能拿新会话继续传旧文件。
                if ctx.auth_epoch.get() != epoch {
                    break;
                }
                match api::upload(&f).await {
                    Ok(up) => {
                        // 照片上传期间可能已登出/换号，先停，别把旧视频传到新会话。
                        if ctx.auth_epoch.get() != epoch {
                            break;
                        }
                        // 只有「1 张照片 + 1 段视频」才配对；多张照片各自成作品，视频以后单独补
                        let mut video_name = None;
                        if i == 0 {
                            if let Some(v) = videos.first() {
                                match api::upload(v).await {
                                    Ok(vup) => video_name = Some(vup.file_name),
                                    Err(e) => {
                                        cleanup_upload(&up.file_name).await;
                                        let stop = e.unauthorized() || ctx.auth_epoch.get() != epoch;
                                        if ctx.auth_epoch.get() == epoch {
                                            fail(ctx, e);
                                        }
                                        if stop {
                                            break;
                                        }
                                        continue;
                                    }
                                }
                            }
                        }
                        // 没单独选视频时，用「动态照片」里内嵌的那段（服务端抽出来的）
                        if video_name.is_none() {
                            if let Some(vn) = up.video_file_name.clone() {
                                if !vn.is_empty() {
                                    video_name = Some(vn);
                                    auto_video += 1;
                                }
                            }
                        }
                        // 作品默认名由服务端按「图片创建时间」生成：优先原图 EXIF 拍摄时间，
                        // 没有 EXIF 时用浏览器给出的文件创建/修改时间。这里只上报时间，
                        // 不再自己拼标题，保证 Web 与 Android 的命名规则完全一致。
                        let taken_at = local_rfc3339(f.last_modified());
                        let video_cleanup = video_name.clone();
                        let req = CreateItemReq {
                            title: None,
                            note: None,
                            image_name: up.file_name.clone(),
                            video_name,
                            taken_at: Some(taken_at),
                            sha256: up.sha256.clone(),
                        };
                        if ctx.auth_epoch.get() != epoch {
                            break;
                        }
                        let image_cleanup = up.file_name.clone();
                        match api::post::<_, Item>("/api/v1/items", &req).await {
                            Ok(_) => done += 1,
                            Err(e) => {
                                cleanup_upload(&image_cleanup).await;
                                if let Some(v) = video_cleanup.as_deref() {
                                    cleanup_upload(v).await;
                                }
                                let stop = e.unauthorized() || ctx.auth_epoch.get() != epoch;
                                if ctx.auth_epoch.get() == epoch {
                                    fail(ctx, e);
                                }
                                if stop {
                                    break;
                                }
                                continue;
                            }
                        }
                    }
                    Err(e) => {
                        let stop = e.unauthorized() || ctx.auth_epoch.get() != epoch;
                        if ctx.auth_epoch.get() == epoch {
                            fail(ctx, e);
                        }
                        if stop {
                            break;
                        }
                        continue;
                    }
                }
            }
            // 会话已切换时不要再弹旧账号的“已上传”或刷新新账号列表。
            if ctx.auth_epoch.get() != epoch {
                return;
            }
            let extra = if auto_video > 0 {
                format!("，其中 {auto_video} 张自动拆出内嵌视频")
            } else {
                String::new()
            };
            toast(ctx, format!("已上传 {done}/{total}{extra}"));
            ctx.busy.set(false);
            load(ctx).await;
        });
    };

    let logout = move |_| {
        spawn_local(async move {
            match api::post_empty::<serde_json::Value>("/api/v1/auth/logout").await {
                Ok(_) => {
                    api::set_csrf("");
                    ctx.user.set(None);
                    clear_ui_state(ctx);
                }
                Err(e) if e.unauthorized() => {
                    // 会话已失效：本地也必须清掉，否则刷新会停在半登录态。
                    api::set_csrf("");
                    ctx.user.set(None);
                    clear_ui_state(ctx);
                }
                Err(e) => {
                    // 服务端会话还在，不能只清本地假装退出；否则刷新会又自动登录。
                    toast(ctx, format!("退出失败，请重试：{}", e.message));
                }
            }
        });
    };

    let search = move |ev| {
        ctx.q.set(event_target_value(&ev));
        ctx.page.set(1);
        spawn_local(async move { load(ctx).await });
    };


    // 拼版 / 证件照：先多选照片，再打开预览弹窗确认打印机、份数、纸张与排版
    let sheet_mode = RwSignal::new(false);
    let sheet_kind = RwSignal::new(String::from("sheet")); // sheet | idphoto
    let picked = RwSignal::new(Vec::<String>::new());
    // 普通多选模式（长按进入）：与拼版/证件照的选择共用 picked，但 UI 和动作不同。
    let select_mode = RwSignal::new(false);
    // 长按已经处理过，吞掉紧随其后的 click。
    let suppress_click = RwSignal::new(false);
    // 查重弹窗：只由「查重」按钮触发，不做后台预计算。
    let dup_open = RwSignal::new(false);
    let dup_loading = RwSignal::new(false);
    let dup_exact = RwSignal::new(Vec::<Vec<Item>>::new());
    let dup_similar = RwSignal::new(Vec::<Vec<Item>>::new());
    let dup_picked = RwSignal::new(Vec::<String>::new());
    // (item id, video URL)：同一时间只保留一个播放器。
    let dup_playing = RwSignal::new(None::<(String, String)>);
    let dialog = RwSignal::new(None::<PrintDraft>);
    // 相册顶栏「分享链接管理」弹层
    let share_mgmt = RwSignal::new(false);
    let member_mgmt = RwSignal::new(false);
    let sort_open = RwSignal::new(false);
    let set_sort = move |key: &'static str, desc: bool| {
        ctx.sort_key.set(key.to_string());
        ctx.sort_desc.set(desc);
        ctx.page.set(1);
        sort_open.set(false);
        spawn_local(async move { load(ctx).await });
    };

    let enter_sheet = move |kind: &'static str| {
        sheet_mode.set(true);
        sheet_kind.set(kind.to_string());
        picked.set(Vec::new());
    };
    let open_sheet = move || {
        let ids = picked.get();
        if ids.is_empty() {
            toast(ctx, "先点选照片，可多选");
            return;
        }
        let metas: Vec<PrintItemMeta> = ids
            .iter()
            .filter_map(|id| {
                ctx.items.get().iter().find(|it| &it.id == id).map(|it| PrintItemMeta {
                    id: it.id.clone(),
                    title: it.display_title(),
                    image_name: it.image_name.clone(),
                })
            })
            .collect();
        if metas.len() != ids.len() {
            toast(ctx, "有照片已不在当前页，请刷新后重试");
            return;
        }
        let n = metas.len();
        let def = ctx.print_defaults.get_untracked();
        dialog.set(Some(PrintDraft {
            job_id: None,
            mode: sheet_kind.get(),
            items: metas,
            copies: 1,
            paper: if sheet_kind.get() == "idphoto" || def.print_media_default.is_empty() {
                "4x6".into()
            } else {
                def.print_media_default.clone()
            },
            printer_id: None,
            id_size: "1".into(),
            note: String::new(),
            margin_mm: def.print_margin_mm,
            quality: if def.print_quality.is_empty() { "high".into() } else { def.print_quality.clone() },
            color_mode: if def.print_color_mode.is_empty() { "color".into() } else { def.print_color_mode.clone() },
            media_type: if def.print_media_type.is_empty() { "photo".into() } else { def.print_media_type.clone() },
            border_custom: false,
            border_text: String::new(),
            border_font: "genyo".into(),
            border_size: 12,
            transforms: vec![PhotoTransform::default(); n],
        }));
    };

    // 普通多选动作（长按进入；与拼版模式共用 picked）
    let exit_select = move || {
        select_mode.set(false);
        picked.set(Vec::new());
    };
    let print_selected = move |_| {
        if picked.get().is_empty() {
            toast(ctx, "先选择照片");
            return;
        }
        sheet_kind.set("sheet".into());
        open_sheet();
    };
    let delete_selected = move |_| {
        let ids = picked.get();
        if ids.is_empty() {
            return;
        }
        if !window()
            .confirm_with_message(&format!("确定把选中的 {} 件移入回收站？", ids.len()))
            .unwrap_or(false)
        {
            return;
        }
        spawn_local(async move {
            match api::post::<_, serde_json::Value>(
                "/api/v1/items/batch/trash",
                &serde_json::json!({ "ids": ids }),
            )
            .await
            {
                Ok(_) => {
                    toast(ctx, "已移入回收站");
                    select_mode.set(false);
                    picked.set(Vec::new());
                    load(ctx).await;
                }
                Err(e) => fail(ctx, e),
            }
        });
    };
    let restore_selected = move |_| {
        let ids = picked.get();
        if ids.is_empty() {
            return;
        }
        spawn_local(async move {
            match api::post::<_, serde_json::Value>(
                "/api/v1/items/batch/restore",
                &serde_json::json!({ "ids": ids }),
            )
            .await
            {
                Ok(_) => {
                    toast(ctx, "已恢复");
                    select_mode.set(false);
                    picked.set(Vec::new());
                    load(ctx).await;
                }
                Err(e) => fail(ctx, e),
            }
        });
    };
    let purge_selected = move |_| {
        let ids = picked.get();
        if ids.is_empty() {
            return;
        }
        if !window()
            .confirm_with_message(&format!(
                "确定彻底删除选中的 {} 件？此操作不可恢复。",
                ids.len()
            ))
            .unwrap_or(false)
        {
            return;
        }
        spawn_local(async move {
            match api::post::<_, serde_json::Value>(
                "/api/v1/items/batch/purge",
                &serde_json::json!({ "ids": ids }),
            )
            .await
            {
                Ok(_) => {
                    toast(ctx, "已彻底删除");
                    select_mode.set(false);
                    picked.set(Vec::new());
                    load(ctx).await;
                }
                Err(e) => fail(ctx, e),
            }
        });
    };
    let restore_all = move |_| {
        if ctx.stats.get_untracked().trashed <= 0 {
            return;
        }
        if !window()
            .confirm_with_message("确定恢复回收站中的全部作品？")
            .unwrap_or(false)
        {
            return;
        }
        spawn_local(async move {
            match api::post_empty::<serde_json::Value>("/api/v1/items/trash/restore").await {
                Ok(_) => {
                    toast(ctx, "已全部恢复");
                    select_mode.set(false);
                    picked.set(Vec::new());
                    load(ctx).await;
                }
                Err(e) => fail(ctx, e),
            }
        });
    };

    // 查重弹窗里的一张缩略图：点卡片选中，点 ▶ 播放/停止该视频。
    let dup_card = move |it: Item| {
        let id = it.id.clone();
        let sid = it.id.clone();
        let badge_id = it.id.clone();
        let play_id = it.id.clone();
        let show_id = it.id.clone();
        let play_src = it.video_name.as_ref().map(|v| format!("/f/{v}"));
        let thumb_src = play_src.clone();
        let img = format!("/f/{}?w=240", it.image_name);
        let thumb_img = img.clone();
        let title = it.display_title();
        view! {
            <div class="card" style="width:170px;"
                class:sel=move || dup_picked.get().contains(&sid)
                on:click=move |_| {
                    let mut cur = dup_picked.get();
                    if let Some(pos) = cur.iter().position(|x| *x == id) {
                        cur.remove(pos);
                    } else {
                        cur.push(id.clone());
                    }
                    dup_picked.set(cur);
                }>
                <div class="thumb">
                    {move || {
                        let playing = dup_playing.get().as_ref().map(|(i, _)| i == &show_id).unwrap_or(false);
                        match (playing, thumb_src.clone()) {
                            (true, Some(src)) => view! {
                                <video src=src autoplay=true muted=true controls=true playsinline=true
                                    style="width:100%;height:100%;object-fit:contain;display:block;"/>
                            }.into_any(),
                            _ => view! { <img src=thumb_img.clone() loading="lazy" alt=""/> }.into_any(),
                        }
                    }}
                    {play_src.map(|src| {
                        let pid = play_id.clone();
                        view! {
                            <button class="badge play" style="border:0;cursor:pointer;"
                                on:click=move |ev: web_sys::MouseEvent| {
                                    ev.stop_propagation();
                                    let same = dup_playing
                                        .get()
                                        .as_ref()
                                        .map(|(i, _)| i == &pid)
                                        .unwrap_or(false);
                                    if same {
                                        dup_playing.set(None);
                                    } else {
                                        dup_playing.set(Some((pid.clone(), src.clone())));
                                    }
                                }>"▶"</button>
                        }
                    })}
                    {move || dup_picked.get().iter().position(|x| x == &badge_id).map(|i| i + 1)
                        .map(|n| view! { <span class="badge selno">{n.to_string()}</span> })}
                </div>
                <div class="meta"><b>{title}</b></div>
            </div>
        }
    };

    let close_duplicates = move || {
        dup_open.set(false);
        dup_picked.set(Vec::new());
        dup_playing.set(None);
    };
    let open_duplicates = move |_| {
        dup_open.set(true);
        dup_loading.set(true);
        dup_exact.set(Vec::new());
        dup_similar.set(Vec::new());
        dup_picked.set(Vec::new());
        dup_playing.set(None);
        spawn_local(async move {
            match api::get::<DuplicatesResp>("/api/v1/items/duplicates").await {
                Ok(r) => {
                    dup_exact.set(r.exact);
                    dup_similar.set(r.similar);
                }
                Err(e) => fail(ctx, e),
            }
            dup_loading.set(false);
        });
    };
    let trash_duplicates = move |_| {
        let ids = dup_picked.get();
        if ids.is_empty() {
            return;
        }
        if !window()
            .confirm_with_message(&format!("把选中的 {} 件移入回收站？", ids.len()))
            .unwrap_or(false)
        {
            return;
        }
        spawn_local(async move {
            match api::post::<_, serde_json::Value>(
                "/api/v1/items/batch/trash",
                &serde_json::json!({ "ids": ids }),
            )
            .await
            {
                Ok(_) => {
                    toast(ctx, "已移入回收站");
                    dup_open.set(false);
                    dup_picked.set(Vec::new());
                    dup_playing.set(None);
                    load(ctx).await;
                }
                Err(e) => fail(ctx, e),
            }
        });
    };

    // 预先取出，避免闭包移动后无法再借用
    let is_admin = user.is_admin();
    let uname = user.name().to_string();
    let ava = uname.chars().next().unwrap_or('U').to_uppercase().to_string();

    // 深链：/?panel=sys | /?panel=users 直接打开对应面板（便于分享定位与自测）
    {
        let q = window().location().search().unwrap_or_default();
        if user.is_admin() {
            if q.contains("panel=sys") {
                ctx.nav.set(Nav::System);
            } else if q.contains("panel=users") {
                ctx.nav.set(Nav::Users);
            } else if q.contains("panel=families") {
                ctx.nav.set(Nav::Families);
            } else if q.contains("panel=queue") {
                ctx.nav.set(Nav::Queue);
            }
        }
    }

    let go_album = move |_| {
        sheet_mode.set(false);
        select_mode.set(false);
        suppress_click.set(false);
        dialog.set(None);
        picked.set(Vec::new());
        if ctx.sort_key.get_untracked() == "deleted" {
            ctx.sort_key.set("taken".into());
            ctx.sort_desc.set(true);
        }
        ctx.nav.set(Nav::Album);
        ctx.tab.set(Tab::Album);
        ctx.page.set(1);
        spawn_local(async move { load(ctx).await });
    };
    let go_trash = move |_| {
        // 回收站不支持多选拼版，离开相册时清掉选择态
        sheet_mode.set(false);
        select_mode.set(false);
        suppress_click.set(false);
        dialog.set(None);
        picked.set(Vec::new());
        // 回收站默认按删除时间新→旧
        ctx.sort_key.set("deleted".into());
        ctx.sort_desc.set(true);
        ctx.nav.set(Nav::Trash);
        ctx.tab.set(Tab::Trash);
        ctx.q.set(String::new());
        ctx.page.set(1);
        spawn_local(async move { load(ctx).await });
    };
    let empty_trash = move |_| {
        if ctx.stats.get().trashed <= 0 {
            return;
        }
        let msg = if is_admin {
            "确定清空回收站？将永久删除你自己在回收站中的作品及文件，无法恢复（成员回收站不受影响）。"
        } else {
            "确定清空回收站？其中的作品将被永久删除，无法恢复。"
        };
        let ok = window().confirm_with_message(msg).unwrap_or(false);
        if !ok {
            return;
        }
        spawn_local(async move {
            match api::post_empty::<serde_json::Value>("/api/v1/items/trash/empty").await {
                Ok(v) => {
                    let n = v.get("removed").and_then(|x| x.as_i64()).unwrap_or(0);
                    ctx.page.set(1);
                    load(ctx).await;
                    toast(ctx, format!("已清空回收站（{n} 件）"));
                }
                Err(e) => fail(ctx, e),
            }
        });
    };

    view! {
        <div class="shell">
        <aside class="sidebar">
            <div class="brand">
                <div class="logo"><img src="/next/logo.png" alt="AR Portrait"/></div>
                <div class="brand-text"><b>"AR Portrait"</b><span>"AR PORTRAIT PLATFORM"</span></div>
            </div>

            <nav class="nav">
                <div class="grp">"工作台"</div>
                <button class="nav-item" class:on=move || ctx.nav.get() == Nav::Album on:click=go_album>
                    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 15l5-4 4 3 3-2 6 5"/></svg>
                    <span>"相册"</span>
                    <em class="pill">{move || ctx.stats.get().total}</em>
                </button>
                <button class="nav-item" class:on=move || ctx.nav.get() == Nav::Trash on:click=go_trash>
                    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M4 7h16M9 7V5h6v2M6 7l1 13h10l1-13"/></svg>
                    <span>"回收站"</span>
                    <em class="pill">{move || ctx.stats.get().trashed}</em>
                </button>
                <button class="nav-item" class:on=move || ctx.nav.get() == Nav::Families on:click=move |_| ctx.nav.set(Nav::Families)>
                    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M4 10.5L12 4l8 6.5"/><path d="M6 10v9h12v-9"/><path d="M10 19v-5h4v5"/></svg>
                    <span>"家庭相册"</span>
                </button>
                <div class="grp">"输出"</div>
                <button class="nav-item" class:on=move || ctx.nav.get() == Nav::Queue on:click=move |_| ctx.nav.set(Nav::Queue)>
                    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M7 8V4h10v4"/><rect x="4" y="8" width="16" height="8" rx="2"/><path d="M7 16h10v4H7z"/></svg>
                    <span>"打印队列"</span>
                </button>

                <div class="grp">"账号"</div>
                <button class="nav-item" class:on=move || ctx.nav.get() == Nav::Users on:click=move |_| ctx.nav.set(Nav::Users)>
                    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="9" cy="8" r="3.2"/><path d="M3 20c0-3 2.7-5 6-5s6 2 6 5"/><path d="M16 5.5a3 3 0 010 5.6M17 20c0-2 .6-3.4-1-4.6"/></svg>
                    <span>"用户"</span>
                </button>
                <Show when=move || is_admin>
                    <div class="grp">"系统"</div>
                    <button class="nav-item" class:on=move || ctx.nav.get() == Nav::System on:click=move |_| ctx.nav.set(Nav::System)>
                        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="12" cy="12" r="3"/><path d="M12 3v2.5M12 18.5V21M3 12h2.5M18.5 12H21M5.6 5.6l1.8 1.8M16.6 16.6l1.8 1.8M18.4 5.6l-1.8 1.8M7.4 16.6l-1.8 1.8"/></svg>
                        <span>"系统"</span>
                    </button>
                </Show>
            </nav>

            <div class="sidefoot">
                {move || ctx.storage.get().map(|st| view! {
                    <div class="storage">
                        <div class="row"><span>"存储用量"</span><b>{fmt_size(st.total_bytes)}</b></div>
                        <div class="bar"><i style=format!("width:{}%", st.percent().clamp(2.0, 100.0))></i></div>
                        <div class="row muted"><span>"媒体 " {fmt_size(st.media.bytes)}</span><span>"缓存 " {fmt_size(st.derived.bytes)}</span></div>
                    </div>
                })}
                <div class="user">
                    <div class="ava">{ava.clone()}</div>
                    <div class="user-text"><b>{uname.clone()}</b><span>{if is_admin { "管理员" } else { "成员" }}</span></div>
                    <button class="btn ghost" on:click=logout>"退出"</button>
                </div>
            </div>
        </aside>

        <div class="shellbody">
        <header class="topbar">
            <div class="crumb">"工作台 / " <b>{move || match ctx.nav.get() {
                Nav::Album => "相册",
                Nav::Trash => "回收站",
                Nav::Queue => "打印队列",
                Nav::Users => "用户",
                Nav::Families => "家庭相册",
                Nav::System => "系统",
            }}</b></div>
            <div class="spacer"></div>
            <ScanButton ctx=ctx/>
        </header>

        <Show when=move || upload_open.get()>
            <div class="overlay" on:click=move |_| upload_open.set(false)>
                <div class="panel" on:click=|ev: web_sys::MouseEvent| ev.stop_propagation()>
                    <div class="panel-head">
                        <b>"上传作品"</b>
                        <button class="btn ghost" on:click=move |_| upload_open.set(false)>"关闭"</button>
                    </div>
                    <div class="panel-body">
                        <p class="muted small">
                            "一张或多张照片各自成一个作品；也可以 1 张照片 + 1 段视频（视频是叠加素材）。"
                            "多段视频、或「多张照片 + 1 段视频」的组合请分批上传。"
                        </p>
                        <p class="muted small">
                            "安卓动态照片 / HEIC 里内嵌的 MP4 会自动拆成「照片 + 视频」；"
                            "iPhone 实况照片的视频是独立 MOV，并不在 HEIC 里，请在「选择视频」中一并选中。"
                        </p>
                        <div class="row" style="gap:8px; flex-wrap:wrap; margin:10px 0;">
                            <button class="btn primary" on:click=move |_| {
                                if let Some(el) = photo_ref.get() { el.click(); }
                            }>
                                {move || {
                                    let n = up_photos.get().len();
                                    if n == 0 { "选择照片（必选，可多选）".to_string() }
                                    else { format!("已选照片 {n} 张") }
                                }}
                            </button>
                            <button class="btn" on:click=move |_| {
                                if let Some(el) = video_ref.get() { el.click(); }
                            }>
                                {move || {
                                    let n = up_videos.get().len();
                                    if n == 0 { "选择视频（可选）".to_string() }
                                    else { format!("已选视频 {n} 段") }
                                }}
                            </button>
                        </div>
                        <input node_ref=photo_ref type="file" multiple=true
                            accept="image/jpeg,image/png,image/webp,image/heic,image/heif,.heic,.heif"
                            style="display:none" on:change=on_photos/>
                        <input node_ref=video_ref type="file" multiple=true
                            accept="video/mp4,video/quicktime,.mp4,.mov"
                            style="display:none" on:change=on_videos/>
                        <p class="muted small">
                            "HEIC/HEIF 会在服务端自动转成 JPEG；带 Motion Photo 的动态照片会同时抽出视频。"
                        </p>
                        <div class="row" style="gap:8px; margin-top:12px;">
                            <button class="btn primary" on:click=start_upload
                                disabled=move || up_photos.get().is_empty()>"开始上传"</button>
                            <button class="btn ghost" on:click=move |_| {
                                up_photos.set(Vec::new());
                                up_videos.set(Vec::new());
                            }>"清空"</button>
                        </div>
                    </div>
                </div>
            </div>
        </Show>

        <Show when=move || dup_open.get()>
            <div class="overlay" on:click=move |_| close_duplicates()>
                <div class="panel wide" on:click=|ev: web_sys::MouseEvent| ev.stop_propagation()>
                    <div class="panel-head">
                        <b>"照片查重"</b>
                        <button class="btn ghost" on:click=move |_| close_duplicates()>"×"</button>
                    </div>
                    <div class="panel-body" style="max-height:76vh; overflow:auto;">
                        {move || dup_loading.get().then(|| view! {
                            <div class="empty">"正在检索本人相册…"</div>
                        })}
                        <Show when=move || !dup_loading.get()>
                            <div class="sub-title">"完全一致"</div>
                            <div style="margin:8px 0 24px;min-height:64px;">
                                {move || {
                                    let groups = dup_exact.get();
                                    if groups.is_empty() {
                                        view! { <div class="muted small" style="padding:10px 0;">"无"</div> }.into_any()
                                    } else {
                                        groups.into_iter().map(|g| {
                                            let n = g.len();
                                            view! {
                                                <div style="margin-bottom:12px;">
                                                    <div class="muted small">{format!("{n} 张完全一致")}</div>
                                                    <div style="display:flex; flex-wrap:wrap; gap:10px; margin-top:6px;">
                                                        {g.into_iter().map(|it| dup_card(it)).collect_view()}
                                                    </div>
                                                </div>
                                            }
                                        }).collect_view().into_any()
                                    }
                                }}
                            </div>
                            <div class="sub-title">"相似照片"</div>
                            <div style="margin:8px 0 24px;min-height:64px;">
                                {move || {
                                    let groups = dup_similar.get();
                                    if groups.is_empty() {
                                        view! { <div class="muted small" style="padding:10px 0;">"无"</div> }.into_any()
                                    } else {
                                        groups.into_iter().map(|g| {
                                            let n = g.len();
                                            view! {
                                                <div style="margin-bottom:12px;">
                                                    <div class="muted small">{format!("{n} 张相似")}</div>
                                                    <div style="display:flex; flex-wrap:wrap; gap:10px; margin-top:6px;">
                                                        {g.into_iter().map(|it| dup_card(it)).collect_view()}
                                                    </div>
                                                </div>
                                            }
                                        }).collect_view().into_any()
                                    }
                                }}
                            </div>
                        </Show>
                    </div>
                    <div class="panel-head" style="justify-content:flex-end; gap:8px;">
                        <span class="muted small">{move || format!("已选 {} 件", dup_picked.get().len())}</span>
                        <button class="btn" on:click=move |_| close_duplicates()>"取消"</button>
                        <button class="btn danger" disabled=move || dup_picked.get().is_empty()
                            on:click=trash_duplicates>"移至回收站"</button>
                    </div>
                </div>
            </div>
        </Show>

        <main class="main">
            <div class="grid-area" class:hidden=move || !ctx.nav.get().is_browser()>
            // 统计与操作合并为一行：左侧数量，右侧动作；窄屏自动换行
            <div class="statbar">
                <div class="statbar-left">
                    // 长按进入的普通多选：相册可打印/删除，回收站可恢复/彻底删除
                    <Show when=move || select_mode.get() && !sheet_mode.get()>
                        <span style="display:contents">
                        <span class="muted small">{move || format!("已选 {} 件", picked.get().len())}</span>
                        <button class="btn ghost" on:click=move |_| exit_select()>"取消"</button>
                        <Show when=move || ctx.nav.get() == Nav::Album>
                            <button class="btn primary" disabled=move || picked.get().is_empty()
                                on:click=print_selected>"申请打印"</button>
                            <button class="btn danger" disabled=move || picked.get().is_empty()
                                on:click=delete_selected>"删除"</button>
                        </Show>
                        <Show when=move || ctx.nav.get() == Nav::Trash>
                            <button class="btn" disabled=move || picked.get().is_empty()
                                on:click=restore_selected>"恢复"</button>
                            <button class="btn danger" disabled=move || picked.get().is_empty()
                                on:click=purge_selected>"彻底删除"</button>
                        </Show>
                        </span>
                    </Show>
                    // 拼版打印 / 证件照打印放在最左边；进入选择模式后隐藏这两个入口
                    <Show when=move || ctx.nav.get() == Nav::Album && !select_mode.get()>
                        <Show when=move || !sheet_mode.get()
                            fallback=move || view! {
                                <span class="muted small">
                                    {move || format!(
                                        "已选 {} / 9 · {}",
                                        picked.get().len(),
                                        if sheet_kind.get() == "idphoto" { "证件照" } else { "拼版" },
                                    )}
                                </span>
                                <button class="btn ghost" on:click=move |_| picked.set(Vec::new())>"清空"</button>
                                <button class="btn" on:click=move |_| { sheet_mode.set(false); picked.set(Vec::new()); }>"退出"</button>
                                <button class="btn primary" disabled=move || picked.get().is_empty()
                                    on:click=move |_| open_sheet()>"预览"</button>
                            }>
                            <button class="btn" title="把 1~9 张作品按网格拼到一张相纸上打印，省纸"
                                on:click=move |_| enter_sheet("sheet")>"拼版打印"</button>
                            <button class="btn" title="证件照排版：固定 4×6，1 寸 / 2 寸 / 混合，可多选并平均分配张数"
                                on:click=move |_| enter_sheet("idphoto")>"证件照打印"</button>
                            <button class="btn" title="在本人相册中查找完全一致和相似的照片"
                                on:click=open_duplicates>"查重"</button>
                            <button class="btn" title="查看、复制或删除已生成的分享链接"
                                on:click=move |_| share_mgmt.set(true)>"分享链接管理"</button>
                            <Show when=move || ctx.user.get().map(|u| u.is_admin()).unwrap_or(false)>
                                <button class="btn" title="查看和管理成员上传的照片，不计入管理员作品"
                                    on:click=move |_| member_mgmt.set(true)>"成员照片管理"</button>
                            </Show>
                            <div class="sort-wrap">
                                <button class="btn sort-trigger" title="排序方式"
                                    on:click=move |_| sort_open.update(|v| *v = !*v)>
                                    <span>{move || {
                                        let name = match ctx.sort_key.get().as_str() {
                                            "added" => "添加时间",
                                            "deleted" => "删除时间",
                                            _ => "拍摄时间",
                                        };
                                        format!("{} {}", name, if ctx.sort_desc.get() { "↓" } else { "↑" })
                                    }}</span>
                                    <span class="sort-caret">"▾"</span>
                                </button>
                                <Show when=move || sort_open.get()>
                                    <div class="sort-backdrop" on:click=move |_| sort_open.set(false)></div>
                                    <div class="sort-pop">
                                        <div class="sort-head">"排序方式"</div>
                                        <button class="sort-row" class:active=move || ctx.sort_key.get() == "taken"
                                            on:click=move |_| set_sort("taken", if ctx.sort_key.get() == "taken" { !ctx.sort_desc.get() } else { true })>
                                            <span class="sort-label">"拍摄时间"</span>
                                            {move || (ctx.sort_key.get() == "taken").then(|| view! {
                                                <span class="sort-dir">{if ctx.sort_desc.get() { "↓" } else { "↑" }}</span>
                                            })}
                                        </button>
                                        <button class="sort-row" class:active=move || ctx.sort_key.get() == "added"
                                            on:click=move |_| set_sort("added", if ctx.sort_key.get() == "added" { !ctx.sort_desc.get() } else { true })>
                                            <span class="sort-label">"添加时间"</span>
                                            {move || (ctx.sort_key.get() == "added").then(|| view! {
                                                <span class="sort-dir">{if ctx.sort_desc.get() { "↓" } else { "↑" }}</span>
                                            })}
                                        </button>
                                        <Show when=move || ctx.nav.get() == Nav::Trash>
                                            <button class="sort-row" class:active=move || ctx.sort_key.get() == "deleted"
                                                on:click=move |_| set_sort("deleted", if ctx.sort_key.get() == "deleted" { !ctx.sort_desc.get() } else { true })>
                                                <span class="sort-label">"删除时间"</span>
                                                {move || (ctx.sort_key.get() == "deleted").then(|| view! {
                                                    <span class="sort-dir">{if ctx.sort_desc.get() { "↓" } else { "↑" }}</span>
                                                })}
                                            </button>
                                        </Show>
                                    </div>
                                </Show>
                            </div>
                        </Show>
                    </Show>
                    <Show when=move || ctx.nav.get() == Nav::Trash>
                        <div class="stats">
                            <span>{format!("回收站 {} 件", ctx.stats.get().trashed)}</span>
                            <span>{format!("占用 {}", fmt_size(ctx.stats.get().trashed_bytes))}</span>
                        </div>
                    </Show>
                </div>
                <div class="statbar-actions">
                    // 搜索 / 上传贴最右边；进入拼版或证件照模式时只保留模式操作
                    <Show when=move || ctx.nav.get() == Nav::Album && !sheet_mode.get() && !select_mode.get()>
                        <input class="search" type="search" placeholder="搜索标题 / 备注"
                            prop:value=move || ctx.q.get() on:input=search/>
                        <button class="btn primary" on:click=open_upload disabled=move || ctx.busy.get()>
                            {move || if ctx.busy.get() { "上传中…" } else { "上传作品" }}
                        </button>
                    </Show>
                    <Show when=move || ctx.nav.get() == Nav::Trash && !select_mode.get()>
                        <button class="btn" disabled=move || ctx.stats.get().trashed == 0
                            on:click=restore_all>"全部恢复"</button>
                        <button class="btn danger" disabled=move || ctx.stats.get().trashed == 0
                            on:click=empty_trash>"清空回收站"</button>
                    </Show>
                </div>
            </div>

            <div class="grid">
                {move || ctx.items.get().into_iter().map(|it| {
                    let card_id = it.id.clone();
                    let sel_id = it.id.clone();
                    let sel_no = it.id.clone();
                    let press_id = it.id.clone();
                    let press_timer: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
                    let timer_down = press_timer.clone();
                    let timer_up = press_timer.clone();
                    let timer_cancel = press_timer.clone();
                    let timer_leave = press_timer.clone();
                    let img = format!("/f/{}?w=480", it.image_name);
                    let video = it.video_name.is_some();
                    let ready = it.is_ready();
                    view! {
                        <div class="card"
                            class:sel=move || picked.get().contains(&sel_id)
                            on:contextmenu=|ev: web_sys::MouseEvent| ev.prevent_default()
                            on:pointerdown=move |ev: web_sys::PointerEvent| {
                                if ev.button() != 0 { return; }
                                if sheet_mode.get_untracked() || select_mode.get_untracked() { return; }
                                let id = press_id.clone();
                                let cb = Closure::once_into_js(move || {
                                    suppress_click.set(true);
                                    select_mode.set(true);
                                    picked.set(vec![id]);
                                });
                                if let Some(w) = web_sys::window() {
                                    if let Ok(h) = w.set_timeout_with_callback_and_timeout_and_arguments_0(
                                        cb.unchecked_ref(), 450
                                    ) {
                                        timer_down.set(Some(h));
                                    }
                                }
                            }
                            on:pointerup=move |_| {
                                if let Some(h) = timer_up.take() {
                                    if let Some(w) = web_sys::window() { w.clear_timeout_with_handle(h); }
                                }
                            }
                            on:pointercancel=move |_| {
                                if let Some(h) = timer_cancel.take() {
                                    if let Some(w) = web_sys::window() { w.clear_timeout_with_handle(h); }
                                }
                            }
                            on:pointerleave=move |_| {
                                if let Some(h) = timer_leave.take() {
                                    if let Some(w) = web_sys::window() { w.clear_timeout_with_handle(h); }
                                }
                            }
                            on:click=move |_| {
                            if suppress_click.get() {
                                suppress_click.set(false);
                                return;
                            }
                            let id = card_id.clone();
                            if sheet_mode.get() {
                                let limit = if sheet_kind.get_untracked() == "idphoto" {
                                    dialog
                                        .get_untracked()
                                        .map(|d| idphoto_max_photos(&d.id_size))
                                        .unwrap_or(12)
                                } else {
                                    9
                                };
                                let mut cur = picked.get();
                                if let Some(pos) = cur.iter().position(|x| *x == id) {
                                    cur.remove(pos);
                                } else if cur.len() < limit {
                                    cur.push(id);
                                } else {
                                    toast(ctx, &format!("最多选择 {limit} 件"));
                                }
                                picked.set(cur);
                                return;
                            }
                            if select_mode.get() {
                                let mut cur = picked.get();
                                if let Some(pos) = cur.iter().position(|x| *x == id) {
                                    cur.remove(pos);
                                } else {
                                    cur.push(id);
                                }
                                if cur.is_empty() { select_mode.set(false); }
                                picked.set(cur);
                                return;
                            }
                            spawn_local(async move {
                                match api::get::<Item>(&format!("/api/v1/items/{id}")).await {
                                    Ok(d) => ctx.detail.set(Some(d)),
                                    Err(e) => fail(ctx, e),
                                }
                            });
                        }>
                            <div class="thumb">
                                <img src=img loading="lazy" alt=""/>
                                {video.then(|| view! { <span class="badge play">"▶"</span> })}
                                {(!ready).then(|| view! { <span class="badge">"处理中"</span> })}
                                {move || picked.get().iter().position(|x| x == &sel_no).map(|i| i + 1)
                                    .map(|n| view! { <span class="badge selno">{n.to_string()}</span> })}
                            </div>
                            <div class="meta">
                                <b>{it.display_title()}</b>
                                <small>{fmt_date(&it.created_at)}</small>
                            </div>
                        </div>
                    }
                }).collect_view()}
                {move || (ctx.items.get().is_empty()).then(|| view! {
                    <div class="empty">
                        {if ctx.nav.get() == Nav::Trash {
                            "回收站是空的".to_string()
                        } else {
                            "这里还空着，点上方「上传作品」加入第一张照片".to_string()
                        }}
                    </div>
                })}
            </div>
            // 分页：左侧上一页 / 共 N 件 / 页码 / 下一页，右侧每页数量
            <Show when=move || { ctx.total.get() > 0 }>
                <div class="pager">
                    <div class="pager-left">
                        <button class="btn" disabled=move || ctx.page.get() <= 1
                            on:click=move |_| {
                                if ctx.page.get() > 1 {
                                    ctx.page.update(|p| *p -= 1);
                                    spawn_local(async move { load(ctx).await });
                                }
                            }>"上一页"</button>
                        <span class="pager-total muted small">
                            {move || format!("共 {} 件", ctx.total.get())}
                        </span>
                        <span class="pager-label muted small">
                            {move || format!(
                                "第 {} 页 / 共 {} 页",
                                ctx.page.get(),
                                page_count(ctx.total.get(), ctx.page_size.get())
                            )}
                        </span>
                        <button class="btn"
                            disabled=move || { ctx.page.get() * ctx.page_size.get() >= ctx.total.get() }
                            on:click=move |_| {
                                if ctx.page.get() * ctx.page_size.get() < ctx.total.get() {
                                    ctx.page.update(|p| *p += 1);
                                    spawn_local(async move { load(ctx).await });
                                }
                            }>"下一页"</button>
                    </div>
                    <label class="pager-size muted small">
                        "每页"
                        <select class="select" prop:value=move || ctx.page_size.get().to_string()
                            on:change=move |ev| {
                                let v = event_target_value(&ev).parse::<i64>().unwrap_or(50);
                                if ctx.page_size.get() != v {
                                    ctx.page_size.set(v);
                                    ctx.page.set(1);
                                    spawn_local(async move { load(ctx).await });
                                }
                            }>
                            <option value="50">"50"</option>
                            <option value="100">"100"</option>
                            <option value="200">"200"</option>
                        </select>
                        "张"
                    </label>
                </div>
            </Show>
            </div>
            <Show when=move || ctx.nav.get() == Nav::Queue>
                <div class="page-area"><pages::PrintQueuePage ctx=ctx/></div>
            </Show>
            <Show when=move || ctx.nav.get() == Nav::Users>
                <div class="page-area"><pages::UsersPage ctx=ctx/></div>
            </Show>
            <Show when=move || ctx.nav.get() == Nav::Families>
                <div class="page-area"><pages::FamiliesPage ctx=ctx/></div>
            </Show>
            <Show when=move || ctx.nav.get() == Nav::System>
                <div class="page-area"><pages::SystemPage ctx=ctx/></div>
            </Show>
        </main>
        </div>

        <Detail ctx=ctx dialog=dialog/>
        <ShareBox ctx=ctx/>
        <Show when=move || share_mgmt.get()>
            <ShareManage ctx=ctx open=share_mgmt/>
        </Show>
        <Show when=move || member_mgmt.get()>
            <MemberPhotosManage ctx=ctx open=member_mgmt dialog=dialog/>
        </Show>
        <Show when=move || ctx.scan_open.get()>
            <ScanOverlay ctx=ctx/>
        </Show>

        <PrintDialog ctx=ctx draft=dialog on_saved=Callback::new(move |_| {
            sheet_mode.set(false);
            picked.set(Vec::new());
            ctx.nav.set(Nav::Queue);
        })/>
        </div>
    }
}

/* ---------------- 打印预览 / 编辑弹窗（单张 / 拼版 / 证件照共用） ---------------- */

fn quality_label(v: &str) -> &'static str {
    match v {
        "draft" => "草稿",
        "high" => "高",
        _ => "标准",
    }
}

fn color_label(v: &str) -> &'static str {
    match v {
        "monochrome" => "黑白",
        _ => "彩色",
    }
}

/// 双指捏合的两根触点距离；不足两指时返回 0。
fn pinch_distance(points: &[(i32, f64, f64)]) -> f64 {
    if points.len() < 2 {
        return 0.0;
    }
    let dx = points[1].1 - points[0].1;
    let dy = points[1].2 - points[0].2;
    (dx * dx + dy * dy).sqrt()
}

#[component]
pub fn PrintDialog(ctx: Ctx, draft: RwSignal<Option<PrintDraft>>, on_saved: Callback<()>) -> impl IntoView {
    let printers = RwSignal::new(Vec::<Printer>::new());
    let busy = RwSignal::new(false);
    let err = RwSignal::new(String::new());
    let layout = RwSignal::new(LayoutResp::default());
    let layout_err = RwSignal::new(String::new());
    let layout_sig = RwSignal::new(String::new());
    let active = RwSignal::new(0usize);
    let dragging = RwSignal::new(false);
    let drag_source = RwSignal::new(0usize);
    let drag_rot = RwSignal::new(0i64);
    let drag_start = RwSignal::new((0.0f64, 0.0f64, 0.0f64, 0.0f64));
    // 手机双指缩放：记录按下的触点，以及捏合起点（距离/基准缩放/目标照片）。
    // 指针事件在 .sheet-preview 上统一收口；单指仍走原来的拖动逻辑。
    let pointers = RwSignal::new(Vec::<(i32, f64, f64)>::new());
    let pinch = RwSignal::new(None::<(f64, f64, usize)>);
    let pinch_target = RwSignal::new(0usize);
    // 拖动期间的本地实时值：不写 draft，避免整棵树重渲染导致拖拽中断
    let live = RwSignal::new(None::<(usize, PhotoTransform)>);

    spawn_local(async move {
        if let Ok(r) = api::get::<PrintersResp>("/api/v1/printers").await {
            printers.set(r.printers);
        }
    });
    let border_fonts = RwSignal::new(Vec::<BorderFont>::new());
    // 字体清单由服务端按实际存在的文件下发；本地/自定义镜像缺字体时不再让用户白选。
    spawn_local(async move {
        let Ok(fonts) = api::get::<Vec<BorderFont>>("/api/v1/print-jobs/border-fonts").await else {
            return;
        };
        let ids: Vec<String> = fonts.iter().map(|f| f.id.clone()).collect();
        let first = ids.first().cloned().unwrap_or_default();
        border_fonts.set(fonts);
        draft.update(|d| {
            if let Some(d) = d {
                if !ids.iter().any(|id| id == &d.border_font) {
                    d.border_font = first;
                }
            }
        });
    });

    // 字体清单晚于草稿加载时，也把无效的默认字体收敛到第一项。
    Effect::new(move |_| {
        let Some(d) = draft.get() else {
            return;
        };
        let fonts = border_fonts.get();
        if fonts.is_empty() {
            // 服务端没有可用字体时不允许开启自定义边框，避免提交后 400。
            if d.border_custom {
                draft.update(|d| {
                    if let Some(d) = d {
                        d.border_custom = false;
                    }
                });
            }
            return;
        }
        if !fonts.iter().any(|f| f.id == d.border_font) {
            let first = fonts[0].id.clone();
            draft.update(|d| {
                if let Some(d) = d {
                    d.border_font = first;
                }
            });
        }
    });

    // 打印机能力：从 CUPS PPD 读无边距/质量/颜色/纸张类型，不在前端写死。
    let caps = RwSignal::new(PrinterCaps::default());
    let caps_sig = RwSignal::new(String::new());
    let caps_err = RwSignal::new(String::new());
    // 字号输入框的本地文本：允许暂时为空或 1~5，失焦/change 时再夹到 6~72。
    let border_size_text = RwSignal::new(String::from("12"));
    let border_size_init = RwSignal::new(false);
    // 份数/边框文字同理：输入期间只写本地信号，不写 draft（写 draft 会重渲染整棵弹窗，
    // 输入框被替换后每敲一个字符就失焦）。change/blur 或提交时再回写。
    let copies_text = RwSignal::new(String::from("1"));
    let copies_init = RwSignal::new(false);
    let border_text_text = RwSignal::new(String::new());
    let border_text_init = RwSignal::new(false);
    Effect::new(move |_| {
        let Some(d) = draft.get() else {
            caps_sig.set(String::new());
            caps.set(PrinterCaps::default());
            return;
        };
        let pid = d
            .printer_id
            .clone()
            .or_else(|| printers.get().iter().find(|p| p.is_default).map(|p| p.id.clone()))
            .or_else(|| printers.get().first().map(|p| p.id.clone()));
        let Some(pid) = pid else {
            caps_sig.set(String::new());
            caps.set(PrinterCaps::default());
            return;
        };
        if caps_sig.get() == pid {
            return;
        }
        caps_sig.set(pid.clone());
        caps.set(PrinterCaps::default());
        caps_err.set(String::new());
        spawn_local(async move {
            match api::get::<PrinterCaps>(&format!("/api/v1/printers/{pid}/capabilities")).await {
                Ok(c) => {
                    // 当前任务里的值不在本机支持列表时，先落到第一个支持项。
                    draft.update(|d| {
                        if let Some(d) = d {
                            if !c.quality.iter().any(|v| v == &d.quality) {
                                if let Some(v) = c.quality.first() {
                                    d.quality = v.clone();
                                }
                            }
                            if !c.color_modes.iter().any(|v| v == &d.color_mode) {
                                if let Some(v) = c.color_modes.first() {
                                    d.color_mode = v.clone();
                                }
                            }
                            if !c.media_types.iter().any(|v| &v.value == &d.media_type) {
                                if let Some(v) = c.media_types.first() {
                                    d.media_type = v.value.clone();
                                }
                            }
                        }
                    });
                    caps.set(c);
                }
                Err(e) => caps_err.set(e.to_string()),
            }
        });
    });

    Effect::new(move |_| {
        let Some(d) = draft.get() else {
            border_size_init.set(false);
            return;
        };
        if d.border_custom && !border_size_init.get() {
            border_size_text.set(d.border_size.to_string());
            border_size_init.set(true);
        } else if !d.border_custom {
            border_size_init.set(false);
        }
    });

    Effect::new(move |_| {
        let Some(d) = draft.get() else {
            copies_init.set(false);
            border_text_init.set(false);
            return;
        };
        if !copies_init.get() {
            copies_text.set(d.copies.to_string());
            copies_init.set(true);
        }
        if d.mode == "photo" && d.border_custom {
            if !border_text_init.get() {
                border_text_text.set(d.border_text.clone());
                border_text_init.set(true);
            }
        } else {
            border_text_init.set(false);
        }
    });

    let active_idx = move || {
        let n = draft.get().map(|d| d.items.len()).unwrap_or(0);
        active.get().min(n.saturating_sub(1))
    };
    let too_many = move || {
        draft
            .get()
            .map(|d| d.mode == "idphoto" && d.items.len() > idphoto_max_photos(&d.id_size))
            .unwrap_or(false)
    };
    // 版式元数据：按槽位在 DOM 里渲染，滚轮/拖动即时跟手，不用等服务端出图
    Effect::new(move |_| {
        let Some(d) = draft.get() else {
            if !layout_sig.get().is_empty() {
                layout_sig.set(String::new());
                layout.set(LayoutResp::default());
            }
            return;
        };
        let ids = d
            .items
            .iter()
            .map(|i| i.id.clone())
            .collect::<Vec<_>>()
            .join(",");
        let sig = format!(
            "{}|{}|{}|{}|{}|{}|{}",
            d.mode,
            ids,
            d.paper,
            d.id_size,
            d.margin_mm,
            d.border_custom,
            d.border_size
        );
        if layout_sig.get() == sig {
            return;
        }
        layout_sig.set(sig.clone());
        layout.set(LayoutResp::default());
        let url = format!(
            "/api/v1/print-jobs/layout?mode={}&items={}&paper={}&size={}&marginMm={}&borderCustom={}&borderText={}&borderFont={}&borderSize={}",
            d.mode,
            ids,
            d.paper,
            d.id_size,
            d.margin_mm,
            d.border_custom,
            enc(&d.border_text),
            enc(&d.border_font),
            d.border_size
        );
        let want_sig = sig.clone();
        spawn_local(async move {
            match api::get::<LayoutResp>(&url).await {
                Ok(r) => {
                    // 旧布局请求不能覆盖新签名（切纸张/旋转时后发先至）。
                    if layout_sig.get() == want_sig {
                        layout.set(r);
                        layout_err.set(String::new());
                    }
                }
                Err(e) => {
                    if layout_sig.get() == want_sig {
                        layout_err.set(e.to_string());
                        layout.set(LayoutResp::default());
                    }
                }
            }
        });
    });

    let on_move = move |ev: web_sys::PointerEvent| {
        let id = ev.pointer_id();
        let mut pts = pointers.get_untracked();
        if let Some(p) = pts.iter_mut().find(|p| p.0 == id) {
            p.1 = ev.client_x() as f64;
            p.2 = ev.client_y() as f64;
        }

        // 双指捏合：直接改当前照片的 scale（0.5~2.5，与服务端和滑杆一致）。
        if let Some((d0, s0, img)) = pinch.get() {
            if pts.len() >= 2 {
                let d1 = pinch_distance(&pts);
                if d0 > 1.0 && d1 > 1.0 {
                    let mut t = draft
                        .get()
                        .and_then(|d| d.transforms.get(img).cloned())
                        .unwrap_or_default();
                    t.scale = (s0 * (d1 / d0)).clamp(0.5, 2.5);
                    // 与滚轮一样只写本地实时值，松手时 commit_live() 一次性回写。
                    live.set(Some((img, t)));
                }
                pointers.set(pts);
                ev.prevent_default();
                return;
            }
        }

        if !dragging.get() {
            pointers.set(pts);
            return;
        }
        let (sx, sy, bx, by) = drag_start.get();
        let dx = (ev.client_x() as f64 - sx) / 320.0 * 2.0;
        let dy = (ev.client_y() as f64 - sy) / 320.0 * 2.0;
        let i = drag_source.get();
        // 照片旋转后，屏幕方向和照片自身坐标轴不再一致：
        // 90° 时屏幕横向对应旋转后的纵向，必须交换/取反，否则左右拖不动、上下变左右。
        let (mx, my) = match drag_rot.get() {
            90 => (-dy, dx),
            180 => (dx, dy),
            270 => (dy, -dx),
            _ => (-dx, -dy),
        };
        live.set(Some((
            i,
            PhotoTransform {
                x: (bx + mx).clamp(-1.0, 1.0),
                y: (by + my).clamp(-1.0, 1.0),
                ..draft
                    .get()
                    .and_then(|d| d.transforms.get(i).cloned())
                    .unwrap_or_default()
            },
        )));
        pointers.set(pts);
    };
    // 第二根手指按下时进入捏合；单指仍由槽位的 pointerdown 进入拖动。
    let on_pinch_down = move |ev: web_sys::PointerEvent| {
        // 鼠标走原有的拖拽 / 滚轮，只有触摸指针参与双指缩放。
        if ev.pointer_type() != "touch" {
            return;
        }
        let id = ev.pointer_id();
        let mut pts = pointers.get_untracked();
        if let Some(p) = pts.iter_mut().find(|p| p.0 == id) {
            p.1 = ev.client_x() as f64;
            p.2 = ev.client_y() as f64;
        } else {
            pts.push((id, ev.client_x() as f64, ev.client_y() as f64));
        }
        if pts.len() == 1 {
            // 槽位的 pointerdown 已经把 active 切到手指下的照片，先记住它。
            pinch_target.set(active.get());
        }
        if pts.len() >= 2 {
            // 第二根手指可能落在另一张照片上，切回第一根手指的目标，避免缩放错图。
            active.set(pinch_target.get());
            let img = active_idx();
            let scale = draft
                .get()
                .and_then(|d| d.transforms.get(img).map(|t| t.scale))
                .unwrap_or(1.0);
            let d0 = pinch_distance(&pts);
            if d0 > 1.0 {
                pinch.set(Some((d0, scale, img)));
            }
            dragging.set(false);
            ev.prevent_default();
        }
        pointers.set(pts);
    };
    // 把拖动/滑杆产生的本地实时值写回草稿；只在松手或滑杆 change 时做一次，
    // 避免每个 mousemove/input 都重建整棵弹窗导致“松手后才变化”。
    let commit_live = move || {
        if let Some((i, t)) = live.get() {
            let t = t.sanitized();
            draft.update(|d| {
                if let Some(d) = d {
                    if let Some(slot) = d.transforms.get_mut(i) {
                        *slot = t;
                    }
                }
            });
        }
        live.set(None);
    };
    let on_up = move |ev: web_sys::PointerEvent| {
        let id = ev.pointer_id();
        let mut pts = pointers.get_untracked();
        pts.retain(|p| p.0 != id);
        pointers.set(pts.clone());
        if pts.len() < 2 {
            commit_live();
            pinch.set(None);
            dragging.set(false);
        }
    };
    // 手指移出预览框（或 pointercancel）时统一收尾，避免捏合状态卡住。
    let on_leave = move |_: web_sys::PointerEvent| {
        pointers.set(Vec::new());
        pinch.set(None);
        commit_live();
        dragging.set(false);
    };

    let close = move || {
        draft.set(None);
        err.set(String::new());
        layout_err.set(String::new());
    };
    let submit = move |_| {
        commit_live();
        if busy.get() || too_many() || !layout_err.get().is_empty() || layout.get().slots.is_empty() {
            return;
        }
        let Some(mut d) = draft.get() else { return };
        // 输入框可能还没来得及 blur/change 就点了提交：以本地文本为准再回写一次。
        d.copies = copies_text.get().parse::<i64>().unwrap_or(1).clamp(1, 20);
        if let Ok(v) = border_size_text.get().parse::<i64>() {
            d.border_size = v.clamp(6, 72);
        }
        if d.mode == "photo" && d.border_custom {
            d.border_text = border_text_text.get();
        }
        let printer = match d.printer_id.clone() {
            Some(v) => serde_json::Value::String(v),
            None => serde_json::Value::Null,
        };
        let is_edit = d.job_id.is_some();
        let job_id = d.job_id.clone().unwrap_or_default();
        let (path, body) = if is_edit {
            (
                format!("/api/v1/print-jobs/{job_id}"),
                serde_json::json!({
                    "copies": d.copies,
                    "paper": d.paper,
                    "note": d.note,
                    "printerId": printer,
                    "clearPrinter": d.printer_id.is_none(),
                    "transforms": d.transforms,
                    "marginMm": d.margin_mm,
                    "quality": d.quality,
                    "colorMode": d.color_mode,
                    "mediaType": d.media_type,
                    "borderCustom": d.border_custom,
                    "borderText": d.border_text,
                    "borderFont": d.border_font,
                    "borderSize": d.border_size,
                    "idSize": if d.mode == "idphoto" { serde_json::Value::String(d.id_size.clone()) } else { serde_json::Value::Null },
                }),
            )
        } else {
            match d.mode.as_str() {
                "photo" => (
                    format!("/api/v1/items/{}/print", d.items[0].id),
                    serde_json::json!({
                        "copies": d.copies,
                        "paper": d.paper,
                        "note": d.note,
                        "printerId": printer,
                        "variant": "photo",
                        "marginMm": d.margin_mm,
                        "quality": d.quality,
                        "colorMode": d.color_mode,
                        "mediaType": d.media_type,
                        "borderCustom": d.border_custom,
                        "borderText": d.border_text,
                        "borderFont": d.border_font,
                        "borderSize": d.border_size,
                        "transforms": d.transforms,
                    }),
                ),
                "sheet" => (
                    "/api/v1/print-jobs/batch".to_string(),
                    serde_json::json!({
                        "itemIds": d.items.iter().map(|i| i.id.clone()).collect::<Vec<_>>(),
                        "paper": d.paper,
                        "copies": d.copies,
                        "note": d.note,
                        "printerId": printer,
                        "marginMm": d.margin_mm,
                        "quality": d.quality,
                        "colorMode": d.color_mode,
                        "mediaType": d.media_type,
                        "borderCustom": d.border_custom,
                        "borderText": d.border_text,
                        "borderFont": d.border_font,
                        "borderSize": d.border_size,
                        "transforms": d.transforms,
                    }),
                ),
                _ => (
                    "/api/v1/print-jobs/idphoto".to_string(),
                    serde_json::json!({
                        "itemIds": d.items.iter().map(|i| i.id.clone()).collect::<Vec<_>>(),
                        "copies": d.copies,
                        "note": d.note,
                        "printerId": printer,
                        "size": d.id_size,
                        "quality": d.quality,
                        "colorMode": d.color_mode,
                        "mediaType": d.media_type,
                        "transforms": d.transforms,
                    }),
                ),
            }
        };
        busy.set(true);
        err.set(String::new());
        spawn_local(async move {
            let res = if is_edit {
                api::send_json::<_, serde_json::Value>("PATCH", &path, &body).await
            } else {
                api::post::<_, serde_json::Value>(&path, &body).await
            };
            match res {
                Ok(_) => {
                    toast(ctx, if is_edit { "打印任务已更新" } else { "打印申请已提交" });
                    draft.set(None);
                    on_saved.run(());
                }
                Err(e) => err.set(e.to_string()),
            }
            busy.set(false);
        });
    };

    view! {
        {move || draft.get().map(|d| {
            let is_id = d.mode == "idphoto";
            let is_photo = d.mode == "photo";
            let is_sheet = d.mode == "sheet";
            let title = if d.job_id.is_some() {
                "编辑打印任务".to_string()
            } else {
                match d.mode.as_str() {
                    "photo" => "单张打印".to_string(),
                    "sheet" => "拼版打印".to_string(),
                    _ => "证件照打印".to_string(),
                }
            };
            let n = d.items.len();
            let (c1, c2) = idphoto_template(&d.id_size);
            let template_hint = match d.id_size.as_str() {
                "2" => format!(
                    "模板：2 寸 8 张（4×2 横版，打印后把相纸转 90° 再裁），{}",
                    per_photo_text(c2, n)
                ),
                "mixed" => format!(
                    "模板：2 寸 3 张 + 1 寸 8 张（≈1:2.7，窄边距排满）；2 寸{}；1 寸{}",
                    per_photo_text(c2, n),
                    per_photo_text(c1, n)
                ),
                _ => format!("模板：1 寸 12 张（3×4），{}", per_photo_text(c1, n)),
            };
            let caption = match d.mode.as_str() {
                "photo" => format!(
                    "{} 相纸 · {}",
                    paper_label(&d.paper),
                    if d.margin_mm < 0 { "铺满".to_string() }
                    else if d.margin_mm > 0 { format!("四周留 {}mm 白边", d.margin_mm) }
                    else { "无边距".to_string() }
                ),
                "sheet" => format!(
                    "{} 相纸 · 照片间留白 · {}，实际按 300dpi 排版",
                    paper_label(&d.paper),
                    if d.margin_mm < 0 { "铺满".to_string() }
                    else if d.margin_mm > 0 { format!("四周留 {}mm", d.margin_mm) }
                    else { "无边距".to_string() }
                ),
                _ => "4×6 相纸 · 按 300dpi 实际排版，沿浅灰参考线裁剪".to_string(),
            };
            view! {
                <div class="overlay" on:click=move |_| close()>
                    <div class="panel wide sheet-panel" on:click=|ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <div class="panel-head">
                            <b>{title}</b>
                            <button class="btn ghost" on:click=move |_| close()>"×"</button>
                        </div>
                        <div class="panel-body sheet-detail">
                            <div class=move || if dragging.get() { "sheet-preview grabbing" } else { "sheet-preview" }
                                on:pointerdown=on_pinch_down
                                on:pointermove=on_move
                                on:pointerup=on_up
                                on:pointercancel=on_up
                                on:pointerleave=on_leave>
                                <div class="sheet-canvas" style=move || {
                                    let l = layout.get();
                                    if l.width == 0 || l.height == 0 {
                                        return String::new();
                                    }
                                    let ratio = l.width as f64 / l.height as f64;
                                    format!(
                                        "aspect-ratio:{} / {};width:min(100%,calc(56vh * {:.6}));",
                                        l.width, l.height, ratio
                                    )
                                }>
                                    {move || {
                                        let d = draft.get().unwrap_or_default();
                                        let l = layout.get();
                                        if l.width == 0 || l.slots.is_empty() {
                                            return view! { <div class="sheet-empty">"正在生成预览…"</div> }.into_any();
                                        }
                                        l.slots.iter().map(|slot| {
                                            let image = slot.image;
                                            let Some(item) = d.items.get(image).cloned() else {
                                                return view! { <span></span> }.into_any();
                                            };
                                            let auto_rot = slot.auto_rotate;
                                            let sw = slot.w;
                                            let sh = slot.h;
                                            let left = slot.x as f64 / l.width as f64 * 100.0;
                                            let top = slot.y as f64 / l.height as f64 * 100.0;
                                            let wp = sw as f64 / l.width as f64 * 100.0;
                                            let hp = sh as f64 / l.height as f64 * 100.0;
                                            let slot_style = format!(
                                                "left:{left:.4}%;top:{top:.4}%;width:{wp:.4}%;height:{hp:.4}%;"
                                            );
                                            // 拖动期间优先读本地实时值，松手才写回 draft，避免整棵 DOM 重建
                                            let current_t = move || {
                                                live.get()
                                                    .filter(|(i, _)| *i == image)
                                                    .map(|(_, t)| t)
                                                    .or_else(|| {
                                                        draft
                                                            .get()
                                                            .and_then(|d| d.transforms.get(image).cloned())
                                                    })
                                                    .unwrap_or_default()
                                            };
                                            let inner_style = move || {
                                                let rot = current_t().rotate.unwrap_or(auto_rot);
                                                if rot % 180 == 90 {
                                                    format!(
                                                        "width:{:.4}%;height:{:.4}%;left:50%;top:50%;transform:translate(-50%,-50%) rotate({}deg);",
                                                        sh as f64 / sw as f64 * 100.0,
                                                        sw as f64 / sh as f64 * 100.0,
                                                        rot
                                                    )
                                                } else {
                                                    format!(
                                                        "width:100%;height:100%;left:0;top:0;transform:rotate({}deg);",
                                                        rot
                                                    )
                                                }
                                            };
                                            let fill = d.margin_mm < 0;
                                            let img_style = move || {
                                                let t = current_t();
                                                // 100% = contain（短边贴边、长边留白），再乘 scale。
                                                // 铺满用 cover + object-position 移动裁切窗口；不能用
                                                // translate：图片盒子和槽位一样大，translate 只会露出白边，
                                                // 看起来像“居中裁死后拖不动”。
                                                if fill {
                                                    format!(
                                                        "object-fit:cover;object-position:{:.2}% {:.2}%;transform:scale({:.4});",
                                                        50.0 + t.x * 50.0,
                                                        50.0 + t.y * 50.0,
                                                        t.scale
                                                    )
                                                } else {
                                                    format!(
                                                        "object-fit:contain;object-position:50% 50%;transform:translate({:.2}%,{:.2}%) scale({:.4});",
                                                        -t.x * 50.0,
                                                        -t.y * 50.0,
                                                        t.scale
                                                    )
                                                }
                                            };
                                            let src = format!("/f/{}?w=800", item.image_name);
                                            view! {
                                                <div class="slot" style=slot_style
                                                    on:mouseenter=move |_| {
                                                        if !dragging.get() {
                                                            active.set(image);
                                                        }
                                                    }
                                                    on:wheel=move |ev: web_sys::WheelEvent| {
                                                        ev.prevent_default();
                                                        active.set(image);
                                                        let step = if ev.delta_y() < 0.0 { 0.05 } else { -0.05 };
                                                        let mut t = draft
                                                            .get()
                                                            .and_then(|d| d.transforms.get(image).cloned())
                                                            .unwrap_or_default();
                                                        t.scale = (t.scale + step).clamp(0.5, 2.5);
                                                        // 先用本地实时值驱动预览，松手/离开/提交时再回写 draft，
                                                        // 否则每次滚轮都整窗重建，拖拽和输入都会中断。
                                                        live.set(Some((image, t)));
                                                    }
                                                    on:mouseleave=move |_| commit_live()
                                                    on:pointerdown=move |ev: web_sys::PointerEvent| {
                                                        if ev.button() != 0 {
                                                            return;
                                                        }
                                                        ev.prevent_default();
                                                        commit_live();
                                                        let t = draft
                                                            .get()
                                                            .and_then(|d| d.transforms.get(image).cloned())
                                                            .unwrap_or_default();
                                                        drag_source.set(image);
                                                        active.set(image);
                                                        drag_rot.set(t.rotate.unwrap_or(auto_rot));
                                                        drag_start.set((ev.client_x() as f64, ev.client_y() as f64, t.x, t.y));
                                                        dragging.set(true);
                                                    }>
                                                    <div class="slot-inner" style=inner_style>
                                                        <img src=src style=img_style draggable="false"/>
                                                    </div>
                                                </div>
                                            }.into_any()
                                        }).collect_view().into_any()
                                    }}
                                    {move || {
                                        let d = draft.get().unwrap_or_default();
                                        let l = layout.get();
                                        let text = d.border_text.trim().to_string();
                                        if !d.border_custom || text.is_empty() || l.border.is_none() || l.width == 0 {
                                            return None;
                                        }
                                        let url = format!(
                                            "/api/v1/print-jobs/border-overlay?text={}&font={}&size={}&width={}&height={}&dpi=150",
                                            enc(&text),
                                            enc(&d.border_font),
                                            d.border_size,
                                            l.width,
                                            l.height
                                        );
                                        Some(view! { <img class="border-overlay" src=url/> })
                                    }}
                                </div>
                                <span class="muted small">{caption}</span>
                                <Show when=move || !layout_err.get().is_empty()>
                                    <p class="sheet-err">{move || layout_err.get()}</p>
                                </Show>
                            </div>
                            <div class="sheet-opts">
                                <label class="field"><span>"打印机"</span>
                                    <select on:change=move |ev| {
                                        let v = event_target_value(&ev);
                                        draft.update(|d| if let Some(d)=d {
                                            d.printer_id = if v.is_empty() { None } else { Some(v) };
                                        });
                                    }>
                                        <option value="" selected=move || draft.get().map(|d| d.printer_id.is_none()).unwrap_or(true)>"跟随默认"</option>
                                        {move || printers.get().into_iter().map(|p| {
                                            let id = p.id.clone();
                                            let sel = p.id.clone();
                                            let addr = p.addr();
                                            let label = if addr.trim().is_empty() {
                                                p.name.clone()
                                            } else {
                                                format!("{} · {}", p.name, addr)
                                            };
                                            view! { <option value=id selected=move || draft.get().and_then(|d| d.printer_id.as_deref().map(|x| x == sel)).unwrap_or(false)>{label}</option> }
                                        }).collect_view()}
                                    </select>
                                </label>
                                <div class="sheet-row">
                                    <label class="field"><span>"份数（张）"</span>
                                        <input type="number" min="1" max="20" inputmode="numeric"
                                            prop:value=move || copies_text.get()
                                            on:input=move |ev| {
                                                // 只改本地文本，保持焦点；change/blur 时再夹到 1~20。
                                                copies_text.set(event_target_value(&ev));
                                            }
                                            on:change=move |_| {
                                                let v = copies_text.get().parse::<i64>().unwrap_or(1).clamp(1, 20);
                                                copies_text.set(v.to_string());
                                                draft.update(|d| if let Some(d)=d { d.copies = v; });
                                            }/></label>
                                    {if is_id {
                                        view! { <label class="field"><span>"纸张"</span><input class="locked" readonly=true value="4×6（证件照固定）"/></label> }.into_any()
                                    } else {
                                        view! {
                                            <label class="field"><span>"纸张"</span>
                                                <select on:change=move |ev| {
                                                    let v = event_target_value(&ev);
                                                    draft.update(|d| if let Some(d)=d { d.paper = v; });
                                                }>
                                                    <option value="a4" selected=move || draft.get().map(|d| d.paper == "a4").unwrap_or(false)>"A4"</option>
                                                    <option value="4x6" selected=move || draft.get().map(|d| d.paper == "4x6").unwrap_or(false)>"4×6"</option>
                                                    <option value="5x7" selected=move || draft.get().map(|d| d.paper == "5x7").unwrap_or(false)>"5×7"</option>
                                                </select></label>
                                            <label class="field"><span>"页边距"</span>
                                                <select on:change=move |ev| {
                                                    let v = event_target_value(&ev);
                                                    let custom = v == "custom";
                                                    draft.update(|d| if let Some(d)=d {
                                                        d.border_custom = custom;
                                                        if custom {
                                                            d.margin_mm = 3;
                                                            if d.border_text.trim().is_empty() {
                                                                d.border_text = d.items.first().map(|i| i.title.clone()).unwrap_or_default();
                                                            }
                                                            border_size_text.set(d.border_size.to_string());
                                                        } else {
                                                            d.margin_mm = if v == "fill" {
                                                                -1
                                                            } else {
                                                                v.parse::<i64>().unwrap_or(0).clamp(0, 10)
                                                            };
                                                        }
                                                    });
                                                }>
                                                    <option value="0" selected=move || draft.get().map(|d| !d.border_custom && d.margin_mm == 0).unwrap_or(true)>"无边距"</option>
                                                    <option value="3" selected=move || draft.get().map(|d| !d.border_custom && d.margin_mm == 3).unwrap_or(false)>"默认边距（3mm）"</option>
                                                    <option value="fill" selected=move || draft.get().map(|d| !d.border_custom && d.margin_mm < 0).unwrap_or(false)>"铺满"</option>
                                                    {(!is_sheet && !is_id && !border_fonts.get().is_empty()).then(|| view! {
                                                        <option value="custom" selected=move || draft.get().map(|d| d.border_custom).unwrap_or(false)>"自定义边框"</option>
                                                    })}
                                                </select></label>
                                        }.into_any()
                                    }}
                                </div>
                                <Show when=move || draft.get().map(|d| d.mode == "photo" && d.border_custom).unwrap_or(false)>
                                    <div class="sheet-row">
                                        <label class="field"><span>"边框文字"</span>
                                            <input type="text" maxlength="60" placeholder="例如：2026.12.02 · My baby"
                                                prop:value=move || border_text_text.get()
                                                on:input=move |ev| {
                                                    // 同上：输入期间不写 draft，避免整窗重建丢焦点。
                                                    border_text_text.set(event_target_value(&ev));
                                                }
                                                on:change=move |_| {
                                                    let v = border_text_text.get();
                                                    draft.update(|d| if let Some(d)=d { d.border_text = v; });
                                                }/></label>
                                        <label class="field"><span>"字体"</span>
                                            <select on:change=move |ev| {
                                                let v = event_target_value(&ev);
                                                draft.update(|d| if let Some(d)=d { d.border_font = v; });
                                            }>
                                                {move || border_fonts.get().into_iter().map(|f| {
                                                    let id = f.id;
                                                    let sel = id.clone();
                                                    let label = if f.label.is_empty() { id.clone() } else { f.label };
                                                    view! {
                                                        <option value=id.clone() selected=move || draft.get().map(|d| d.border_font == sel).unwrap_or(false)>
                                                            {label}
                                                        </option>
                                                    }
                                                }).collect_view()}
                                            </select></label>
                                        <label class="field"><span>"字号（pt）"</span>
                                            <input type="number" min="1" max="72" inputmode="numeric"
                                                prop:value=move || border_size_text.get()
                                                on:input=move |ev| {
                                                    // 只改本地文本，不写 draft：写 draft 会重渲染整棵弹窗，
                                                    // 输入框失焦后 1 被夹成 6，接着输 5 就变成 65。
                                                    border_size_text.set(event_target_value(&ev));
                                                }
                                                on:blur=move |_| {
                                                    let v = border_size_text.get().parse::<i64>().unwrap_or(12).clamp(6, 72);
                                                    border_size_text.set(v.to_string());
                                                    draft.update(|d| if let Some(d)=d { d.border_size = v; });
                                                }/></label>
                                    </div>
                                    <p class="muted small">"文字会显示在照片下方白边内；默认边距仍为 3mm，底部会按字号自动加高。"</p>
                                </Show>
                                <Show when=move || caps.get().available>
                                    <div class="sheet-row">
                                        <Show when=move || { caps.get().quality.len() > 1 }>
                                            <label class="field"><span>"打印质量"</span>
                                                <select on:change=move |ev| {
                                                    let v = event_target_value(&ev);
                                                    draft.update(|d| if let Some(d)=d { d.quality = v; });
                                                }>
                                                    {move || caps.get().quality.into_iter().map(|q| {
                                                        let sel = q.clone();
                                                        view! {
                                                            <option value=q.clone() selected=move || draft.get().map(|d| d.quality == sel).unwrap_or(false)>
                                                                {quality_label(&q)}
                                                            </option>
                                                        }
                                                    }).collect_view()}
                                                </select></label>
                                        </Show>
                                        <Show when=move || { caps.get().color_modes.len() > 1 }>
                                            <label class="field"><span>"颜色"</span>
                                                <select on:change=move |ev| {
                                                    let v = event_target_value(&ev);
                                                    draft.update(|d| if let Some(d)=d { d.color_mode = v; });
                                                }>
                                                    {move || caps.get().color_modes.into_iter().map(|c| {
                                                        let sel = c.clone();
                                                        view! {
                                                            <option value=c.clone() selected=move || draft.get().map(|d| d.color_mode == sel).unwrap_or(false)>
                                                                {color_label(&c)}
                                                            </option>
                                                        }
                                                    }).collect_view()}
                                                </select></label>
                                        </Show>
                                        <Show when=move || { caps.get().media_types.len() > 1 }>
                                            <label class="field"><span>"纸张类型"</span>
                                                <select on:change=move |ev| {
                                                    let v = event_target_value(&ev);
                                                    draft.update(|d| if let Some(d)=d { d.media_type = v; });
                                                }>
                                                    {move || caps.get().media_types.into_iter().map(|m| {
                                                        let sel = m.value.clone();
                                                        view! {
                                                            <option value=m.value.clone() selected=move || draft.get().map(|d| d.media_type == sel).unwrap_or(false)>
                                                                {m.label}
                                                            </option>
                                                        }
                                                    }).collect_view()}
                                                </select></label>
                                        </Show>
                                    </div>
                                </Show>
                                {move || caps.get().message.map(|m| view! {
                                    <p class="sheet-err">{m}</p>
                                })}
                                {move || {
                                    let c = caps.get();
                                    let d = draft.get().unwrap_or_default();
                                    if d.mode != "idphoto"
                                        && d.margin_mm <= 0
                                        && c.available
                                        && !c.borderless.iter().any(|p| p == &d.paper.to_ascii_lowercase())
                                    {
                                        Some(view! {
                                            <p class="sheet-err">
                                                "这台打印机不支持该纸张的无边距，实际打印会保留边距；可改选 3mm 页边距。"
                                            </p>
                                        })
                                    } else {
                                        None
                                    }
                                }}
                                <p class="muted small">"份数 = 打印几张相纸，每张相纸上的排版相同。"</p>
                                {is_id.then(|| view! {
                                    <label class="field"><span>"照片规格"</span>
                                        <select on:change=move |ev| {
                                            let v = event_target_value(&ev);
                                            draft.update(|d| if let Some(d)=d { d.id_size = v; });
                                        }>
                                            <option value="1" selected=move || draft.get().map(|d| d.id_size == "1").unwrap_or(true)>"1 寸（25×35mm）"</option>
                                            <option value="2" selected=move || draft.get().map(|d| d.id_size == "2").unwrap_or(false)>"2 寸（35×49mm）"</option>
                                            <option value="mixed" selected=move || draft.get().map(|d| d.id_size == "mixed").unwrap_or(false)>"混合（1 寸 + 2 寸）"</option>
                                        </select></label>
                                })}
                                {is_id.then(|| view! {
                                    <p class="muted small">{template_hint}</p>
                                    <p class="muted small">"张数由模板自动决定；选中的照片平均分配这些位置（余数从前往后多 1 张）。"</p>
                                })}
                                {move || {
                                    if too_many() {
                                        let d = draft.get().unwrap_or_default();
                                        Some(format!(
                                            "已选 {} 张照片，超过当前模板的 {} 个位置：请减少照片，或改用 1 寸模板",
                                            d.items.len(),
                                            idphoto_max_photos(&d.id_size)
                                        ))
                                    } else {
                                        None
                                    }
                                }.map(|msg| view! { <p class="sheet-err">{msg}</p> })}
                                {move || {
                                    let active_i = active_idx();
                                    let t = live
                                        .get()
                                        .filter(|(i, _)| *i == active_i)
                                        .map(|(_, t)| t)
                                        .or_else(|| draft.get().and_then(|d| d.transforms.get(active_i).cloned()))
                                        .unwrap_or_default();
                                    view! {
                                <div class="photo-tune">
                                    {(!is_photo).then(|| view! {
                                        <div class="tune-thumbs">
                                            {move || draft.get().map(|d| d.items.iter().enumerate().map(|(i, it)| {
                                                let src = format!("/f/{}?w=120", it.image_name);
                                                let title = it.title.clone();
                                                view! {
                                                    <button class=move || if active.get() == i { "tune-thumb on" } else { "tune-thumb" }
                                                        on:click=move |_| active.set(i)>
                                                        <img src=src alt=""/>
                                                        <span>{title}</span>
                                                    </button>
                                                }
                                            }).collect_view())}
                                        </div>
                                    })}
                                    <div class="tune-row even">
                                        <label class="field"><span>"旋转"</span>
                                            <select on:change=move |ev| {
                                                let v = event_target_value(&ev);
                                                let rot = if v == "auto" { None } else { v.parse::<i64>().ok() };
                                                let i = active_idx();
                                                draft.update(|d| if let Some(d)=d { if let Some(t)=d.transforms.get_mut(i) { t.rotate = rot; }});
                                            }>
                                                <option value="auto" selected=move || t.rotate.is_none()>"自动（长边对长边）"</option>
                                                <option value="0" selected=move || t.rotate == Some(0)>"0°"</option>
                                                <option value="90" selected=move || t.rotate == Some(90)>"90°"</option>
                                                <option value="180" selected=move || t.rotate == Some(180)>"180°"</option>
                                                <option value="270" selected=move || t.rotate == Some(270)>"270°"</option>
                                            </select></label>
                                        <label class="field"><span>"缩放"</span>
                                            <input type="range" min="50" max="250" step="5"
                                                prop:value=move || ((t.scale * 100.0).round() as i64).to_string()
                                                on:input=move |ev| {
                                                    let v = event_target_value(&ev).parse::<f64>().unwrap_or(100.0) / 100.0;
                                                    let i = active_idx();
                                                    let mut t = draft
                                                        .get()
                                                        .and_then(|d| d.transforms.get(i).cloned())
                                                        .unwrap_or_default();
                                                    t.scale = v;
                                                    live.set(Some((i, t)));
                                                }
                                                on:change=move |_| commit_live()/></label>
                                        <label class="field"><span>"左右"</span>
                                            <input type="range" min="-100" max="100" step="5"
                                                prop:value=move || ((t.x * 100.0).round() as i64).to_string()
                                                on:input=move |ev| {
                                                    let v = event_target_value(&ev).parse::<f64>().unwrap_or(0.0) / 100.0;
                                                    let i = active_idx();
                                                    let mut t = draft
                                                        .get()
                                                        .and_then(|d| d.transforms.get(i).cloned())
                                                        .unwrap_or_default();
                                                    t.x = v;
                                                    live.set(Some((i, t)));
                                                }
                                                on:change=move |_| commit_live()/></label>
                                        <label class="field"><span>"上下"</span>
                                            <input type="range" min="-100" max="100" step="5"
                                                prop:value=move || ((t.y * 100.0).round() as i64).to_string()
                                                on:input=move |ev| {
                                                    let v = event_target_value(&ev).parse::<f64>().unwrap_or(0.0) / 100.0;
                                                    let i = active_idx();
                                                    let mut t = draft
                                                        .get()
                                                        .and_then(|d| d.transforms.get(i).cloned())
                                                        .unwrap_or_default();
                                                    t.y = v;
                                                    live.set(Some((i, t)));
                                                }
                                                on:change=move |_| commit_live()/></label>
                                    </div>
                                    <div class="tune-reset">
                                        <button class="btn" on:click=move |_| {
                                            let i = active_idx();
                                            draft.update(|d| if let Some(d)=d { if let Some(t)=d.transforms.get_mut(i) { *t = PhotoTransform::default(); }});
                                        }>"重置"</button>
                                    </div>
                                    <p class="muted small">"预览框内：滚轮或双指缩放当前照片；按住鼠标 / 单指拖动平移（同一张照片的所有副本会一起变化）"</p>
                                </div>
                                    }
                                }}
                                <Show when=move || !err.get().is_empty()>
                                    <p class="sheet-err">{move || err.get()}</p>
                                </Show>
                                <div class="row sheet-actions">
                                    <button class="btn" on:click=move |_| close()>"取消"</button>
                                    <button class="btn primary"
                                        disabled=move || busy.get() || too_many() || !layout_err.get().is_empty() || layout.get().slots.is_empty()
                                        on:click=submit>
                                        {move || if busy.get() { "提交中…" } else { "提交打印申请" }}
                                    </button>
                                </div>
                                <p class="muted small">"提交后进入待放行队列，由管理员确认后送出。"</p>
                            </div>
                        </div>
                    </div>
                </div>
            }.into_any()
        })}
    }
}


/* ---------------- 详情 ---------------- */

#[component]
fn Detail(ctx: Ctx, dialog: RwSignal<Option<PrintDraft>>) -> impl IntoView {
    let close = move |_| ctx.detail.set(None);

    view! {
        {move || ctx.detail.get().map(|it| {
            let id_del = it.id.clone();
            let id_print = it.id.clone();
            let img = format!("/f/{}?w=1600", it.image_name);
            let video = it.video_name.clone().map(|v| format!("/f/{v}"));
            let video_file = it.video_name.clone();
            let trashed = it.deleted_at.is_some();
            let can_edit = it.may_edit();
            let can_print = it.may_print();
            let can_share = it.may_share();
            let can_delete = it.may_delete();

            let id_share = it.id.clone();
            let do_share = move |_| {
                let id = id_share.clone();
                spawn_local(async move {
                    let body = serde_json::json!({ "expires_in_hours": 168, "max_uses": 0 });
                    match api::post::<_, ShareResp>(&format!("/api/v1/items/{id}/shares"), &body).await {
                        Ok(r) => ctx.share.set(Some(r)),
                        Err(e) => fail(ctx, e),
                    }
                });
            };

            // 重命名：与 Android 端作品详情里的「重命名」对应，改的是同一个 title 字段。
            let id_rename = it.id.clone();
            let current_title = it.display_title();
            let do_rename = move |_| {
                let id = id_rename.clone();
                let msg = format!("新的作品名称（当前：{current_title}）");
                let Some(input) = window().prompt_with_message(&msg).ok().flatten() else {
                    return;
                };
                let name = input.trim().to_string();
                if name.is_empty() {
                    toast(ctx, "名称不能为空");
                    return;
                }
                if name.chars().count() > 120 {
                    toast(ctx, "名称最多 120 字");
                    return;
                }
                spawn_local(async move {
                    let body = serde_json::json!({ "title": name });
                    match api::patch::<_, Item>(&format!("/api/v1/items/{id}"), &body).await {
                        Ok(d) => {
                            toast(ctx, "已重命名");
                            ctx.detail.set(Some(d));
                            load(ctx).await;
                        }
                        Err(e) => fail(ctx, e),
                    }
                });
            };

            let del = move |_| {
                let id = id_del.clone();
                spawn_local(async move {
                    let r: Result<serde_json::Value, _> =
                        api::delete(&format!("/api/v1/items/{id}")).await;
                    match r {
                        Ok(_) => { toast(ctx, "已移入回收站"); ctx.detail.set(None); load(ctx).await; }
                        Err(e) => fail(ctx, e),
                    }
                });
            };
            let id_restore = it.id.clone();
            let restore = move |_| {
                let id = id_restore.clone();
                spawn_local(async move {
                    match api::post_empty::<serde_json::Value>(&format!("/api/v1/items/{id}/restore")).await {
                        Ok(_) => { toast(ctx, "已恢复"); ctx.detail.set(None); load(ctx).await; }
                        Err(e) => fail(ctx, e),
                    }
                });
            };
            // 单张「申请打印」也先进入统一预览，不再直接提交；
            // 预览里可以调旋转/缩放/留白，确认后再提交。
            let print_title = it.display_title();
            let print_image = it.image_name.clone();
            let do_print = move |_| {
                let def = ctx.print_defaults.get_untracked();
                dialog.set(Some(PrintDraft {
                    job_id: None,
                    mode: "photo".into(),
                    items: vec![PrintItemMeta {
                        id: id_print.clone(),
                        title: print_title.clone(),
                        image_name: print_image.clone(),
                    }],
                    copies: 1,
                    paper: if def.print_media_default.is_empty() { "4x6".into() } else { def.print_media_default.clone() },
                    printer_id: None,
                    id_size: "1".into(),
                    note: String::new(),
                    margin_mm: def.print_margin_mm,
                    quality: if def.print_quality.is_empty() { "high".into() } else { def.print_quality.clone() },
                    color_mode: if def.print_color_mode.is_empty() { "color".into() } else { def.print_color_mode.clone() },
                    media_type: if def.print_media_type.is_empty() { "photo".into() } else { def.print_media_type.clone() },
                    border_custom: false,
                    border_text: String::new(),
                    border_font: "genyo".into(),
                    border_size: 12,
                    transforms: vec![PhotoTransform::default()],
                }));
            };

            let video_input = NodeRef::<html::Input>::new();
            let video_busy = RwSignal::new(false);
            let id_video = it.id.clone();
            let has_video = it.video_name.is_some();
            let on_video = move |_| {
                let Some(el) = video_input.get() else { return };
                let Some(files) = el.files() else { return };
                let Some(file) = files.get(0) else { return };
                el.set_value("");
                let id = id_video.clone();
                video_busy.set(true);
                spawn_local(async move {
                    let result = async {
                        let up = api::upload(&file).await?;
                        let body = serde_json::json!({ "videoName": up.file_name });
                        api::post::<_, Item>(&format!("/api/v1/items/{id}/video"), &body).await
                    }
                    .await;
                    video_busy.set(false);
                    match result {
                        Ok(d) => {
                            toast(ctx, "视频已保存，服务端转码中");
                            ctx.detail.set(Some(d));
                            load(ctx).await;
                        }
                        Err(e) => fail(ctx, e),
                    }
                });
            };

            view! {
                <div class="overlay" on:click=move |_| ctx.detail.set(None)>
                    <div class="panel wide" on:click=|ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <div class="panel-head">
                            <b>"作品详情"</b>
                            <button class="btn ghost" on:click=close>"×"</button>
                        </div>
                        <div class="panel-body detail">
                            <div class="stage">
                                {match video.clone() {
                                    Some(src) => view! { <video src=src controls=true poster=img.clone()></video> }.into_any(),
                                    None => view! { <img src=img.clone() alt=""/> }.into_any(),
                                }}
                            </div>
                            <div class="side">
                                <div class="detail-head">
                                    <div class="detail-head-main">
                                        <b class="detail-title">{it.display_title()}</b>
                                        <p class="muted small">
                                            {fmt_date(&it.created_at)}
                                            " · "
                                            {fmt_size(it.size_bytes)}
                                            {it.width.zip(it.height).map(|(w, h)| format!(" · {w}×{h}")).unwrap_or_default()}
                                        </p>
                                    </div>
                                    {(!trashed && can_print).then(|| view! {
                                        <button class="btn primary detail-print" on:click=do_print>"申请打印"</button>
                                    })}
                                </div>
                                {(!it.note.trim().is_empty()).then(|| view! { <p class="note">{it.note.clone()}</p> })}
                                <div class="row">
                                    <a class="btn" href=format!("/f/{}", it.image_name) download="">"下载照片"</a>
                                    {video_file.as_ref().map(|v| view! {
                                        <a class="btn" href=format!("/f/{v}") download="">"下载视频"</a>
                                    })}
                                    {(!trashed && can_edit).then(|| view! { <button class="btn" on:click=do_rename>"重命名"</button> })}
                                    {(!trashed && can_share).then(|| view! { <button class="btn" on:click=do_share>"分享"</button> })}
                                    {(!trashed && can_edit).then(|| view! {
                                        <button class="btn"
                                            on:click=move |_| { if let Some(el) = video_input.get() { el.click(); } }
                                            disabled=move || video_busy.get()>
                                            {if has_video { "修改视频" } else { "添加视频" }}
                                        </button>
                                        <input node_ref=video_input type="file"
                                            accept="video/mp4,video/quicktime,.mp4,.mov"
                                            style="display:none" on:change=on_video/>
                                    })}
                                </div>
                                <div class="row">
                                    {(trashed && can_delete).then(|| view! {
                                        <button class="btn" on:click=restore>"恢复"</button>
                                    })}
                                    {(!trashed && can_delete).then(|| view! {
                                        <button class="btn danger" on:click=del>"移入回收站"</button>
                                    })}
                                </div>
                            </div>
                        </div>
                    </div>
                </div>
            }
        })}
    }
}

/* ---------------- 工具 ---------------- */

pub fn fmt_size(n: i64) -> String {
    // 单位数组与除法次数严格对齐：0 次 = B、1 次 = KB、2 次 = MB ……
    // 旧实现 units 从 "KB" 起算、循环后直接用 i 索引，导致整体偏大一档（16 MB 显示成 16 GB）
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = n as f64;
    let mut i = 0usize;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", units[i])
    }
}

fn idphoto_template(size: &str) -> (usize, usize) {
    match size {
        "2" => (0, 8),
        "mixed" => (8, 3),
        _ => (12, 0),
    }
}

fn idphoto_max_photos(size: &str) -> usize {
    match size {
        "2" => 8,
        "mixed" => 3,
        _ => 12,
    }
}

fn paper_label(p: &str) -> &'static str {
    match p {
        "4x6" => "4×6",
        "5x7" => "5×7",
        "a5" => "A5",
        "a6" => "A6",
        "a4" => "A4",
        _ => "A4",
    }
}


fn per_photo_text(total: usize, n: usize) -> String {
    if n == 0 {
        return String::new();
    }
    if total < n {
        return format!("张数不足：{n} 张照片每张至少 1 份");
    }
    let base = total / n;
    let rem = total % n;
    if rem == 0 {
        format!("平均每张 {base} 张")
    } else {
        format!("平均每张 {base}~{} 张（{rem} 张照片多 1 份）", base + 1)
    }
}

/// 把浏览器的毫秒时间戳格式化成带本地时区偏移的 RFC3339，
/// 例如 `2026-05-06T22:27:50+08:00`。服务端用它生成「图片创建时间」标题。
pub fn local_rfc3339(ms: f64) -> String {
    let ms = if ms.is_finite() && ms > 0.0 {
        ms
    } else {
        js_sys::Date::now()
    };
    let d = js_sys::Date::new(&JsValue::from_f64(ms));
    // get_timezone_offset 是「本地比 UTC 慢多少分钟」，UTC+8 返回 -480。
    let tz = d.get_timezone_offset();
    let (sign, abs) = if tz <= 0.0 { ('+', -tz) } else { ('-', tz) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date(),
        d.get_hours(),
        d.get_minutes(),
        d.get_seconds(),
        sign,
        (abs / 60.0) as u32,
        (abs % 60.0) as u32
    )
}

pub fn fmt_date(s: &str) -> String {
    if s.is_empty() {
        return "—".into();
    }
    // 服务端统一返回 UTC RFC3339；浏览器里按本地时区显示，不能直接截前 16 个字符。
    let d = js_sys::Date::new(&JsValue::from_str(s));
    if !d.get_time().is_nan() {
        return format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            d.get_full_year(),
            d.get_month() + 1,
            d.get_date(),
            d.get_hours(),
            d.get_minutes()
        );
    }
    let head: String = s.chars().take(16).collect();
    head.replace('T', " ")
}

/* ---------------- 分享结果 ---------------- */

#[component]
fn ShareBox(ctx: Ctx) -> impl IntoView {
    view! {
        {move || ctx.share.get().map(|r| {
            let href = format!("/s/{}", r.token);
            let copy_url = r.url.clone();
            view! {
                <div class="overlay" on:click=move |_| ctx.share.set(None)>
                    <div class="panel" on:click=|ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <div class="panel-head">
                            <b>"分享链接已生成"</b>
                            <button class="btn ghost" on:click=move |_| ctx.share.set(None)>"×"</button>
                        </div>
                        <div class="panel-body">
                            <p class="muted small">"7 天有效 · 免登录访问；可随时在「分享链接管理」里查看、复制或撤销。"</p>
                            <input class="search" readonly=true prop:value=move || ctx.share.get().map(|x| x.url.clone()).unwrap_or_default()/>
                            <div class="row">
                                <button class="btn primary" on:click=move |_| {
                                    if pages::copy_text(&copy_url) {
                                        toast(ctx, "分享链接已复制");
                                    } else {
                                        toast(ctx, "复制失败，请长按输入框手动复制");
                                    }
                                }>"复制链接"</button>
                                <a class="btn" href=href target="_blank">"打开分享页"</a>
                            </div>
                        </div>
                    </div>
                </div>
            }
        })}
    }
}

/* ---------------- 成员照片管理 ---------------- */

/// 管理员专用：按成员分组展示其他成员的照片缩略图；点击进入作品详情。
#[component]
fn MemberPhotosManage(ctx: Ctx, open: RwSignal<bool>, dialog: RwSignal<Option<PrintDraft>>) -> impl IntoView {
    let rows = RwSignal::new(Vec::<Item>::new());
    let users = RwSignal::new(Vec::<UserRow>::new());
    let loading = RwSignal::new(true);
    let err = RwSignal::new(String::new());
    let note = RwSignal::new(String::new());

    let reload = move || {
        loading.set(true);
        err.set(String::new());
        note.set(String::new());
        spawn_local(async move {
            // 后端单页上限 100；这里逐页拉完，避免成员照片一多就被静默截断。
            let first = match api::get::<ListResp>(
                "/api/v1/items?scope=members&page=1&pageSize=100",
            )
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    err.set(e.to_string());
                    loading.set(false);
                    return;
                }
            };
            let mut total = first.total;
            let mut all: Vec<Item> = first.items;
            let mut page = 1i64;
            while (all.len() as i64) < total && page < 100 {
                page += 1;
                let url = format!("/api/v1/items?scope=members&page={page}&pageSize=100");
                match api::get::<ListResp>(&url).await {
                    Ok(r) => {
                        total = total.max(r.total);
                        let got = r.items.len();
                        all.extend(r.items);
                        if got == 0 {
                            break;
                        }
                    }
                    Err(e) => {
                        err.set(e.to_string());
                        loading.set(false);
                        return;
                    }
                }
            }
            if (all.len() as i64) < total {
                note.set(format!("共 {total} 张，仅加载了前 {} 张", all.len()));
            }
            rows.set(all);
            if let Ok(u) = api::get::<Vec<UserRow>>("/api/v1/users").await {
                users.set(u);
            }
            loading.set(false);
        });
    };
    reload();

    view! {
        <div class="overlay" on:click=move |_| open.set(false)>
            <div class="panel wide" on:click=|ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                <div class="panel-head">
                    <b>"成员照片管理"</b>
                    <button class="btn ghost" on:click=move |_| open.set(false)>"×"</button>
                </div>
                <div class="panel-body">
                    <div class="row" style="justify-content:space-between;align-items:center;gap:10px;">
                        <p class="muted small" style="margin:0;">
                            "按成员分组；点击缩略图打开作品详情。这里不计入管理员作品，也不会同步到安卓目标库。"
                        </p>
                        <button class="btn" on:click=move |_| reload()>"刷新"</button>
                    </div>
                    <Show when=move || !note.get().is_empty()>
                        <p class="muted small" style="margin:0;">{move || note.get()}</p>
                    </Show>
                    <Show when=move || loading.get()><p class="muted">"正在加载…"</p></Show>
                    <Show when=move || !err.get().is_empty()><p class="sheet-err">{move || err.get()}</p></Show>
                    <Show when=move || !loading.get() && err.get().is_empty() && rows.get().is_empty()>
                        <div class="empty" style="padding:28px 12px;">"暂无成员照片"</div>
                    </Show>
                    {move || {
                        let owners = users.get();
                        let mut groups: std::collections::BTreeMap<String, Vec<Item>> =
                            std::collections::BTreeMap::new();
                        for it in rows.get() {
                            groups.entry(it.owner_id.clone()).or_default().push(it);
                        }
                        groups.into_iter().map(|(owner_id, items)| {
                            let name = owners.iter().find(|u| u.id == owner_id)
                                .map(|u| if u.display_name.trim().is_empty() { u.username.clone() } else { u.display_name.clone() })
                                .unwrap_or_else(|| owner_id.chars().take(8).collect());
                            let count = items.len();
                            let initial = name.chars().next().unwrap_or('?').to_uppercase().to_string();
                            view! {
                                <div style="display:flex;align-items:center;gap:12px;margin:22px 0 10px;padding:12px 14px;border:1px solid #e6e8ee;border-radius:14px;background:linear-gradient(135deg,#f7f8fb,#eef2ff);">
                                    <div style="width:42px;height:42px;flex:none;border-radius:50%;background:#2a6df4;color:#fff;display:flex;align-items:center;justify-content:center;font-weight:700;font-size:17px;">
                                        {initial}
                                    </div>
                                    <div style="min-width:0;">
                                        <b style="font-size:16px;">{name}</b>
                                        <div class="muted small">{format!("{count} 张照片")}</div>
                                    </div>
                                </div>
                                <div style="display:flex;flex-direction:column;gap:10px;">
                                    {items.into_iter().map(|it| view! {
                                        <MemberPhotoRow ctx=ctx it=it dialog=dialog
                                            on_change=Callback::new(move |_| reload()) />
                                    }).collect_view()}
                                </div>
                            }
                        }).collect_view()
                    }}
                </div>
            </div>
        </div>
    }
}

/// 成员照片管理列表的一行：预览 + 与单张详情一致的信息和操作。
#[component]
fn MemberPhotoRow(
    ctx: Ctx,
    it: Item,
    dialog: RwSignal<Option<PrintDraft>>,
    on_change: Callback<()>,
) -> impl IntoView {
    let id_rename = it.id.clone();
    let id_share = it.id.clone();
    let id_print = it.id.clone();
    let id_del = it.id.clone();
    let id_video = it.id.clone();
    let img = format!("/f/{}?w=640", it.image_name);
    let video = it.video_name.clone().map(|v| format!("/f/{v}"));
    let video_file = it.video_name.clone();
    let has_video = video_file.is_some();
    let note = it.note.clone();
    let title = it.display_title();
    let title_rename = title.clone();
    let title_print = title.clone();
    let image_print = it.image_name.clone();
    let image_download = it.image_name.clone();
    let meta = format!(
        "{} · {}{}",
        fmt_date(&it.created_at),
        fmt_size(it.size_bytes),
        it.width.zip(it.height).map(|(w, h)| format!(" · {w}×{h}")).unwrap_or_default()
    );

    let do_rename = move |_| {
        let id = id_rename.clone();
        let msg = format!("新的作品名称（当前：{title_rename}）");
        let Some(input) = window().prompt_with_message(&msg).ok().flatten() else { return };
        let name = input.trim().to_string();
        if name.is_empty() { toast(ctx, "名称不能为空"); return; }
        if name.chars().count() > 120 { toast(ctx, "名称最多 120 字"); return; }
        spawn_local(async move {
            let body = serde_json::json!({ "title": name });
            match api::patch::<_, Item>(&format!("/api/v1/items/{id}"), &body).await {
                Ok(_) => { toast(ctx, "已重命名"); on_change.run(()); }
                Err(e) => fail(ctx, e),
            }
        });
    };
    let do_share = move |_| {
        let id = id_share.clone();
        spawn_local(async move {
            let body = serde_json::json!({ "expires_in_hours": 168, "max_uses": 0 });
            match api::post::<_, ShareResp>(&format!("/api/v1/items/{id}/shares"), &body).await {
                Ok(r) => ctx.share.set(Some(r)),
                Err(e) => fail(ctx, e),
            }
        });
    };
    let do_print = move |_| {
        let def = ctx.print_defaults.get_untracked();
        dialog.set(Some(PrintDraft {
            job_id: None,
            mode: "photo".into(),
            items: vec![PrintItemMeta {
                id: id_print.clone(),
                title: title_print.clone(),
                image_name: image_print.clone(),
            }],
            copies: 1,
            paper: if def.print_media_default.is_empty() { "4x6".into() } else { def.print_media_default.clone() },
            printer_id: None,
            id_size: "1".into(),
            note: String::new(),
            margin_mm: def.print_margin_mm,
            quality: if def.print_quality.is_empty() { "high".into() } else { def.print_quality.clone() },
            color_mode: if def.print_color_mode.is_empty() { "color".into() } else { def.print_color_mode.clone() },
            media_type: if def.print_media_type.is_empty() { "photo".into() } else { def.print_media_type.clone() },
            border_custom: false,
            border_text: String::new(),
            border_font: "genyo".into(),
            border_size: 12,
            transforms: vec![PhotoTransform::default()],
        }));
    };
    let del = move |_| {
        let id = id_del.clone();
        spawn_local(async move {
            match api::delete::<serde_json::Value>(&format!("/api/v1/items/{id}")).await {
                Ok(_) => { toast(ctx, "已移入回收站"); on_change.run(()); }
                Err(e) => fail(ctx, e),
            }
        });
    };
    let video_input = NodeRef::<html::Input>::new();
    let video_busy = RwSignal::new(false);
    let on_video = move |_| {
        let Some(el) = video_input.get() else { return };
        let Some(files) = el.files() else { return };
        let Some(file) = files.get(0) else { return };
        el.set_value("");
        let id = id_video.clone();
        video_busy.set(true);
        spawn_local(async move {
            let result = async {
                let up = api::upload(&file).await?;
                let body = serde_json::json!({ "videoName": up.file_name });
                api::post::<_, Item>(&format!("/api/v1/items/{id}/video"), &body).await
            }
            .await;
            video_busy.set(false);
            match result {
                Ok(_) => { toast(ctx, "视频已保存，服务端转码中"); on_change.run(()); }
                Err(e) => fail(ctx, e),
            }
        });
    };

    view! {
        <div class="list-row" style="align-items:flex-start;gap:14px;padding:12px;border:1px solid #e6e8ee;border-radius:12px;background:#fff;">
            <div style="width:180px;flex:none;aspect-ratio:4/3;border-radius:10px;overflow:hidden;background:#0b0d10;">
                {match video.clone() {
                    Some(src) => view! {
                        <video src=src controls=true poster=img.clone()
                            style="width:100%;height:100%;object-fit:contain;display:block;"></video>
                    }.into_any(),
                    None => view! {
                        <img src=img.clone() alt="" loading="lazy"
                            style="width:100%;height:100%;object-fit:contain;display:block;"/>
                    }.into_any(),
                }}
            </div>
            <div class="grow" style="min-width:0;">
                <div class="detail-head" style="align-items:flex-start;">
                    <div class="detail-head-main">
                        <b class="detail-title">{title.clone()}</b>
                        <p class="muted small">{meta}</p>
                    </div>
                    <button class="btn primary detail-print" on:click=do_print>"申请打印"</button>
                </div>
                {(!note.trim().is_empty()).then(|| view! { <p class="note">{note.clone()}</p> })}
                <div class="row">
                    <a class="btn" href=format!("/f/{}", image_download) download="">"下载照片"</a>
                    {video_file.as_ref().map(|v| view! {
                        <a class="btn" href=format!("/f/{v}") download="">"下载视频"</a>
                    })}
                    <button class="btn" on:click=do_rename>"重命名"</button>
                    <button class="btn" on:click=do_share>"分享"</button>
                    <button class="btn" on:click=move |_| {
                        if let Some(el) = video_input.get() { el.click(); }
                    } disabled=move || video_busy.get()>
                        {if has_video { "修改视频" } else { "添加视频" }}
                    </button>
                    <input node_ref=video_input type="file"
                        accept="video/mp4,video/quicktime,.mp4,.mov"
                        style="display:none" on:change=on_video/>
                </div>
                <div class="row">
                    <button class="btn danger" on:click=del>"移入回收站"</button>
                </div>
            </div>
        </div>
    }
}

/* ---------------- 分享链接管理 ---------------- */

/// 相册顶栏入口：列出当前账号创建的全部分享链接，可复制或删除。
#[component]
fn ShareManage(ctx: Ctx, open: RwSignal<bool>) -> impl IntoView {
    let rows = RwSignal::new(Vec::<ShareLinkRow>::new());
    let total = RwSignal::new(0i64);
    let loading = RwSignal::new(true);
    let err = RwSignal::new(String::new());
    let seq = RwSignal::new(0u64);

    // 每次打开（组件重新挂载）都拉一次最新列表；删除后也复用这个函数刷新。
    let reload = move || {
        let want = seq.get().wrapping_add(1);
        seq.set(want);
        loading.set(true);
        err.set(String::new());
        spawn_local(async move {
            match api::get::<ShareListResp>("/api/v1/shares").await {
                Ok(r) => {
                    // 旧请求不能覆盖新刷新（连续点刷新/删除）。
                    if seq.get() == want {
                        total.set(r.total);
                        rows.set(r.shares);
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if seq.get() == want {
                        err.set(e.to_string());
                        loading.set(false);
                    }
                }
            }
        });
    };
    reload();

    let remove = move |id: String| {
        if !window()
            .confirm_with_message("删除这个分享链接？删除后已发出的链接会立即失效。")
            .unwrap_or(false)
        {
            return;
        }
        spawn_local(async move {
            match api::delete::<serde_json::Value>(&format!("/api/v1/shares/{id}")).await {
                Ok(_) => {
                    toast(ctx, "分享链接已删除");
                    reload();
                }
                Err(e) => fail(ctx, e),
            }
        });
    };

    view! {
        <div class="overlay" on:click=move |_| open.set(false)>
            <div class="panel wide" on:click=|ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                <div class="panel-head">
                    <b>"分享链接管理"</b>
                    <button class="btn ghost" on:click=move |_| open.set(false)>"×"</button>
                </div>
                <div class="panel-body">
                    <div class="row" style="justify-content:space-between;align-items:center;gap:10px;">
                        <p class="muted small" style="margin:0;">
                            "这里列出你创建的全部分享链接（管理员可看到所有账号的）；删除后链接立即失效，已发出的卡片/消息也会一起失效。"
                        </p>
                        <button class="btn" on:click=move |_| reload()>"刷新"</button>
                    </div>
                    <Show when=move || { total.get() > rows.get().len() as i64 }>
                        <p class="muted small" style="margin:0;">
                            {move || format!("共 {} 条，仅显示最近 {} 条", total.get(), rows.get().len())}
                        </p>
                    </Show>
                    <Show when=move || loading.get()>
                        <p class="muted">"正在加载…"</p>
                    </Show>
                    <Show when=move || !err.get().is_empty()>
                        <p class="sheet-err">{move || err.get()}</p>
                    </Show>
                    <Show when=move || !loading.get() && err.get().is_empty() && rows.get().is_empty()>
                        <div class="empty" style="padding:28px 12px;">
                            "还没有分享链接：在作品详情里点「分享」即可生成。"
                        </div>
                    </Show>
                    <div class="share-list">
                        {move || rows.get().into_iter().map(|r| {
                            let id = r.id.clone();
                            let title = if r.title.trim().is_empty() {
                                "（无标题作品）".to_string()
                            } else {
                                r.title.clone()
                            };
                            let image_name = r.image_name.clone();
                            let src = format!("/f/{image_name}?w=160");
                            let copy_url = r.url.clone().unwrap_or_default();
                            let has_url = !copy_url.is_empty();
                            let copy_for_btn = copy_url.clone();
                            let mut meta = format!(
                                "创建 {} · 有效期至 {}",
                                fmt_date(&r.created_at),
                                fmt_date(&r.expires_at)
                            );
                            if r.max_uses > 0 {
                                meta.push_str(&format!(" · 已访问 {}/{} 次", r.uses, r.max_uses));
                            } else {
                                meta.push_str(&format!(" · 已访问 {} 次", r.uses));
                            }
                            if r.item_deleted {
                                meta.push_str(" · 作品已删除");
                            }
                            if r.expired {
                                meta.push_str(" · 已失效");
                            }
                            let thumb = if image_name.is_empty() {
                                view! { <div class="share-thumb-empty">"无预览"</div> }.into_any()
                            } else {
                                view! { <img src=src loading="lazy" alt=""/> }.into_any()
                            };
                            view! {
                                <div class="share-row">
                                    <div class="share-thumb">
                                        {thumb}
                                        {r.has_video.then(|| view! { <span class="badge play">"▶"</span> })}
                                    </div>
                                    <div class="share-main">
                                        <div class="share-head">
                                            <div class="share-title">{title}</div>
                                            <button class="btn danger" on:click=move |_| remove(id.clone())>"删除"</button>
                                        </div>
                                        <div class="muted small">
                                            {if image_name.is_empty() {
                                                "（文件名不可用）".to_string()
                                            } else {
                                                image_name.clone()
                                            }}
                                        </div>
                                        {if has_url {
                                            view! {
                                                <div class="share-link-row">
                                                    <div class="share-url">{copy_url.clone()}</div>
                                                    <button class="btn primary" on:click=move |_| {
                                                        if pages::copy_text(&copy_for_btn) {
                                                            toast(ctx, "分享链接已复制");
                                                        } else {
                                                            toast(ctx, "复制失败，请长按链接手动复制");
                                                        }
                                                    }>"复制链接"</button>
                                                </div>
                                            }.into_any()
                                        } else {
                                            view! {
                                                <div class="muted small">
                                                    "旧链接（升级前生成）未保存明文，已无法再次显示，只能删除。"
                                                </div>
                                            }.into_any()
                                        }}
                                        <div class="muted small">{meta}</div>
                                    </div>
                                </div>
                            }.into_any()
                        }).collect_view()}
                    </div>
                </div>
            </div>
        </div>
    }
}

/* ---------------- 全屏扫描识别（网页版） ---------------- */

thread_local! {
    /// 扫描层卸载时要执行的本地资源清理（定时器、history 监听）。
    /// 放到 thread_local 里，避免 on_cleanup 要求清理闭包实现 Send + Sync。
    static SCAN_CLEANUP: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

fn run_scan_cleanup() {
    if let Some(f) = SCAN_CLEANUP.with(|slot| slot.borrow_mut().take()) {
        f();
    }
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = "ARScanAddTargets")]
    fn ar_scan_add_targets(
        camera: &web_sys::HtmlVideoElement,
        container: &web_sys::HtmlElement,
        targets_json: &str,
    );
    #[wasm_bindgen(js_name = "ARScanStop")]
    fn ar_scan_stop();
    #[wasm_bindgen(js_name = "ARScanSetMuted")]
    fn ar_scan_set_muted(muted: bool);
    #[wasm_bindgen(js_name = "ARScanSetTorch")]
    fn ar_scan_set_torch(camera: &web_sys::HtmlVideoElement, on: bool) -> bool;
}

/// 全屏摄像头扫描：从服务端加载目标，使用 TraceAR 做识别与跟踪。
/// 默认隐藏所有控制层；长按画面显示控制层，再长按退出，浏览器返回也可退出。
#[component]
fn ScanOverlay(ctx: Ctx) -> impl IntoView {
    let video_ref = NodeRef::<html::Video>::new();
    let ar_ref = NodeRef::<html::Div>::new();
    let status = RwSignal::new(String::from("正在打开摄像头…"));
    let err = RwSignal::new(String::new());
    // 控制层默认隐藏；状态/错误固定显示在 scan-bottom，长按画面显示控制层。
    let ui_visible = RwSignal::new(false);
    let muted = RwSignal::new(true);
    let torch_on = RwSignal::new(false);

    let press_id: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
    let pushed = Rc::new(Cell::new(false));
    let closing = Rc::new(Cell::new(false));

    let close_manual: Rc<dyn Fn()> = {
        let pushed = pushed.clone();
        let closing = closing.clone();
        Rc::new(move || {
            if closing.replace(true) {
                return;
            }
            exit_scan_fullscreen();
            ctx.scan_open.set(false);
            if pushed.replace(false) {
                if let Ok(h) = window().history() {
                    let _ = h.back();
                }
            }
        })
    };

    let pop_cb: Rc<Closure<dyn FnMut(web_sys::Event)>> = {
        let pushed = pushed.clone();
        Rc::new(Closure::new(move |_| {
            if pushed.replace(false) {
                ctx.scan_open.set(false);
            }
        }))
    };

    let begin_press: Rc<dyn Fn()> = {
        let press_id = press_id.clone();
        Rc::new(move || {
            if press_id.get().is_some() {
                return;
            }
            let press_id_cb = press_id.clone();
            let cb = Closure::once_into_js(move || {
                press_id_cb.set(None);
                if ui_visible.get_untracked() {
                    ui_visible.set(false);
                } else {
                    ui_visible.set(true);
                }
            });
            if let Ok(id) = window().set_timeout_with_callback_and_timeout_and_arguments_0(
                cb.unchecked_ref(),
                800,
            ) {
                press_id.set(Some(id));
            }
        })
    };
    let cancel_press: Rc<dyn Fn()> = {
        let press_id = press_id.clone();
        Rc::new(move || {
            if let Some(id) = press_id.replace(None) {
                window().clear_timeout_with_handle(id);
            }
        })
    };

    let started = Rc::new(Cell::new(false));
    let pop_start = pop_cb.clone();
    Effect::new(move |_| {
        if started.replace(true) {
            return;
        }
        ar_scan_set_muted(true);
        if let Ok(h) = window().history() {
            if h.push_state_with_url(&JsValue::NULL, "", Some("#scan"))
                .is_ok()
            {
                pushed.set(true);
            }
        }
        let _ = window().add_event_listener_with_callback(
            "popstate",
            pop_start.as_js_value().unchecked_ref(),
        );
        // 摄像头交给 TraceAR（scan-tracear.js）自己打开：先开再关会双占有摄像头，
        // iOS 上尤其容易出现 NotReadableError。
        // 带视频的作品通常很少：全部加入目标队列，
        // 不再依赖 AI TopN 是否包含正确目标。
        let scan_ctx = ctx;
        spawn_local(async move {
            match api::get::<ScanTargetsResp>("/api/v1/scan/targets").await {
                Ok(r) => {
                    if scan_ctx.scan_open.get_untracked() {
                        if r.targets.is_empty() {
                            status.set("目标库还没有可扫描的作品，请先上传带视频的作品".into());
                            ui_visible.set(true);
                        } else {
                            let n = r.targets.len();
                            let total = r.total.max(n as i64);
                            status.set(if r.truncated || total > n as i64 {
                                format!("目标较多，仅加载前 {n} 个（共 {total} 个）")
                            } else {
                                format!("已加载 {n} 个扫描目标")
                            });
                            if let (Some(stage), Some(cam)) =
                                (ar_ref.get_untracked(), video_ref.get_untracked())
                            {
                                if let Ok(json) = serde_json::to_string(&r.targets) {
                                    ar_scan_add_targets(&cam, &stage, &json);
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    if scan_ctx.scan_open.get_untracked() {
                        status.set("目标加载失败".into());
                        err.set(format!("目标加载失败：{}", e.message));
                        ui_visible.set(true);
                    }
                }
            }
        });
    });

    {
        let cancel_cleanup = cancel_press.clone();
        let pop_cleanup = pop_cb.clone();
        let video_cleanup = video_ref;
        SCAN_CLEANUP.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                cancel_cleanup();
                if let Some(v) = video_cleanup.get_untracked() {
                    ar_scan_set_torch(&v, false);
                }
                ar_scan_stop();
                let _ = window().remove_event_listener_with_callback(
                    "popstate",
                    pop_cleanup.as_js_value().unchecked_ref(),
                );
            }));
        });
    }
    on_cleanup(move || {
        run_scan_cleanup();
        exit_scan_fullscreen();
    });

    let cancel_up = cancel_press.clone();
    let cancel_leave = cancel_press.clone();
    let cancel_cancel = cancel_press.clone();
    view! {
        <div class="scan-overlay" class:scan-ui-hidden=move || !ui_visible.get()>
            <video node_ref=video_ref class="scan-video" autoplay=true muted=true playsinline=true
                on:contextmenu=|ev: web_sys::MouseEvent| ev.prevent_default()></video>

            <div class="scan-shade"
                on:pointerdown=move |_ev: web_sys::PointerEvent| begin_press()
                on:pointerup=move |_ev: web_sys::PointerEvent| cancel_up()
                on:pointerleave=move |_ev: web_sys::PointerEvent| cancel_leave()
                on:pointercancel=move |_ev: web_sys::PointerEvent| cancel_cancel()
                on:contextmenu=|ev: web_sys::MouseEvent| ev.prevent_default()></div>

            <div class="scan-ar" node_ref=ar_ref></div>

            <header class="scan-top">
                <div class="scan-actions">
                    <button class="scan-flash" class:on=move || torch_on.get() type="button"
                        title=move || if torch_on.get() { "关闭闪光灯" } else { "打开闪光灯" }
                        aria-label=move || if torch_on.get() { "关闭闪光灯" } else { "打开闪光灯" }
                        on:click=move |_| {
                            let next = !torch_on.get_untracked();
                            if let Some(v) = video_ref.get_untracked() {
                                if ar_scan_set_torch(&v, next) {
                                    torch_on.set(next);
                                }
                            }
                        }>
                        {move || if torch_on.get() {
                            view! {
                                <svg viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.2">
                                    <path d="M13 2L4 14h6l-1 8 9-12h-6l1-8z"/>
                                </svg>
                            }.into_any()
                        } else {
                            view! {
                                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
                                    <path d="M13 2L4 14h6l-1 8 9-12h-6l1-8z"/>
                                </svg>
                            }.into_any()
                        }}
                    </button>
                    <button class="scan-mute" type="button"
                        title=move || if muted.get() { "取消静音" } else { "静音" }
                        aria-label=move || if muted.get() { "取消静音" } else { "静音" }
                        on:click=move |_| {
                            let next = !muted.get_untracked();
                            muted.set(next);
                            ar_scan_set_muted(next);
                        }>
                        {move || if muted.get() {
                            view! {
                                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
                                    <path d="M4 9v6h4l5 4V5L8 9H4z"/>
                                    <path d="M17 9l4 6M21 9l-4 6"/>
                                </svg>
                            }.into_any()
                        } else {
                            view! {
                                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
                                    <path d="M4 9v6h4l5 4V5L8 9H4z"/>
                                    <path d="M17 9a4 4 0 010 6M19.5 6.5a8 8 0 010 11"/>
                                </svg>
                            }.into_any()
                        }}
                    </button>
                    <button class="scan-close" type="button" aria-label="退出扫描"
                        on:click=move |_| close_manual()>"×"</button>
                </div>
            </header>

            <div class="scan-bottom">
                {move || (!err.get().is_empty()).then(|| view! {
                    <div id="scan-err" class="scan-err">{move || err.get()}</div>
                })}
                <div class="scan-ai-info">"TraceAR 图像跟踪 · 长按画面显示控制层"</div>
                <div id="scan-status" class="scan-status">{move || status.get()}</div>
                <div id="scan-ar-status" class="scan-ar-status"></div>
                <div id="scan-buffer" class="scan-buffer"></div>
            </div>
        </div>
    }
}
