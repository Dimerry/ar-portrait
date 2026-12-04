#!/usr/bin/env python3
"""历史数据导入：旧库 → ar-portrait

只做「新增」，不改动旧目录里的任何文件（旧 JSON、媒体都原地保留，便于回滚）。

用法：
    # 先干跑，出一份报告，不写库
    python3 scripts/migrate_legacy.py --dry-run --legacy-dir /path/to/old/data \
        --db /path/to/data/ar-portrait.db --media-dir /path/to/data/media

    # 确认后正式导入
    python3 scripts/migrate_legacy.py --legacy-dir /path/to/old/data \
        --db /path/to/data/ar-portrait.db --media-dir /path/to/data/media

旧目录里通常有 records.json / items.json / photos.json 之一，结构为对象数组。
字段识别不依赖固定命名，按同义词匹配；识别不到的条目会进报告，不静默丢弃。
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sqlite3
import sys
import uuid
from datetime import datetime, timezone
from pathlib import Path

IMAGE_KEYS = ("imageName", "image", "img", "image_name", "photo", "file", "path", "filename")
VIDEO_KEYS = ("videoName", "video", "video_name", "mp4", "clip")
TITLE_KEYS = ("title", "name", "caption", "label")
NOTE_KEYS = ("note", "desc", "description", "remark", "memo")
TIME_KEYS = ("takenAt", "taken_at", "createdAt", "created_at", "time", "date", "timestamp", "mtime")
OWNER_KEYS = ("owner", "ownerId", "user", "username", "userName", "author")
TARGET_KEYS = ("targetName", "target", "marker", "markerName")

IMAGE_EXT = {".jpg", ".jpeg", ".png", ".webp", ".gif", ".heic", ".heif"}
VIDEO_EXT = {".mp4", ".mov", ".m4v", ".webm"}


def log(msg: str) -> None:
    print(msg, flush=True)


def pick(obj: dict, keys) -> object | None:
    for k in keys:
        if k in obj and obj[k] not in (None, ""):
            return obj[k]
    # 大小写/下划线不敏感兜底
    norm = {str(k).lower().replace("_", ""): v for k, v in obj.items()}
    for k in keys:
        kk = k.lower().replace("_", "")
        if kk in norm and norm[kk] not in (None, ""):
            return norm[kk]
    return None


def parse_time(raw) -> str | None:
    if raw in (None, ""):
        return None
    if isinstance(raw, (int, float)):
        ts = float(raw)
        if ts > 1e11:  # 毫秒
            ts /= 1000.0
        try:
            return datetime.fromtimestamp(ts, tz=timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        except (OSError, ValueError, OverflowError):
            return None
    s = str(raw).strip().replace("Z", "+00:00")
    for fmt in (None, "%Y-%m-%d %H:%M:%S", "%Y/%m/%d %H:%M:%S", "%Y-%m-%d"):
        try:
            dt = datetime.fromisoformat(s) if fmt is None else datetime.strptime(s, fmt)
            if dt.tzinfo is None:
                dt = dt.replace(tzinfo=timezone.utc)
            return dt.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        except ValueError:
            continue
    return None


def find_index_files(legacy: Path) -> list[Path]:
    """旧目录里的索引 JSON：优先常见命名，否则扫所有 json 里含数组的。"""
    preferred = ["records.json", "items.json", "photos.json", "db.json", "data.json", "index.json"]
    found: list[Path] = []
    for name in preferred:
        p = legacy / name
        if p.is_file():
            found.append(p)
    if found:
        return found
    for p in sorted(legacy.rglob("*.json")):
        if p.name.startswith("."):
            continue
        try:
            with p.open(encoding="utf-8") as f:
                data = json.load(f)
        except (json.JSONDecodeError, OSError):
            continue
        if isinstance(data, list) and data and isinstance(data[0], dict):
            found.append(p)
    return found


def media_lookup(legacy: Path) -> dict[str, Path]:
    """旧媒体文件：文件名 → 绝对路径，递归建立索引。"""
    idx: dict[str, Path] = {}
    for p in legacy.rglob("*"):
        if p.is_file() and p.suffix.lower() in IMAGE_EXT | VIDEO_EXT:
            idx.setdefault(p.name, p)
    return idx


def resolve_media(value: str, legacy: Path, media_idx: dict[str, Path]) -> Path | None:
    raw = str(value).strip().replace("\\", "/")
    candidates = [legacy / raw, legacy / "media" / raw, legacy / "uploads" / raw, legacy / "data" / raw]
    for c in candidates:
        if c.is_file():
            return c
    name = Path(raw).name
    return media_idx.get(name)


def kind_of(path: Path) -> str:
    return "video" if path.suffix.lower() in VIDEO_EXT else "image"


def ensure_admin(con: sqlite3.Connection) -> str:
    has_users = con.execute(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='users'"
    ).fetchone()
    if not has_users:
        sys.exit("目标库还没有表结构，请先启动一次 ar-portrait 完成迁移再导入")
    row = con.execute("SELECT id FROM users ORDER BY CASE role WHEN 'admin' THEN 0 ELSE 1 END, created_at LIMIT 1").fetchone()
    if not row:
        sys.exit("目标库还没有用户，请先启动一次 ar-portrait（会自动创建 admin）再迁数据")
    return row[0]


def main() -> int:
    ap = argparse.ArgumentParser(description="旧库 → ar-portrait 数据导入")
    ap.add_argument("--legacy-dir", required=True, help="旧数据目录（含 JSON 与媒体）")
    ap.add_argument("--db", required=True, help="目标 ar-portrait.db 路径")
    ap.add_argument("--media-dir", required=True, help="目标媒体目录（items.image_name 所在目录）")
    ap.add_argument("--dry-run", action="store_true", help="只出报告，不写库不拷文件")
    ap.add_argument("--report", default="", help="把报告写成 JSON 文件")
    args = ap.parse_args()

    legacy = Path(args.legacy_dir).expanduser().resolve()
    db_path = Path(args.db).expanduser().resolve()
    media_dir = Path(args.media_dir).expanduser().resolve()

    if not legacy.is_dir():
        sys.exit(f"旧数据目录不存在：{legacy}")
    if not db_path.is_file():
        sys.exit(f"目标数据库不存在：{db_path}（先启动一次 ar-portrait）")

    index_files = find_index_files(legacy)
    if not index_files:
        sys.exit(f"没有在 {legacy} 找到可识别的索引 JSON（期望对象数组）")
    media_idx = media_lookup(legacy)
    log(f"索引文件 {len(index_files)} 个，媒体文件 {len(media_idx)} 个")

    report = {
        "legacyDir": str(legacy),
        "indexFiles": [str(p) for p in index_files],
        "imported": [],
        "skipped": [],
        "duplicates": [],
        "mediaCopied": 0,
    }

    con = sqlite3.connect(str(db_path))
    con.row_factory = sqlite3.Row
    admin_id = ensure_admin(con)
    con.execute("PRAGMA foreign_keys = ON")
    existing = {
        (r["title"], r["image_name"]) for r in con.execute("SELECT title, image_name FROM items")
    }

    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    for idx_file in index_files:
        with idx_file.open(encoding="utf-8") as f:
            rows = json.load(f)
        if not isinstance(rows, list):
            report["skipped"].append({"file": str(idx_file), "reason": "不是数组结构"})
            continue

        for i, row in enumerate(rows):
            if not isinstance(row, dict):
                report["skipped"].append({"file": str(idx_file), "index": i, "reason": "条目不是对象"})
                continue

            img_val = pick(row, IMAGE_KEYS)
            vid_val = pick(row, VIDEO_KEYS)
            if not img_val and not vid_val:
                report["skipped"].append({"file": str(idx_file), "index": i, "reason": "没有图片或视频字段"})
                continue

            img_path = resolve_media(img_val, legacy, media_idx) if img_val else None
            vid_path = resolve_media(vid_val, legacy, media_idx) if vid_val else None
            if not img_path and vid_path and kind_of(vid_path) == "image":
                img_path, vid_path = vid_path, None
            if not img_path:
                report["skipped"].append({
                    "file": str(idx_file), "index": i,
                    "reason": "主图文件缺失", "image": str(img_val),
                })
                continue
            if kind_of(img_path) != "image":
                report["skipped"].append({
                    "file": str(idx_file), "index": i,
                    "reason": "主图不是图片格式", "image": img_path.name,
                })
                continue
            if vid_path and kind_of(vid_path) != "video":
                vid_path = None

            title = (str(pick(row, TITLE_KEYS) or "").strip() or img_path.stem)[:120]
            note = str(pick(row, NOTE_KEYS) or "")[:2000]
            taken = parse_time(pick(row, TIME_KEYS)) or datetime.fromtimestamp(
                img_path.stat().st_mtime, tz=timezone.utc
            ).strftime("%Y-%m-%dT%H:%M:%SZ")
            target = pick(row, TARGET_KEYS)
            target = str(target)[:120] if target else None

            image_name = img_path.name
            video_name = vid_path.name if vid_path else None
            if (title, image_name) in existing:
                report["duplicates"].append({"title": title, "image": image_name})
                continue

            size = img_path.stat().st_size + (vid_path.stat().st_size if vid_path else 0)
            item_id = str(uuid.uuid4())
            entry = {
                "id": item_id,
                "title": title,
                "image": image_name,
                "video": video_name,
                "takenAt": taken,
                "sizeBytes": size,
            }

            existing.add((title, image_name))
            if args.dry_run:
                report["imported"].append(entry)
                continue

            media_dir.mkdir(parents=True, exist_ok=True)
            for src in (img_path, vid_path):
                if not src:
                    continue
                dst = media_dir / src.name
                if dst.exists():
                    continue
                shutil.copy2(src, dst)
                report["mediaCopied"] += 1

            con.execute(
                """INSERT INTO items (id, owner_id, title, note, image_name, video_name, target_name,
                                     status, family_id, taken_at, duration_ms, width, height, size_bytes,
                                     sha256, created_at, updated_at, deleted_at)
                   VALUES (?, ?, ?, ?, ?, ?, ?, 'ready', NULL, ?, NULL, NULL, NULL, ?, NULL, ?, ?, NULL)""",
                (item_id, admin_id, title, note, image_name, video_name, target, taken, size, now, now),
            )
            report["imported"].append(entry)

    if not args.dry_run:
        con.commit()
    con.close()

    log("")
    log(f"{'[干跑] ' if args.dry_run else ''}可导入 {len(report['imported'])} 条，跳过 {len(report['skipped'])} 条，"
        f"重复 {len(report['duplicates'])} 条，拷贝媒体 {report['mediaCopied']} 个")
    for s in report["skipped"][:10]:
        log(f"  跳过：{s.get('reason')} — {s.get('image') or s.get('file')}")
    if args.report:
        Path(args.report).write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        log(f"报告已写入 {args.report}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
