//! 数据模型：字段与后端 `serde(rename_all = "camelCase")` 对齐

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub role: String,
}

impl User {
    pub fn name(&self) -> String {
        self.display_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.username.clone())
    }
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthResp {
    pub user: User,
    #[serde(default)]
    pub csrf_token: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    #[serde(default)]
    pub owner_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub note: String,
    pub image_name: String,
    #[serde(default)]
    pub video_name: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub size_bytes: i64,
    #[serde(default)]
    pub width: Option<i64>,
    #[serde(default)]
    pub height: Option<i64>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub deleted_at: Option<String>,
    /// 详情接口返回的有效权限；列表接口缺省。
    #[serde(default)]
    pub can_edit: Option<bool>,
    #[serde(default)]
    pub can_print: Option<bool>,
    #[serde(default)]
    pub can_share: Option<bool>,
    #[serde(default)]
    pub can_delete: Option<bool>,
}

impl Item {
    pub fn display_title(&self) -> String {
        if self.title.trim().is_empty() {
            "未命名作品".to_string()
        } else {
            self.title.clone()
        }
    }
    pub fn is_ready(&self) -> bool {
        self.status == "ready"
    }
    pub fn may_edit(&self) -> bool {
        self.can_edit.unwrap_or(false)
    }
    pub fn may_print(&self) -> bool {
        self.can_print.unwrap_or(false)
    }
    pub fn may_share(&self) -> bool {
        self.can_share.unwrap_or(false)
    }
    pub fn may_delete(&self) -> bool {
        self.can_delete.unwrap_or(false)
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ListResp {
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub total: i64,
}

/// On-demand duplicate scan result: exact groups first, similar groups below.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DuplicatesResp {
    #[serde(default)]
    pub exact: Vec<Vec<Item>>,
    #[serde(default)]
    pub similar: Vec<Vec<Item>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub trashed: i64,
    #[serde(default)]
    pub trashed_bytes: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadResp {
    pub file_name: String,
    #[serde(default)]
    pub sha256: Option<String>,
    /// 动态照片（HEIC/JPEG 内嵌 MP4）由服务端抽出的视频文件名
    #[serde(default)]
    pub video_file_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateItemReq {
    pub title: Option<String>,
    pub note: Option<String>,
    pub image_name: String,
    pub video_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// 每张源照片的打印微调（旋转 / 缩放 / 平移）；同一张照片的多个副本共用。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PhotoTransform {
    /// None = 自动（横版转竖版）；0/90/180/270 为手动角度
    #[serde(default)]
    pub rotate: Option<i64>,
    #[serde(default = "one_f64")]
    pub scale: f64,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

fn one_f64() -> f64 {
    1.0
}

impl Default for PhotoTransform {
    fn default() -> Self {
        Self { rotate: None, scale: 1.0, x: 0.0, y: 0.0 }
    }
}

impl PhotoTransform {
    pub fn sanitized(&self) -> Self {
        Self {
            rotate: self.rotate.filter(|r| matches!(r, 0 | 90 | 180 | 270)),
            scale: self.scale.clamp(0.5, 2.5),
            x: self.x.clamp(-1.0, 1.0),
            y: self.y.clamp(-1.0, 1.0),
        }
    }
}

/// 预览/编辑弹窗里的源照片
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintItemMeta {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub image_name: String,
}

/// 打开打印预览弹窗的上下文：新建（job_id=None）或编辑队列任务
#[derive(Clone, Debug, Default)]
pub struct PrintDraft {
    pub job_id: Option<String>,
    /// photo | sheet | idphoto
    pub mode: String,
    pub items: Vec<PrintItemMeta>,
    pub copies: i64,
    pub paper: String,
    pub printer_id: Option<String>,
    pub id_size: String,
    pub note: String,
    /// 页边距（毫米）：0 = 无边距，3 = 四周 3mm
    pub margin_mm: i64,
    pub quality: String,
    pub color_mode: String,
    pub media_type: String,
    pub border_custom: bool,
    pub border_text: String,
    pub border_font: String,
    pub border_size: i64,
    pub transforms: Vec<PhotoTransform>,
}


#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotLayout {
    pub image: usize,
    pub x: i64,
    pub y: i64,
    pub w: u32,
    pub h: u32,
    #[serde(default)]
    pub auto_rotate: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorderMeta {}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BorderFont {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutResp {
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub border: Option<BorderMeta>,
    #[serde(default)]
    pub slots: Vec<SlotLayout>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDetail {
    pub id: String,
    pub variant: String,
    #[serde(default)]
    pub copies: i64,
    #[serde(default)]
    pub paper: Option<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub printer_id: Option<String>,
    #[serde(default)]
    pub id_size: Option<String>,
    #[serde(default)]
    pub margin_mm: i64,
    #[serde(default = "default_quality")]
    pub quality: String,
    #[serde(default = "default_color_mode")]
    pub color_mode: String,
    #[serde(default = "default_media_type")]
    pub media_type: String,
    #[serde(default)]
    pub border_custom: bool,
    #[serde(default)]
    pub border_text: String,
    #[serde(default = "default_border_font")]
    pub border_font: String,
    #[serde(default = "default_border_size")]
    pub border_size: i64,
    #[serde(default)]
    pub items: Vec<PrintItemMeta>,
    #[serde(default)]
    pub transforms: Vec<PhotoTransform>,
}

fn default_quality() -> String {
    "normal".into()
}
fn default_color_mode() -> String {
    "color".into()
}
fn default_media_type() -> String {
    "plain".into()
}
fn default_border_font() -> String {
    "genyo".into()
}
fn default_border_size() -> i64 {
    12
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaTypeCap {
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterCaps {
    #[serde(default)]
    pub available: bool,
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

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrintJob {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub image_name: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub copies: i64,
    #[serde(default)]
    pub paper: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub approved: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub sheet_count: Option<i64>,
    #[serde(default)]
    pub printer_id: Option<String>,
    #[serde(default)]
    pub printer_name: Option<String>,
    /// 证件照规格：1 / 2 / mixed
    #[serde(default)]
    pub id_size: Option<String>,
    #[serde(default)]
    pub id_count_1: Option<i64>,
    #[serde(default)]
    pub id_count_2: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScannedPrinter {
    pub host: String,
    pub port: i64,
    pub protocol: String,
    pub name: String,
    pub uri: String,
    #[serde(default)]
    pub added: bool,
    #[serde(default)]
    pub raw: bool,
    #[serde(default)]
    pub ipp: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScanResp {
    #[serde(default)]
    pub found: Vec<ScannedPrinter>,
    #[serde(default)]
    pub scanned: i64,
    #[serde(default)]
    pub prefixes: Vec<String>,
    #[serde(default)]
    pub elapsed_ms: i64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct JobsResp {
    #[serde(default)]
    pub jobs: Vec<PrintJob>,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub printer_configured: bool,
    #[serde(default)]
    pub backend: Option<String>,
}

impl PrintJob {
    pub fn status_text(&self) -> &'static str {
        match self.status.as_str() {
            "queued" if !self.approved => "待放行",
            "queued" => "排队中",
            "submitted" => "已提交",
            "printing" => "打印中",
            "done" => "已完成",
            "failed" => "失败",
            "canceled" => "已取消",
            _ => "未知",
        }
    }
    pub fn label(&self) -> String {
        match self.variant.as_deref() {
            Some("sheet") => format!("拼版 · {} 张作品", self.sheet_count.unwrap_or(0)),
            Some("idphoto") => {
                let c1 = self.id_count_1.unwrap_or(0);
                let c2 = self.id_count_2.unwrap_or(0);
                let n = self.sheet_count.unwrap_or(0);
                let who = if n > 1 { format!(" · {n} 张照片") } else { String::new() };
                match self.id_size.as_deref() {
                    Some("2") => format!("证件照 · 2寸×{c2}{who}"),
                    Some("mixed") => format!("证件照 · 混合 {c1}×1寸 + {c2}×2寸{who}"),
                    _ => format!("证件照 · 1寸×{c1}{who}"),
                }
            }
            _ => self.title.clone().unwrap_or_else(|| "（已删除作品）".into()),
        }
    }
}

/* ---------------- 运维 / 用户 / 分享 ---------------- */

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub files: i64,
    #[serde(default)]
    pub bytes: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobCounts {
    #[serde(default)]
    pub queued: i64,
    #[serde(default)]
    pub failed: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageResp {
    #[serde(default)]
    pub media: Usage,
    #[serde(default)]
    pub derived: Usage,
    #[serde(default)]
    pub database: Usage,
    #[serde(default)]
    pub total_bytes: i64,
    #[serde(default)]
    pub print_jobs: JobCounts,
    #[serde(default)]
    pub container_limit_bytes: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupResp {
    #[serde(default)]
    pub removed: i64,
    #[serde(default)]
    pub freed_bytes: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareResp {
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub url: String,
}

/// 相册「分享链接管理」的一行：作品信息 + 可复制的链接。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ShareLinkRow {
    pub id: String,
    pub item_id: String,
    pub title: String,
    pub image_name: String,
    pub has_video: bool,
    /// 旧链接没有保存明文 token，这里为 None（不可再次显示，只能删除）
    pub url: Option<String>,
    pub expires_at: String,
    pub max_uses: i64,
    pub uses: i64,
    pub created_at: String,
    pub expired: bool,
    pub item_deleted: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ShareListResp {
    pub shares: Vec<ShareLinkRow>,
    #[serde(default)]
    pub total: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRow {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub disabled: i64,
    #[serde(default)]
    pub items: i64,
    #[serde(default)]
    pub families: i64,
}

/* ---------------- 邀请注册 ---------------- */

/// 创建成功后弹层用：明文链接只出现这一次
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InviteCreated {
    pub id: String,
    pub token: String,
    pub url: String,
    pub expires_at: String,
}

/// 系统页邀请列表：status = active / used / expired
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InviteRow {
    pub id: String,
    pub hint: String,
    pub created_at: String,
    pub expires_at: String,
    pub status: String,
    pub used_by_username: String,
    pub used_at: Option<String>,
}

/// 注册页打开时校验链接得到的状态（不包含注册用户名，那属于管理员列表）
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InviteInfo {
    pub status: String,
    pub expires_at: String,
    pub message: String,
}

/* ---------------- 扫描目标 ---------------- */

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScanTarget {
    pub id: String,
    pub title: String,
    pub image_url: String,
    pub video_url: String,
    /// 服务端预编译的 TraceAR marker（.tracear）；旧服务端无此字段时前端回退浏览器编译。
    #[serde(default)]
    pub marker_url: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScanTargetsResp {
    pub ok: bool,
    #[serde(default)]
    pub targets: Vec<ScanTarget>,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub truncated: bool,
}

impl StorageResp {
    /// 已用占容器上限的百分比，无上限时按 2TB 估算
    pub fn percent(&self) -> f64 {
        let cap = self.container_limit_bytes.unwrap_or(2 * 1024 * 1024 * 1024 * 1024) as f64;
        if cap <= 0.0 { return 0.0; }
        (self.total_bytes as f64 / cap * 100.0).min(100.0)
    }
}


/* ---------------- 打印机 / 运维 / 家庭 ---------------- */

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Printer {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: i64,
    pub protocol: String,
    pub is_default: bool,
    pub uri: String,
    pub last_status: Option<String>,
    pub last_seen_at: Option<String>,
    /// 连接检测得到的型号（IPP printer-make-and-model / 网页标题）
    pub model: Option<String>,
    /// IPP printer-state：idle / processing / stopped
    pub state: Option<String>,
    pub state_text: String,
    pub state_reasons: Option<String>,
    pub jobs: i64,
}

impl Printer {
    pub fn status_text(&self) -> &'static str {
        match self.last_status.as_deref() {
            Some("reachable") => "可达",
            Some("unreachable") => "不可达",
            _ => "未探测",
        }
    }
    pub fn addr(&self) -> String {
        // 普通成员的列表接口会清空 host：不要拼出误导性的 ":631"。
        if self.host.trim().is_empty() {
            String::new()
        } else if self.host.contains("://") {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
    /// 状态标签：优先显示 IPP 状态（空闲/打印中/已停止），否则用可达性
    pub fn state_label(&self) -> String {
        if !self.state_text.trim().is_empty() {
            self.state_text.clone()
        } else {
            self.status_text().to_string()
        }
    }
    pub fn state_class(&self) -> &'static str {
        match self.state.as_deref() {
            Some("idle") => "ok",
            Some("processing") => "blue",
            Some("stopped") => "bad",
            _ => match self.last_status.as_deref() {
                Some("reachable") => "ok",
                Some("unreachable") => "bad",
                _ => "",
            },
        }
    }
    pub fn model_label(&self) -> String {
        self.model.clone().unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrintersResp {
    pub printers: Vec<Printer>,
    pub default_id: Option<String>,
    pub backend: String,
    /// 后端未配置 AR_PRINTER_HOST 时为 null；不能写成 String，否则整个列表反序列化失败
    pub env_host: Option<String>,
    pub default_media: String,
    pub default_paper_ready: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProbeResp {
    pub ok: bool,
    pub address: String,
    pub status: String,
    pub message: String,
    pub detected: DetectedPrinter,
}

/// 连接检测结果：型号、状态、提示
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DetectedPrinter {
    pub reachable: bool,
    pub address: String,
    pub latency_ms: u64,
    pub name: Option<String>,
    pub model: Option<String>,
    pub state: Option<String>,
    pub state_text: String,
    pub state_reasons: Option<String>,
    pub accepting_jobs: Option<bool>,
    pub formats: Vec<String>,
    pub source: Option<String>,
    pub open_ports: Vec<u16>,
    pub hints: Vec<String>,
    pub message: String,
}

impl DetectedPrinter {
    pub fn title(&self) -> String {
        self.model
            .clone()
            .or_else(|| self.name.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.address.clone())
    }
}

/// `POST /api/v1/printers/connect`：检测成功才会落库
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConnectResp {
    pub ok: bool,
    pub address: String,
    pub message: String,
    pub printer: Option<Printer>,
    pub detected: DetectedPrinter,
}


#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OverviewCounts {
    pub users: i64,
    pub disabled_users: i64,
    pub items: i64,
    pub families: i64,
    pub shares: i64,
    pub sessions: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemOverview {
    pub version: String,
    pub uptime_seconds: i64,
    pub counts: OverviewCounts,
    pub db_bytes: i64,
    pub data_dir: String,
    pub media_dir: String,
    pub print_backend: String,
    pub backups: Usage,
}

impl SystemOverview {
    pub fn uptime_text(&self) -> String {
        let s = self.uptime_seconds.max(0);
        let d = s / 86400;
        let h = (s % 86400) / 3600;
        let m = (s % 3600) / 60;
        if d > 0 {
            format!("{d} 天 {h} 小时")
        } else if h > 0 {
            format!("{h} 小时 {m} 分")
        } else {
            format!("{m} 分钟")
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IntegrityResp {
    pub quick_check: String,
    pub ok: bool,
    pub foreign_key_issues: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VacuumResp {
    pub before_bytes: i64,
    pub after_bytes: i64,
    pub saved_bytes: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrintDefaults {
    pub print_media_default: String,
    pub print_margin_mm: i64,
    pub print_quality: String,
    pub print_color_mode: String,
    pub print_media_type: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsResp {
    pub print_media_default: String,
    pub print_margin_mm: i64,
    pub print_quality: String,
    pub print_color_mode: String,
    pub print_media_type: String,
    pub cleanup_keep_days: i64,
    pub print_backend: String,
    pub upload_limit_mb: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkResp {
    pub http_port: i64,
    pub https_port: i64,
    pub https_active: bool,
    pub https_configured: bool,
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
    pub cert_present: bool,
    pub key_present: bool,
    pub public_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupRow {
    pub name: String,
    pub bytes: i64,
    pub modified_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupsResp {
    pub backups: Vec<BackupRow>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Family {
    pub id: String,
    pub name: String,
    pub owner_id: String,
    pub role: String,
    pub member_count: i64,
    pub item_count: i64,
    pub created_at: String,
}

impl Family {
    pub fn role_text(&self) -> &'static str {
        match self.role.as_str() {
            "owner" => "创建者",
            "editor" => "可编辑",
            "viewer" => "只读",
            "admin" => "管理员",
            _ => "成员",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FamilyMember {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub joined_at: String,
}

impl FamilyMember {
    pub fn name(&self) -> String {
        if self.display_name.trim().is_empty() {
            self.username.clone()
        } else {
            self.display_name.clone()
        }
    }
}
