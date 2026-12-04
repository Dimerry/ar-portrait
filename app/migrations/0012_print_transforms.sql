-- 每张源照片的打印微调：旋转 / 缩放 / 平移，JSON 数组，顺序与 print_sheet_items.ord 一致。
ALTER TABLE print_jobs ADD COLUMN transforms TEXT;
