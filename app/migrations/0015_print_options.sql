-- 打印质量 / 颜色 / 纸张类型：存规范化值，由 CUPS PPD 选项映射。
-- quality: draft | normal | high
-- color_mode: color | monochrome
-- media_type: plain | photo | inkjet | brother-bp71
ALTER TABLE print_jobs ADD COLUMN quality TEXT NOT NULL DEFAULT 'normal';
ALTER TABLE print_jobs ADD COLUMN color_mode TEXT NOT NULL DEFAULT 'color';
ALTER TABLE print_jobs ADD COLUMN media_type TEXT NOT NULL DEFAULT 'plain';
