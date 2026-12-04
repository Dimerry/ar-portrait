-- 历史上没有 title 的客户端上传时，服务端统一用「AR 记录 YYYY-MM-DD」
-- 作为标题，同一天多张照片会重名。这里只给重名的旧记录补上具体时间；
-- 新上传由客户端原始文件名或「日期 时间」生成，不再重名。
UPDATE items
SET title = title || ' ' || substr(created_at, 12, 8)
WHERE deleted_at IS NULL
  AND title GLOB 'AR 记录 [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'
  AND (
    SELECT COUNT(*) FROM items i2
    WHERE i2.title = items.title AND i2.deleted_at IS NULL
  ) > 1;
