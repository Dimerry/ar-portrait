-- 单张/拼版打印页边距（毫米）：0 = 无边距，3 = 四周留 3mm。
-- 证件照模板自带固定边距，不使用该字段。
ALTER TABLE print_jobs ADD COLUMN margin_mm INTEGER NOT NULL DEFAULT 0;
