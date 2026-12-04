# ar-portrait 后端

服务端 crate：axum 路由、SQLite 存储、打印队列；图像识别在 Android / 浏览器端完成。项目总览、部署与配置见仓库根目录 [README](../README.md)。

## 构建与运行

```bash
# 本地
AR_DATA_DIR=./data cargo run

# 容器（前端产物不入库，先构建）
cd .. && bash scripts/build_web.sh && cd app
docker compose up -d --build
```

## 说明

- 迁移脚本位于 `migrations/`，启动时按文件名顺序自动执行，只增不改。
- 数据目录结构：`ar-portrait.db`（含 `-wal` / `-shm`）、`media/`、`backups/`、`tmp/`。
- 静态资源从 `static/web/dist` 读取；前端产物由 `scripts/build_web.sh` 生成。
- 探针：`/healthz` 仅反映进程存活；`/readyz` 额外检查数据库与数据目录可写。
