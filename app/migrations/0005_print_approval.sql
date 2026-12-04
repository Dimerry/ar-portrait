-- 打印申请制：新任务默认 approved=0（待管理员在打印队列确认后才派发）
-- 历史任务保持 0，避免升级后把旧队列任务直接送出打印
ALTER TABLE print_jobs ADD COLUMN approved INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_print_jobs_approval ON print_jobs(approved, status, created_at);
