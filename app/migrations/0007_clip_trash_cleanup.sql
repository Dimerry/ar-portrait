-- 回收站作品不参与 AI 识别：清掉历史遗留的已软删除作品向量。
-- 新删除会在 items::remove 里同步删除；恢复时由 items::restore 立即重建。
DELETE FROM clip_embeddings
WHERE item_id IN (SELECT id FROM items WHERE deleted_at IS NOT NULL);
