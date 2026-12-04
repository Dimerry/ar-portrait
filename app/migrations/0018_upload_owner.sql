-- 上传文件归属：/api/v1/items 只能引用当前用户上传的文件，
-- 防止把分享页/家庭页里看到的文件名挂到自己条目下绕过 /f/ 的归属校验。
CREATE TABLE uploads (
    file_name  TEXT PRIMARY KEY,
    owner_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_uploads_owner ON uploads(owner_id);

-- 历史数据回填：已有作品引用的文件归属到作品 owner，保证升级后旧作品仍能访问；
-- 未被任何 item 引用的旧文件不登记，之后也不能被新条目“认领”。
INSERT OR IGNORE INTO uploads(file_name, owner_id, created_at)
SELECT i.image_name, i.owner_id, i.created_at
FROM items i JOIN users u ON u.id = i.owner_id
WHERE i.image_name IS NOT NULL AND i.image_name <> '';

INSERT OR IGNORE INTO uploads(file_name, owner_id, created_at)
SELECT i.video_name, i.owner_id, i.created_at
FROM items i JOIN users u ON u.id = i.owner_id
WHERE i.video_name IS NOT NULL AND i.video_name <> '';

INSERT OR IGNORE INTO uploads(file_name, owner_id, created_at)
SELECT i.original_image_name, i.owner_id, i.created_at
FROM items i JOIN users u ON u.id = i.owner_id
WHERE i.original_image_name IS NOT NULL AND i.original_image_name <> '';

INSERT OR IGNORE INTO uploads(file_name, owner_id, created_at)
SELECT i.original_video_name, i.owner_id, i.created_at
FROM items i JOIN users u ON u.id = i.owner_id
WHERE i.original_video_name IS NOT NULL AND i.original_video_name <> '';

INSERT OR IGNORE INTO uploads(file_name, owner_id, created_at)
SELECT i.target_name, i.owner_id, i.created_at
FROM items i JOIN users u ON u.id = i.owner_id
WHERE i.target_name IS NOT NULL AND i.target_name <> '';
