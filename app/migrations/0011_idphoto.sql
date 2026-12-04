-- 证件照拼版：1 寸 / 2 寸 / 混合；张数是整张 4×6 相纸上的总张数，
-- 打印时按所选照片数量平均分配。
ALTER TABLE print_jobs ADD COLUMN id_size TEXT;
ALTER TABLE print_jobs ADD COLUMN id_count_1 INTEGER NOT NULL DEFAULT 0;
ALTER TABLE print_jobs ADD COLUMN id_count_2 INTEGER NOT NULL DEFAULT 0;
