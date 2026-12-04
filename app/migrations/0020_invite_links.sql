-- 邀请注册链接：管理员生成，3 天有效、单次使用；被邀请人打开链接注册普通账号。
-- 与 share_links 一样只存 token 的 sha256，明文只在创建响应里出现一次；
-- token_hint 是明文 token 的末 6 位，仅用于管理员在列表里区分不同链接。
CREATE TABLE invite_links (
    id          TEXT PRIMARY KEY,
    token_hash  TEXT NOT NULL UNIQUE,
    token_hint  TEXT NOT NULL DEFAULT '',
    created_by  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at  TEXT NOT NULL,
    used_by     TEXT REFERENCES users(id) ON DELETE SET NULL,
    used_username TEXT NOT NULL DEFAULT '',
    used_at     TEXT,
    created_at  TEXT NOT NULL
);
CREATE INDEX idx_invite_links_created ON invite_links(created_at DESC);
CREATE INDEX idx_invite_links_expires ON invite_links(expires_at);