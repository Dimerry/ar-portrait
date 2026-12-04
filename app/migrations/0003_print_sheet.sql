-- 拼版打印：一条 print_jobs 记录（variant='sheet'）关联多张作品
CREATE TABLE IF NOT EXISTS print_sheet_items (
    job_id  TEXT NOT NULL REFERENCES print_jobs(id) ON DELETE CASCADE,
    item_id TEXT NOT NULL REFERENCES items(id),
    ord     INTEGER NOT NULL,
    PRIMARY KEY (job_id, ord)
);

CREATE INDEX IF NOT EXISTS idx_sheet_job ON print_sheet_items(job_id);
