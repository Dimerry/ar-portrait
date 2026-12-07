use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::config::Config;

/// 数据目录里若只有历史库文件名，则平滑接管为现行库名（含 WAL / SHM 边车文件），
/// 保证升级后数据不丢、也不需要手工搬迁。
pub async fn adopt_legacy_db(cfg: &Config) -> anyhow::Result<()> {
    const LEGACY: &str = "ar-studio.db";
    let target = cfg.db_path();
    if target.exists() {
        return Ok(());
    }
    let legacy = cfg.data_dir.join(LEGACY);
    if !legacy.exists() {
        return Ok(());
    }
    // 先搬 WAL / SHM，最后搬主库：`target.exists()` 是迁移完成的标志。
    // 若中途崩溃，主库仍在旧名下，下次启动会重新接管剩余边车文件，
    // 不会出现「新库名已存在、旧 WAL 被永久遗留」的半迁移状态。
    for suffix in ["-wal", "-shm"] {
        let from = cfg.data_dir.join(format!("{LEGACY}{suffix}"));
        if from.exists() {
            tokio::fs::rename(&from, cfg.data_dir.join(format!("ar-portrait.db{suffix}"))).await?;
        }
    }
    tokio::fs::rename(&legacy, &target).await?;
    tracing::info!(from = %legacy.display(), to = %target.display(), "启用现行数据库文件名");
    Ok(())
}

pub async fn connect(cfg: &Config) -> anyhow::Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(cfg.db_path())
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .foreign_keys(true)
        // SQLite cache_size 为负数时单位是 KiB
        .pragma("cache_size", format!("-{}", cfg.db_cache_mb * 1024))
        .pragma("temp_store", "MEMORY")
        .pragma("mmap_size", "67108864");

    let pool = SqlitePoolOptions::new()
        .max_connections(cfg.db_pool)
        .min_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(opts)
        .await?;

    Ok(pool)
}

pub async fn ping(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(pool)
        .await?;
    Ok(())
}
