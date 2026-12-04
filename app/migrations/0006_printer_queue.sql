-- CUPS 队列：打印不再把设备 URI 当 lp -d 的参数
-- queue  : CUPS 队列名（空则按 ar-<id 前 8 位> 自动生成）
-- driver : lpadmin -m 的 PPD/驱动型号（空则用 raw，即由打印机自行解释原始文件）
ALTER TABLE printers ADD COLUMN queue TEXT;
ALTER TABLE printers ADD COLUMN driver TEXT;