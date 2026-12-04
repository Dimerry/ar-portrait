-- 记录 CUPS 作业号，用于回查「打印中」的真实状态、超时收敛与取消。
-- 旧任务这两列为空，worker 会用时间兜底处理。
ALTER TABLE print_jobs ADD COLUMN cups_job TEXT;
ALTER TABLE print_jobs ADD COLUMN cups_queue TEXT;
CREATE INDEX IF NOT EXISTS idx_print_jobs_cups ON print_jobs(cups_job);
