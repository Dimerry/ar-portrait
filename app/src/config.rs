use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub data_dir: PathBuf,
    /// 边框字体目录；默认 /app/fonts，本地运行可用 AR_FONT_DIR 指到仓库内。
    pub font_dir: PathBuf,
    pub public_url: Option<String>,
    pub session_days: i64,
    pub max_upload_mb: u64,
    pub transcode_concurrency: usize,
    /// 打印后端：cups（默认，走 lp 子进程）| raw（仅探活/应急）
    pub print_backend: String,
    /// 默认打印机 IP，空表示只入队不真打
    pub printer_host: Option<String>,
    /// 默认纸张：4x6 | A4 | 5x7
    pub print_media_default: String,
    pub db_pool: u32,
    pub db_cache_mb: i64,
    pub trust_proxy: bool,
    pub log_json: bool,
    /// 内置 HTTPS：证书链（PEM）与私钥（PEM）路径。两者同时给出才启用。
    /// 启用后由本进程终结 TLS，不再依赖反向代理；与反代并存时留空即可。
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    /// HTTPS 监听端口（内置 TLS；默认 8091，与 HTTP 8090 同时监听）
    pub tls_port: u16,
    /// 可选：额外监听一个明文端口，把所有请求 308 跳到 HTTPS
    pub tls_redirect_port: Option<u16>,
    /// 建 CUPS 队列时使用的 PPD/驱动型号（lpadmin -m），空则用 raw
    pub print_ppd_model: Option<String>,
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_bool(key: &str, default: bool) -> bool {
    std::env::var(key)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(default)
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let data_dir =
            PathBuf::from(std::env::var("AR_DATA_DIR").unwrap_or_else(|_| "/data".into()));
        // 证书/私钥默认放数据目录，Web 系统页上传后重启即可启用；
        // 仍可用 AR_TLS_CERT / AR_TLS_KEY 指向别的路径。
        let default_cert = data_dir.join("tls").join("cert.pem");
        let default_key = data_dir.join("tls").join("key.pem");
        let cfg = Self {
            port: env_u64("AR_PORT", 8090) as u16,
            data_dir,
            font_dir: env_path("AR_FONT_DIR")
                .unwrap_or_else(|| PathBuf::from("/app/fonts")),
            public_url: std::env::var("AR_PUBLIC_URL")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            session_days: env_u64("AR_SESSION_DAYS", 30) as i64,
            max_upload_mb: env_u64("AR_MAX_UPLOAD_MB", 1024),
            transcode_concurrency: env_u64("AR_TRANSCODE_CONCURRENCY", 4) as usize,
            print_backend: std::env::var("AR_PRINT_BACKEND")
                .ok()
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| matches!(v.as_str(), "cups" | "raw"))
                .unwrap_or_else(|| "cups".into()),
            printer_host: std::env::var("AR_PRINTER_HOST")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            print_media_default: std::env::var("AR_PRINT_MEDIA_DEFAULT")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "4x6".into()),
            db_pool: env_u64("AR_DB_POOL", 24) as u32,
            db_cache_mb: env_u64("AR_DB_CACHE_MB", 64) as i64,
            trust_proxy: env_bool("AR_TRUST_PROXY", false),
            log_json: std::env::var("AR_LOG_FORMAT")
                .map(|v| v != "pretty")
                .unwrap_or(true),
            tls_cert: Some(env_path("AR_TLS_CERT").unwrap_or(default_cert)),
            tls_key: Some(env_path("AR_TLS_KEY").unwrap_or(default_key)),
            tls_port: env_u64("AR_TLS_PORT", 8091) as u16,
            tls_redirect_port: std::env::var("AR_TLS_REDIRECT_PORT")
                .ok()
                .and_then(|v| v.trim().parse::<u16>().ok())
                .filter(|p| *p > 0),
            print_ppd_model: std::env::var("AR_PRINT_PPD_MODEL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
        };
        if cfg.tls_port == cfg.port {
            anyhow::bail!("AR_TLS_PORT 不能与 AR_PORT 相同");
        }
        if cfg.tls_redirect_port == Some(cfg.port) || cfg.tls_redirect_port == Some(cfg.tls_port) {
            anyhow::bail!("AR_TLS_REDIRECT_PORT 不能与 HTTP/HTTPS 端口相同");
        }
        Ok(cfg)
    }

    /// 是否启用内置 HTTPS：证书和私钥文件都实际存在才启用。
    /// 这样 Web 上传证书后重启即生效，删除文件即回到纯 HTTP。
    pub fn tls_enabled(&self) -> bool {
        match (&self.tls_cert, &self.tls_key) {
            (Some(c), Some(k)) => c.is_file() && k.is_file(),
            _ => false,
        }
    }

    /// 生成分享链接与二维码的基地址，去掉尾部斜杠，避免拼出双斜杠
    pub fn base_url(&self) -> String {
        self.public_url
            .as_deref()
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .unwrap_or_else(|| {
                if self.tls_enabled() {
                    format!("https://127.0.0.1:{}", self.tls_port)
                } else {
                    format!("http://127.0.0.1:{}", self.port)
                }
            })
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("ar-portrait.db")
    }

    pub fn media_dir(&self) -> PathBuf {
        self.data_dir.join("media")
    }

    pub fn lib_dir(&self) -> PathBuf {
        self.data_dir.join("lib")
    }

    pub fn releases_dir(&self) -> PathBuf {
        self.data_dir.join("releases")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }
}
