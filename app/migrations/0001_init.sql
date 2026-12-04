-- AR Studio 初始 schema
-- 约定：主键 UUID v4 TEXT；时间 UTC ISO-8601 TEXT；删除为软删除。

PRAGMA foreign_keys = ON;

CREATE TABLE users (
    id            TEXT PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE COLLATE NOCASE,
    display_name  TEXT NOT NULL,
    role          TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('admin', 'user')),
    password_hash TEXT NOT NULL,
    password_algo TEXT NOT NULL DEFAULT 'argon2id' CHECK (password_algo IN ('argon2id', 'scrypt')),
    salt          TEXT,
    disabled      INTEGER NOT NULL DEFAULT 0,
    last_login_at TEXT,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);

CREATE TABLE sessions (
    id           TEXT PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash   TEXT NOT NULL UNIQUE,
    csrf_token   TEXT NOT NULL,
    ip           TEXT,
    user_agent   TEXT,
    expires_at   TEXT NOT NULL,
    last_seen_at TEXT NOT NULL,
    created_at   TEXT NOT NULL
);
CREATE INDEX idx_sessions_user ON sessions(user_id);
CREATE INDEX idx_sessions_expires ON sessions(expires_at);

CREATE TABLE families (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    owner_id   TEXT NOT NULL REFERENCES users(id),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE family_members (
    family_id TEXT NOT NULL REFERENCES families(id) ON DELETE CASCADE,
    user_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role      TEXT NOT NULL DEFAULT 'viewer' CHECK (role IN ('owner', 'editor', 'viewer')),
    joined_at TEXT NOT NULL,
    PRIMARY KEY (family_id, user_id)
);

CREATE TABLE items (
    id                  TEXT PRIMARY KEY,
    owner_id            TEXT NOT NULL REFERENCES users(id),
    title               TEXT NOT NULL,
    note                TEXT NOT NULL DEFAULT '',
    image_name          TEXT NOT NULL,
    video_name          TEXT,
    target_name         TEXT,
    original_image_name TEXT,
    original_video_name TEXT,
    status              TEXT NOT NULL DEFAULT 'ready'
                        CHECK (status IN ('processing', 'ready', 'needs_compile', 'failed')),
    family_id           TEXT REFERENCES families(id) ON DELETE SET NULL,
    taken_at            TEXT,
    duration_ms         INTEGER,
    width               INTEGER,
    height              INTEGER,
    size_bytes          INTEGER NOT NULL DEFAULT 0,
    sha256              TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    deleted_at          TEXT
);
CREATE INDEX idx_items_owner_created ON items(owner_id, created_at DESC);
CREATE INDEX idx_items_deleted ON items(deleted_at);
CREATE INDEX idx_items_family ON items(family_id);
CREATE INDEX idx_items_status ON items(status);

CREATE TABLE family_album (
    family_id TEXT NOT NULL REFERENCES families(id) ON DELETE CASCADE,
    item_id   TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    added_by  TEXT REFERENCES users(id),
    added_at  TEXT NOT NULL,
    PRIMARY KEY (family_id, item_id)
);

CREATE TABLE clip_embeddings (
    item_id       TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    view_index    INTEGER NOT NULL DEFAULT 0,
    model_version TEXT NOT NULL,
    dim           INTEGER NOT NULL,
    vec           BLOB NOT NULL,
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (item_id, view_index, model_version)
);
CREATE INDEX idx_clip_model ON clip_embeddings(model_version);

CREATE TABLE library_cache (
    scope      TEXT NOT NULL CHECK (scope IN ('single', 'all', 'family')),
    owner_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    family_id  TEXT NOT NULL DEFAULT '',
    version    TEXT NOT NULL,
    count      INTEGER NOT NULL DEFAULT 0,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    file_name  TEXT NOT NULL,
    status     TEXT NOT NULL DEFAULT 'ready'
               CHECK (status IN ('stale', 'compiling', 'ready', 'failed')),
    error      TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (scope, owner_id, family_id)
);

CREATE TABLE printers (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    host         TEXT NOT NULL,
    port         INTEGER NOT NULL DEFAULT 631,
    protocol     TEXT NOT NULL DEFAULT 'ipp' CHECK (protocol IN ('ipp', 'raw')),
    auth_user    TEXT,
    auth_secret  TEXT,
    is_default   INTEGER NOT NULL DEFAULT 0,
    last_seen_at TEXT,
    last_status  TEXT,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);

CREATE TABLE print_jobs (
    id          TEXT PRIMARY KEY,
    item_id     TEXT NOT NULL REFERENCES items(id),
    user_id     TEXT NOT NULL REFERENCES users(id),
    printer_id  TEXT REFERENCES printers(id) ON DELETE SET NULL,
    status      TEXT NOT NULL DEFAULT 'queued'
                CHECK (status IN ('queued', 'submitted', 'printing', 'done', 'failed', 'canceled')),
    error       TEXT,
    copies      INTEGER NOT NULL DEFAULT 1,
    paper       TEXT,
    note        TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    finished_at TEXT
);
CREATE INDEX idx_print_jobs_status ON print_jobs(status, created_at DESC);
CREATE INDEX idx_print_jobs_user ON print_jobs(user_id, created_at DESC);

CREATE TABLE releases (
    id           TEXT PRIMARY KEY,
    version_code INTEGER NOT NULL UNIQUE,
    version_name TEXT NOT NULL,
    file_name    TEXT NOT NULL,
    size_bytes   INTEGER NOT NULL,
    sha256       TEXT NOT NULL,
    notes        TEXT NOT NULL DEFAULT '',
    channel      TEXT NOT NULL DEFAULT 'stable',
    active       INTEGER NOT NULL DEFAULT 1,
    published_at TEXT NOT NULL
);
CREATE INDEX idx_releases_channel ON releases(channel, version_code DESC);

CREATE TABLE share_links (
    id         TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    item_id    TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    created_by TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at TEXT NOT NULL,
    max_uses   INTEGER NOT NULL DEFAULT 0,
    uses       INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_share_item ON share_links(item_id);

CREATE TABLE jobs (
    id          TEXT PRIMARY KEY,
    kind        TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'queued'
                CHECK (status IN ('queued', 'running', 'done', 'failed', 'canceled')),
    progress    INTEGER NOT NULL DEFAULT 0,
    total       INTEGER NOT NULL DEFAULT 0,
    payload     TEXT NOT NULL DEFAULT '{}',
    result      TEXT,
    error       TEXT,
    created_by  TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at  TEXT NOT NULL,
    started_at  TEXT,
    finished_at TEXT
);
CREATE INDEX idx_jobs_status ON jobs(status, created_at);

CREATE TABLE audit_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    at         TEXT NOT NULL,
    actor_id   TEXT,
    actor_name TEXT,
    action     TEXT NOT NULL,
    target_type TEXT,
    target_id  TEXT,
    ip         TEXT,
    detail     TEXT
);
CREATE INDEX idx_audit_at ON audit_log(at DESC);
CREATE INDEX idx_audit_actor ON audit_log(actor_id, at DESC);

CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
