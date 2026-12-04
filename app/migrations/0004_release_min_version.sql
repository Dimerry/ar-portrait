-- 客户端强制升级所需的最低支持版本
ALTER TABLE releases ADD COLUMN min_supported_version_code INTEGER NOT NULL DEFAULT 0;
