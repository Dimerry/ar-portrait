-- “AR 记录 2026-…” 是客户端没传标题时的自动名，用户明确要求去掉。
-- 保留后面的时间，避免相册里全变成“未命名作品”；只去掉前缀。
UPDATE items
SET title = substr(title, 7)
WHERE title LIKE 'AR 记录 %';

UPDATE items
SET title = ''
WHERE title = 'AR 记录';
