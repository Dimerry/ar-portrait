-- 打印机健康信息：连接检测时写入，前端直接显示型号与状态
-- model        : printer-make-and-model / Web 页标题（如 Brother DCP-T425W）
-- state        : IPP printer-state，idle / processing / stopped
-- state_reasons: printer-state-reasons 原文（如 media-empty、offline-report）
ALTER TABLE printers ADD COLUMN model TEXT;
ALTER TABLE printers ADD COLUMN state TEXT;
ALTER TABLE printers ADD COLUMN state_reasons TEXT;
