-- 分享链接管理：保存明文 token，便于在「分享链接管理」里再次查看/复制。
-- token_hash 仍是唯一索引与查找键；明文列只给已登录的链接创建者/管理员读取。
-- 升级前创建的旧链接没有明文，列保持 NULL（管理页显示为不可再次显示，只能删除）。
ALTER TABLE share_links ADD COLUMN token TEXT;

CREATE INDEX IF NOT EXISTS idx_share_created_by
    ON share_links(created_by, created_at DESC);
