-- 打印变体：photo=作品原图，marker=目标图（带定位角标的单页版式）
ALTER TABLE print_jobs ADD COLUMN variant TEXT NOT NULL DEFAULT 'photo';
