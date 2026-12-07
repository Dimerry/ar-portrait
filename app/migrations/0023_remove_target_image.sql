-- 目标图功能已彻底移除：删除历史遗留的目标名与未完成的 marker 打印任务。
-- 已完成的 marker 任务保留为历史记录；排队/失败/提交中的任务不再重试，避免无处理器卡住。
ALTER TABLE items DROP COLUMN target_name;

UPDATE print_jobs
SET status = 'canceled',
    error = '目标图功能已移除',
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
WHERE variant = 'marker' AND status NOT IN ('done', 'canceled');