-- AI 粗定位已移除：旧表不再有写入者，直接删除释放空间。
DROP TABLE IF EXISTS clip_embeddings;
DROP TABLE IF EXISTS library_cache;
