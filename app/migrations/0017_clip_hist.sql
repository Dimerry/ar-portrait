-- 颜色直方图随 CLIP 向量一起持久化：
-- 识别阶段直接读库做二段复核，不再为每个候选读取并解码全分辨率原图。
ALTER TABLE clip_embeddings ADD COLUMN hist BLOB;
