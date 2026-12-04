-- 单张照片的自定义边框（目标图样式）：底部白边 + 居中文字。
ALTER TABLE print_jobs ADD COLUMN border_custom INTEGER NOT NULL DEFAULT 0;
ALTER TABLE print_jobs ADD COLUMN border_text TEXT NOT NULL DEFAULT '';
ALTER TABLE print_jobs ADD COLUMN border_font TEXT NOT NULL DEFAULT 'sans';
ALTER TABLE print_jobs ADD COLUMN border_size INTEGER NOT NULL DEFAULT 12;
