//! 转码流水线：DB 驱动的作业队列（可重启续跑）
//!
//! 作业种类：
//! - `transcode`：把上传的原视频统一转成 H.264/AAC + faststart 的 MP4，并回填时长/分辨率
//! - `probe`：只读取媒体元信息（无视频时的图片尺寸）
//!
//! 设计取舍：不用内存 channel，直接以 `jobs` 表为队列，进程重启后未完成任务仍可被接管；
//! 领取任务用 `UPDATE ... WHERE status='queued'` 的受影响行数判胜，避免多 worker 重复消费。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::io::AsyncReadExt;

use crate::error::now;
use crate::AppState;

const POLL_IDLE: Duration = Duration::from_millis(1200);

pub fn spawn_workers(st: AppState, n: usize) {
    let n = n.max(1);
    for idx in 0..n {
        let st = st.clone();
        tokio::spawn(async move {
            tracing::info!(worker = idx, "transcode worker started");
            loop {
                match claim(&st.pool).await {
                    Ok(Some(job)) => {
                        if let Err(e) = run_job(&st, &job).await {
                            tracing::error!(job = %job.id, kind = %job.kind, error = %e, "job failed");
                            let _ = sqlx::query(
                                "UPDATE jobs SET status='failed', error=?2, finished_at=?3 WHERE id=?1",
                            )
                            .bind(&job.id)
                            .bind(e.to_string())
                            .bind(now())
                            .execute(&st.pool)
                            .await;

                            // 转码失败：回退到原始文件，状态置回 ready，避免一直卡在「处理中」
                            if job.kind == "transcode" {
                                if let Ok(p) = serde_json::from_str::<Value>(&job.payload) {
                                    if let Some(item_id) = p.get("itemId").and_then(|v| v.as_str())
                                    {
                                        let expected = p.get("source").and_then(|v| v.as_str());
                                        // 只有失败任务仍是当前源文件时才回退状态；
                                        // 已被新视频替换的旧任务失败，不能把新任务的状态改掉。
                                        let sql = if expected.is_some() {
                                            "UPDATE items SET status='ready', updated_at=?2 \
                                             WHERE id=?1 AND status='processing' \
                                             AND video_name IS NOT NULL AND original_video_name=?3"
                                        } else {
                                            "UPDATE items SET status='ready', updated_at=?2 \
                                             WHERE id=?1 AND status='processing' \
                                             AND video_name IS NOT NULL"
                                        };
                                        let mut q = sqlx::query(sql).bind(item_id).bind(now());
                                        if let Some(source) = expected {
                                            q = q.bind(source);
                                        }
                                        let _ = q.execute(&st.pool).await;
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => tokio::time::sleep(POLL_IDLE).await,
                    Err(e) => {
                        tracing::error!(error = %e, "claim job failed");
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                }
            }
        });
    }
}

struct Job {
    id: String,
    kind: String,
    payload: String,
}

async fn claim(pool: &SqlitePool) -> sqlx::Result<Option<Job>> {
    loop {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT id, kind, payload FROM jobs WHERE status='queued' ORDER BY created_at LIMIT 1",
        )
        .fetch_optional(pool)
        .await?;

        let Some((id, kind, payload)) = row else {
            return Ok(None);
        };

        let res = sqlx::query(
            "UPDATE jobs SET status='running', started_at=?2, progress=1 WHERE id=?1 AND status='queued'",
        )
        .bind(&id)
        .bind(now())
        .execute(pool)
        .await?;

        if res.rows_affected() == 1 {
            return Ok(Some(Job { id, kind, payload }));
        }
        // 被别的 worker 抢走，继续找下一个
    }
}

pub async fn enqueue(
    pool: &SqlitePool,
    kind: &str,
    payload: Value,
    created_by: Option<&str>,
) -> sqlx::Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO jobs (id, kind, status, payload, created_by, created_at) VALUES (?1,?2,'queued',?3,?4,?5)",
    )
    .bind(&id)
    .bind(kind)
    .bind(payload.to_string())
    .bind(created_by)
    .bind(now())
    .execute(pool)
    .await?;
    Ok(id)
}

async fn set_progress(pool: &SqlitePool, job_id: &str, p: i64) {
    let _ = sqlx::query("UPDATE jobs SET progress=?2 WHERE id=?1")
        .bind(job_id)
        .bind(p)
        .execute(pool)
        .await;
}

async fn finish(pool: &SqlitePool, job_id: &str, result: Value) {
    let _ = sqlx::query(
        "UPDATE jobs SET status='done', progress=100, result=?2, finished_at=?3 WHERE id=?1",
    )
    .bind(job_id)
    .bind(result.to_string())
    .bind(now())
    .execute(pool)
    .await;
}

async fn run_job(st: &AppState, job: &Job) -> anyhow::Result<()> {
    let payload: Value = serde_json::from_str(&job.payload).unwrap_or(json!({}));
    let item_id = payload
        .get("itemId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("payload 缺少 itemId"))?
        .to_string();

    let expected_original = payload
        .get("source")
        .and_then(|v| v.as_str())
        .map(|v| v.to_string());
    match job.kind.as_str() {
        "transcode" => transcode_item(st, &job.id, &item_id, expected_original.as_deref()).await,
        "probe" => probe_item(st, &job.id, &item_id).await,
        other => anyhow::bail!("未知作业类型 {other}"),
    }
}

struct Row {
    image_name: String,
    video_name: Option<String>,
    original_video_name: Option<String>,
}

async fn load_row(pool: &SqlitePool, item_id: &str) -> anyhow::Result<Row> {
    let row: Option<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT image_name, video_name, original_video_name FROM items WHERE id=?1")
            .bind(item_id)
            .fetch_optional(pool)
            .await?;
    let (image_name, video_name, original_video_name) =
        row.ok_or_else(|| anyhow::anyhow!("记录不存在：{item_id}"))?;
    Ok(Row {
        image_name,
        video_name,
        original_video_name,
    })
}

/// 转码主流程：原视频 → H.264/AAC MP4，抽帧做封面，回填元信息
async fn transcode_item(
    st: &AppState,
    job_id: &str,
    item_id: &str,
    expected_original: Option<&str>,
) -> anyhow::Result<()> {
    let row = load_row(&st.pool, item_id).await?;
    let media = st.cfg.media_dir();

    let source_name = match row.original_video_name.clone().or(row.video_name.clone()) {
        Some(v) => v,
        None => {
            // 没有视频：只探测图片尺寸
            drop(row);
            return probe_item(st, job_id, item_id).await;
        }
    };

    // 任务入队时记录它要转的源文件。若期间用户又替换了视频，完成时条件更新会
    // 失败，旧任务只清理自己的输出，不覆盖新视频。
    let expected = expected_original
        .map(|s| s.to_string())
        .or_else(|| row.original_video_name.clone())
        .unwrap_or_else(|| source_name.clone());
    let src = media.join(&source_name);
    if !src.exists() {
        anyhow::bail!("源文件缺失：{source_name}");
    }
    set_progress(&st.pool, job_id, 10).await;

    let out_name = format!("{}.mp4", uuid::Uuid::new_v4());
    let out = media.join(&out_name);
    let tmp = st
        .cfg
        .tmp_dir()
        .join(format!("tc-{}.mp4", uuid::Uuid::new_v4()));

    // 动态照片的主图可能靠 EXIF Orientation 转正（竖版），而内嵌视频仍是横版。
    // 视频方向和主图不一致时，按主图 EXIF 角度把视频转正，否则播放/打印时视频会横躺。
    let image_probe = probe_media(&media.join(&row.image_name))
        .await
        .unwrap_or_default();
    let video_probe = probe_media(&src).await.unwrap_or_default();
    let hdr = video_probe.hdr;
    let mut vf = if hdr {
        // BT.2020/HLG -> BT.709 SDR；npl=100 对应 100 nit 参考白。
        "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p,scale=trunc(iw/2)*2:trunc(ih/2)*2"
            .to_string()
    } else {
        "scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string()
    };
    if let (Some(iw), Some(ih), Some(vw), Some(vh)) = (
        image_probe.width,
        image_probe.height,
        video_probe.width,
        video_probe.height,
    ) {
        // ffmpeg 默认会按视频 rotation 元数据自动转正；有旋转标记时不能再手写
        // transpose，否则会转两次（现场表现为视频侧躺 90°）。
        let video_rotation = video_probe.rotation.unwrap_or(0).rem_euclid(360);
        let auto_rotated = video_rotation == 90 || video_rotation == 270;
        if ih > iw && vw > vh && !auto_rotated {
            // 无 EXIF 的竖拍动态照片，主图已经是正的，内嵌视频仍按传感器横版
            // 存储；这类机器需要逆时针转正（transpose=2）。有 EXIF 则按 EXIF 走。
            let transpose = match image_probe.orientation {
                Some(8) => "transpose=2,",
                Some(3) => "hflip,vflip,",
                Some(6) => "transpose=1,",
                _ => "transpose=2,",
            };
            vf = format!("{transpose}{vf}");
        }
    }

    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        src.to_string_lossy().into_owned(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a:0?".into(),
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "veryfast".into(),
        "-crf".into(),
        "23".into(),
        "-profile:v".into(),
        "high".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-vf".into(),
        vf,
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "128k".into(),
        "-movflags".into(),
        "+faststart".into(),
    ];
    if hdr {
        // tone mapping 后显式标 SDR，避免容器残留 BT.2020/HLG 标签。
        args.extend([
            "-color_primaries".into(), "bt709".into(),
            "-color_trc".into(), "bt709".into(),
            "-colorspace".into(), "bt709".into(),
        ]);
    }
    args.push(tmp.to_string_lossy().into_owned());

    let out_str = match run_ffmpeg(&args).await {
        Ok(s) => s,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
    };
    if !out_str.trim().is_empty() {
        tracing::debug!(stderr = %out_str, "ffmpeg warned");
    }
    set_progress(&st.pool, job_id, 70).await;

    let probe = probe_media(&tmp).await.unwrap_or_default();
    if let Err(e) = tokio::fs::rename(&tmp, &out).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }

    // 条件更新：只有 original_video_name 仍是本任务入队时的源文件才允许覆盖。
    // 用户已替换视频时这里返回 0 行，旧任务的输出直接丢弃，不能把新视频盖掉。
    let updated = sqlx::query(
        // 只更新视频时长，绝不能用视频宽高覆盖 items.width/height：
        // 动态照片的主图与视频方向可以不同，打印方向必须以主图原图为准。
        "UPDATE items SET video_name=?2, original_video_name=NULL, status='ready', \
         duration_ms=COALESCE(?3, duration_ms), updated_at=?4 \
         WHERE id=?1 AND status='processing' AND original_video_name=?5",
    )
    .bind(item_id)
    .bind(&out_name)
    .bind(probe.duration_ms)
    .bind(now())
    .bind(&expected)
    .execute(&st.pool)
    .await?
    .rows_affected();

    if updated == 0 {
        let _ = tokio::fs::remove_file(&out).await;
        let _ = tokio::fs::remove_file(&tmp).await;
        finish(
            &st.pool,
            job_id,
            json!({ "itemId": item_id, "stale": true }),
        )
        .await;
        tracing::info!(item = %item_id, job = %job_id, "丢弃过期转码结果");
        return Ok(());
    }

    // 转码成功后再删旧的原片，失败仍可重试；只有条件更新成功才删，
    // 避免旧任务删掉新任务正在使用的源文件。
    if let Some(old) = row.original_video_name.as_ref().or(row.video_name.as_ref()) {
        if old != &out_name && old != &row.image_name {
            let _ = tokio::fs::remove_file(media.join(old)).await;
        }
    }
    let _ = std::fs::remove_file(&tmp);

    set_progress(&st.pool, job_id, 95).await;
    finish(
        &st.pool,
        job_id,
        json!({ "itemId": item_id, "videoName": out_name, "durationMs": probe.duration_ms,
                "width": probe.width, "height": probe.height }),
    )
    .await;
    tracing::info!(item = %item_id, video = %out_name, "transcode done");
    Ok(())
}

/// 只探测图片元信息；视频宽高由转码链路负责，probe 不再碰视频。
async fn probe_item(st: &AppState, job_id: &str, item_id: &str) -> anyhow::Result<()> {
    let row = load_row(&st.pool, item_id).await?;
    // 创建时入队的 probe 可能晚于「补挂视频」执行。此时作品已转入码队列，
    // 旧 probe 绝不能把 status 从 processing 改回 ready，也不能用视频宽高
    // 覆盖主图尺寸——直接丢弃这次探测结果。
    if row.video_name.is_some() {
        finish(
            &st.pool,
            job_id,
            json!({ "itemId": item_id, "stale": true }),
        )
        .await;
        tracing::info!(item = %item_id, job = %job_id, "丢弃过期的图片探测任务");
        return Ok(());
    }

    let media = st.cfg.media_dir();
    let path = media.join(&row.image_name);
    let probe = probe_media(&path).await.unwrap_or_default();

    // video_name 条件再次兜住 probe 运行期间刚补挂视频的竞态；宽高只来自主图。
    sqlx::query(
        "UPDATE items SET status='ready', width=COALESCE(?2, width), height=COALESCE(?3, height), \
         duration_ms=COALESCE(?4, duration_ms), updated_at=?5 \
         WHERE id=?1 AND video_name IS NULL",
    )
    .bind(item_id)
    .bind(probe.width)
    .bind(probe.height)
    .bind(probe.duration_ms)
    .bind(now())
    .execute(&st.pool)
    .await?;

    finish(
        &st.pool,
        job_id,
        json!({ "itemId": item_id, "probe": probe.debug() }),
    )
    .await;
    Ok(())
}

#[derive(Default, Clone, Copy)]
pub struct Probe {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    /// JPEG EXIF Orientation（仅图片探测时使用）
    pub orientation: Option<u16>,
    /// 视频容器的显示旋转（90/180/270）。ffmpeg 默认会据此自动转正，
    /// 此时不能再叠加手写 transpose，否则会转两次。
    pub rotation: Option<i64>,
    /// HDR/HLG/BT.2020：转码时要做 HDR→SDR tone mapping，否则部分浏览器/手机会
    /// 走 HDR 解码路径，首次播放卡顿且颜色发灰。
    pub hdr: bool,
}

impl Probe {
    fn debug(&self) -> Value {
        json!({ "width": self.width, "height": self.height, "durationMs": self.duration_ms, "orientation": self.orientation, "rotation": self.rotation, "hdr": self.hdr })
    }
}

/// 读取 JPEG 的 EXIF Orientation（1~8）。手机竖拍照片常以横版像素存储，
/// 再用 Orientation 6/8 表示旋转；ffmpeg 解码时会自动转正，但 ffprobe 的
/// width/height 仍是编码尺寸，直接用会把竖版照片误判成横版。
async fn jpeg_orientation(path: &Path) -> Option<u16> {
    let mut f = tokio::fs::File::open(path).await.ok()?;
    let mut buf = vec![0u8; 256 * 1024];
    let n = f.read(&mut buf).await.ok()?;
    buf.truncate(n);
    parse_jpeg_orientation(&buf)
}

fn parse_jpeg_orientation(data: &[u8]) -> Option<u16> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        i += 2;
        // standalone markers
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xDA {
            break;
        }
        if i + 2 > data.len() {
            break;
        }
        let len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if len < 2 || i + len > data.len() {
            break;
        }
        let seg = &data[i + 2..i + len];
        if marker == 0xE1 && seg.len() >= 6 && &seg[..6] == b"Exif\0\0" {
            return parse_tiff_orientation(&seg[6..]);
        }
        i += len;
    }
    None
}

fn parse_tiff_orientation(t: &[u8]) -> Option<u16> {
    if t.len() < 8 {
        return None;
    }
    let little = match &t[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |off: usize| -> Option<u16> {
        let b = t.get(off..off + 2)?;
        Some(if little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |off: usize| -> Option<u32> {
        let b = t.get(off..off + 4)?;
        Some(if little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    for k in 0..count {
        let off = ifd + 2 + k * 12;
        let tag = u16_at(off)?;
        if tag == 0x0112 {
            let typ = u16_at(off + 2)?;
            let n = u32_at(off + 4)?;
            if typ == 3 && n >= 1 {
                return u16_at(off + 8);
            }
            if typ == 4 && n >= 1 {
                return u32_at(off + 8).map(|v| v as u16);
            }
        }
    }
    None
}

pub async fn probe_media(path: &Path) -> anyhow::Result<Probe> {
    if !path.exists() {
        return Ok(Probe::default());
    }
    let mut cmd = tokio::process::Command::new("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=width,height,duration,color_space,color_transfer,color_primaries:stream_tags=rotate:stream_side_data=rotation",
        "-show_entries",
        "format=duration",
        "-of",
        "json",
    ])
    .arg(path);
    let out = run_cmd(cmd, Duration::from_secs(30), "ffprobe").await?;

    if !out.status.success() {
        return Ok(Probe::default());
    }
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(json!({}));
    let stream = v.get("streams").and_then(|s| s.get(0));
    let mut width = stream.and_then(|s| s.get("width")).and_then(|x| x.as_i64());
    let mut height = stream
        .and_then(|s| s.get("height"))
        .and_then(|x| x.as_i64());
    let rotation = stream
        .and_then(|s| s.get("tags"))
        .and_then(|t| t.get("rotate"))
        .and_then(|x| x.as_str())
        .and_then(|x| x.parse::<i64>().ok())
        .or_else(|| {
            stream
                .and_then(|s| s.get("side_data_list"))
                .and_then(|x| x.as_array())
                .and_then(|a| {
                    a.iter()
                        .find_map(|d| d.get("rotation").and_then(|r| r.as_i64()))
                })
        });
    // JPEG 的 EXIF Orientation 5~8 表示需要转置 90°；ffmpeg 解码时已转正，
    // 打印方向判断必须使用转正后的显示宽高。
    let mut orientation = None;
    if path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg"))
        .unwrap_or(false)
    {
        if let Some(o) = jpeg_orientation(path).await {
            orientation = Some(o);
            if (5..=8).contains(&o) {
                std::mem::swap(&mut width, &mut height);
            }
        }
    }
    let transfer = stream
        .and_then(|s| s.get("color_transfer"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let primaries = stream
        .and_then(|s| s.get("color_primaries"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let hdr = primaries.eq_ignore_ascii_case("bt2020")
        || matches!(
            transfer.to_ascii_lowercase().as_str(),
            "arib-std-b67" | "smpte2084" | "smpte428"
        );
    let dur = stream
        .and_then(|s| s.get("duration"))
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            v.get("format")
                .and_then(|f| f.get("duration"))
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse::<f64>().ok())
        });
    Ok(Probe {
        width,
        height,
        duration_ms: dur.map(|d| (d * 1000.0).round() as i64),
        orientation,
        rotation,
        hdr,
    })
}

/// 带超时与 kill_on_drop 的外部命令执行：避免 ffmpeg/ffprobe 卡死把 worker 永久占住
async fn run_cmd(
    mut cmd: tokio::process::Command,
    dur: Duration,
    label: &str,
) -> anyhow::Result<std::process::Output> {
    cmd.kill_on_drop(true);
    match tokio::time::timeout(dur, cmd.output()).await {
        Ok(r) => Ok(r?),
        Err(_) => anyhow::bail!("{label} 执行超时（{}s）", dur.as_secs()),
    }
}

async fn run_ffmpeg(args: &[String]) -> anyhow::Result<String> {
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.args(args);
    let out = run_cmd(cmd, Duration::from_secs(30 * 60), "ffmpeg").await?;
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        anyhow::bail!("ffmpeg 失败：{}", tail(&stderr, 400));
    }
    Ok(stderr)
}

fn tail(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[chars.len() - n..].iter().collect()
    }
}

/// 缩略图：按宽度生成 JPEG，缓存在 `media/.thumbs/`
pub async fn thumbnail(st: &AppState, name: &str, width: u32) -> anyhow::Result<PathBuf> {
    let width = width.clamp(64, 1600);
    let dir = st.cfg.media_dir().join(".thumbs");
    tokio::fs::create_dir_all(&dir).await?;
    let dest = dir.join(format!("{name}.w{width}.jpg"));
    if dest.exists() {
        return Ok(dest);
    }
    let src = st.cfg.media_dir().join(name);
    if !src.exists() {
        anyhow::bail!("源文件不存在");
    }
    let tmp = st
        .cfg
        .tmp_dir()
        .join(format!("thumb-{}.jpg", uuid::Uuid::new_v4()));
    let args: Vec<String> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        src.to_string_lossy().into_owned(),
        "-vf".into(),
        format!("scale={width}:-2"),
        "-frames:v".into(),
        "1".into(),
        "-q:v".into(),
        "4".into(),
        tmp.to_string_lossy().into_owned(),
    ];
    if let Err(e) = run_ffmpeg(&args).await {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    tokio::fs::rename(&tmp, &dest).await?;
    Ok(dest)
}

/// 启动恢复：进程被杀时 `running` 作业与 `processing` 记录会永久卡住，这里统一回收。
/// - jobs.running -> queued（重新领取）
/// - items.processing 但队列里没有对应作业 -> ready（视频回退原始文件）
/// - print_jobs.submitted（lp 未返回就崩溃）-> failed（无法确认是否已出纸，禁止自动重打）
pub async fn recover_stuck(pool: &SqlitePool) -> anyhow::Result<()> {
    let jobs = sqlx::query(
        "UPDATE jobs SET status='queued', started_at=NULL, progress=0 WHERE status='running'",
    )
    .execute(pool)
    .await?
    .rows_affected();
    let items = sqlx::query(
        "UPDATE items SET status='ready', updated_at=?1 \
         WHERE status='processing' AND id NOT IN ( \
           SELECT json_extract(payload,'$.itemId') FROM jobs \
           WHERE status IN ('queued','running') AND json_extract(payload,'$.itemId') IS NOT NULL)",
    )
    .bind(now())
    .execute(pool)
    .await?
    .rows_affected();
    let prints = sqlx::query(
        "UPDATE print_jobs SET status='failed', updated_at=?1, error='服务重启，提交结果未知；请检查打印机后手动重试' WHERE status='submitted'",
    )
    .bind(now())
    .execute(pool)
    .await?
    .rows_affected();
    if jobs + items + prints > 0 {
        tracing::warn!(jobs, items, prints, "已回收重启前未完成的任务");
    }
    Ok(())
}

/// 存量修复：把「主图已在、视频也抽出来了、但 items.video_name 为空」的孤儿视频挂回作品。
///
/// 触发场景是 0.2.9 的动态照片拆轨 + 尚未升级的客户端：上传接口已经返回
/// `videoFileName`，客户端却只把 `fileName` 写进创建请求，视频因此无人引用。
/// 这里只按同 uuid stem 找 `<uuid>.mp4`，找不到就跳过；挂载后正常入队转 H.264。
pub async fn adopt_orphan_motion_videos(st: &AppState) -> anyhow::Result<usize> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT id, image_name, size_bytes FROM items \
         WHERE video_name IS NULL AND deleted_at IS NULL",
    )
    .fetch_all(&st.pool)
    .await?;

    let mut adopted = 0usize;
    for (id, image_name, size_bytes) in rows {
        let Some(video_name) =
            crate::routes::media::sibling_motion_video(&st.cfg.media_dir(), &image_name).await
        else {
            continue;
        };
        let Ok(meta) = tokio::fs::metadata(st.cfg.media_dir().join(&video_name)).await else {
            continue;
        };
        let vsize = meta.len() as i64;

        // 条件更新保证多进程/重复启动时只有一个实例能把视频挂上去并投递转码任务。
        let res = sqlx::query(
            "UPDATE items SET video_name=?2, original_video_name=?2, status='processing', \
             size_bytes=?3, updated_at=?4 WHERE id=?1 AND video_name IS NULL",
        )
        .bind(&id)
        .bind(&video_name)
        .bind(size_bytes.saturating_add(vsize))
        .bind(now())
        .execute(&st.pool)
        .await?;
        if res.rows_affected() != 1 {
            continue;
        }

        if let Err(e) = enqueue(
            &st.pool,
            "transcode",
            json!({ "itemId": id, "source": video_name }),
            None,
        )
        .await
        {
            tracing::warn!(item = %id, error = %e, "孤儿动态视频已挂载，但转码入队失败");
        } else {
            adopted += 1;
            tracing::info!(item = %id, video = %video_name, "已挂载孤儿动态视频");
        }
    }
    Ok(adopted)
}
